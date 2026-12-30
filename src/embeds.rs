//! Answers Reddit, Instagram, X and Steam Workshop links with links whose embeds show pictures and videos

use std::{collections::HashSet, time::Duration};

use reqwest::{StatusCode, Url};
use tokio::{select, sync::Semaphore, time::sleep};
use tracing::{debug, warn};
use twilight_http::{Client, error::ErrorType};
use twilight_model::{
    channel::{
        Message,
        message::{AllowedMentions, Embed, MessageFlags, MessageType},
    },
    id::{
        Id,
        marker::{ChannelMarker, MessageMarker},
    },
};

use crate::{
    answers::{Answers, AuthorLimit, Change, Changes, Reply},
    config::{Config, EmbedConfig},
    links::{Found, Link, Links, Site, find_links, parse},
};

/// Discord doesn't show more embeds in one message
const MAX_LINKS: usize = 5;
/// More messages at the same time are not answered, because the commands share the rate limits
const MAX_TASKS: usize = 20;
/// Discord adds the embeds some time after the message was sent
const EMBED_DELAY: Duration = Duration::from_secs(2);
const EMBED_CHECKS: u32 = 6;
const DELETE_TRIES: u32 = 4;
/// The embed sites answer with a normal embed if something went wrong, which starts with one of these
const EMBED_ERRORS: [&str; 17] = [
    // rxddit.com
    "reddit blocked the request",
    "reddit server side error",
    "failed to parse reddit post",
    // vxreddit.com
    "failed to get data from reddit",
    "internal server error:",
    "invalid post path",
    "unknown post type",
    // oginstagram.com
    "post unavailable",
    "story unavailable",
    "link unavailable",
    "account unavailable",
    "temporarily unavailable",
    // fixupx.com
    "sorry, that post doesn't exist",
    "sorry, we can't embed this post",
    "sorry, that user",
    "post failed to load due to an api error",
    "unknown error occurred, sorry",
];

pub struct EmbedFixer {
    /// None, if it's not enabled
    reddit_host: Option<String>,
    instagram_host: Option<String>,
    x_host: Option<String>,
    steam_host: Option<String>,
    /// Between the checks of the embeds, and before trying something again
    delay: Duration,
    answers: Answers,
    authors: AuthorLimit,
    tasks: Semaphore,
}

impl EmbedFixer {
    /// Returns None, if it's not enabled for any site
    pub fn new(config: &Config) -> Option<Self> {
        Self::with_embed_delay(config, EMBED_DELAY)
    }

    /// With another time between the checks of the embeds, for testing
    pub fn with_embed_delay(config: &Config, delay: Duration) -> Option<Self> {
        let fixer = Self {
            reddit_host: embed_host(&config.reddit, "vxreddit.com"),
            instagram_host: embed_host(&config.instagram, "oginstagram.com"),
            x_host: embed_host(&config.x, "fixupx.com"),
            steam_host: embed_host(&config.steam, "fixsteamcommunity.com"),
            delay,
            answers: Answers::default(),
            authors: AuthorLimit::default(),
            tasks: Semaphore::new(MAX_TASKS),
        };
        [Site::Reddit, Site::Instagram, Site::X, Site::Steam]
            .iter()
            .any(|site| fixer.host(*site).is_some())
            .then_some(fixer)
    }

    fn host(&self, site: Site) -> Option<&str> {
        match site {
            Site::Reddit => self.reddit_host.as_deref(),
            Site::Instagram => self.instagram_host.as_deref(),
            Site::X => self.x_host.as_deref(),
            Site::Steam => self.steam_host.as_deref(),
        }
    }

    /// Links to a site which isn't enabled are like all other links
    fn find_links(&self, text: &str) -> Links {
        let mut links = find_links(text);
        let count = links.known.len();
        links
            .known
            .retain(|found| self.host(found.link.site()).is_some());
        links.others |= links.known.len() < count;
        links
    }

    pub async fn handle_message(&self, discord: &Client, message: Message) {
        if !can_be_answered(&message) {
            return;
        }
        let links = self.find_links(&message.content);
        if links.known.is_empty() {
            return;
        }
        let (channel_id, id) = (message.channel_id, message.id);
        if let Some(changes) = self.answers.start(id, links) {
            let change = Change::Posted(Box::new(message));
            self.work(discord, channel_id, id, None, change, changes)
                .await;
        }
    }

    /// Only for messages which already have an answer
    pub async fn handle_edit(&self, discord: &Client, mut message: Message) {
        // they could still belong to the old links
        message.embeds.clear();
        let links = self.find_links(&message.content);
        let (channel_id, id) = (message.channel_id, message.id);
        if let Some((reply, change, changes)) = self.answers.edit(message, links) {
            self.work(discord, channel_id, id, Some(reply), change, changes)
                .await;
        }
    }

    /// Without the message nobody would know what the reply is about
    pub async fn handle_deletion(
        &self,
        discord: &Client,
        channel_id: Id<ChannelMarker>,
        id: Id<MessageMarker>,
    ) {
        if let Some((reply, change, changes)) = self.answers.delete(id) {
            self.work(discord, channel_id, id, Some(reply), change, changes)
                .await;
        }
    }

    /// Gives up all answers whose embeds didn't appear yet. Their tasks delete them.
    pub fn stop(&self) {
        self.answers.stop();
    }

    /// Brings the answer up to date, until there are no more changes
    async fn work(
        &self,
        discord: &Client,
        channel_id: Id<ChannelMarker>,
        id: Id<MessageMarker>,
        mut outdated: Option<Reply>,
        mut change: Change,
        mut changes: Changes,
    ) {
        loop {
            if let Some(reply) = outdated {
                self.remove(discord, channel_id, reply, &mut change).await;
            }
            let reply = match &change {
                Change::Posted(message) => self
                    .answer(discord, message, &mut changes)
                    .await
                    .unwrap_or_else(|error| {
                        warn!(?error, channel = %channel_id, "could not answer a link");
                        None
                    }),
                Change::Deleted | Change::Stopped => None,
            };
            match self.answers.finish(id, reply) {
                Some(next) => (outdated, change) = (reply, next),
                None => return,
            }
        }
    }

    /// Returns None, if there is no working answer
    async fn answer(
        &self,
        discord: &Client,
        message: &Message,
        changes: &mut Changes,
    ) -> anyhow::Result<Option<Reply>> {
        let links = self.find_links(&message.content);
        if links.known.is_empty() || !can_be_answered(message) {
            return Ok(None);
        }
        let Ok(_permit) = self.tasks.try_acquire() else {
            warn!("ignoring a link, because there are too many at the same time");
            return Ok(None);
        };
        if !self.authors.allow(message.author.id) {
            debug!(author = %message.author.id, "ignoring a link, because the author posted too many");
            return Ok(None);
        }

        let paths = select! {
            biased;
            () = changed(changes) => return Ok(None),
            paths = self.find_paths(discord, message, &links.known) => paths,
        };
        let mut parts = Vec::new();
        let mut hosts = Vec::new();
        for (found, path) in links.known.iter().zip(paths).take(MAX_LINKS) {
            let site = found.link.site();
            let (Some(path), Some(host)) = (path, self.host(site)) else {
                continue;
            };
            hosts.push(host);
            // the host is visible, because it doesn't belong to the site
            let line = format!("[{}](https://{host}{path}) von {host}", link_text(site));
            parts.push(if found.spoiler {
                format!("||{line}||")
            } else {
                line
            });
        }
        if parts.is_empty() {
            return Ok(None);
        }

        // not interrupted by changes, because then nobody would know the id of the reply
        let reply = send_reply(discord, message, &parts.join("\n")).await?;
        let is_complete = |embeds: &[Embed]| count_links(embeds.iter()) >= parts.len();
        let embeds = select! {
            biased;
            () = changed(changes) => None,
            embeds = self.wait_for_embeds(discord, message.channel_id, reply, is_complete) => Some(embeds),
        };
        let working = embeds.as_ref().map_or(0, |embeds| {
            count_links(embeds.iter().filter(|embed| is_working(embed))).min(parts.len())
        });
        if working == 0 {
            if embeds.is_some() {
                warn!(?hosts, "embeds don't work, deleting the answer");
            }
            self.delete(discord, message.channel_id, reply).await?;
            return Ok(None);
        }

        // Discord can only hide all embeds at once, so keep them if one would be lost
        let mut hides_embeds = !links.others && working == links.known.len();
        if hides_embeds {
            let flags = flags_of(message) | MessageFlags::SUPPRESS_EMBEDS;
            hides_embeds = set_flags(discord, message, flags).await;
        }
        Ok(Some(Reply {
            id: reply,
            hides_embeds,
        }))
    }

    /// Removes an outdated reply, and shows the embeds of an edited message again
    async fn remove(
        &self,
        discord: &Client,
        channel_id: Id<ChannelMarker>,
        reply: Reply,
        change: &mut Change,
    ) {
        if let Err(error) = self.delete(discord, channel_id, reply.id).await {
            warn!(?error, channel = %channel_id, reply = %reply.id, "could not delete the answer to a link");
        }
        if let Change::Posted(message) = change
            && reply.hides_embeds
        {
            let flags = flags_of(message) - MessageFlags::SUPPRESS_EMBEDS;
            message.flags = Some(flags);
            set_flags(discord, message, flags).await;
        }
    }

    /// Tries it again after temporary errors, because there is no other chance to delete it
    async fn delete(
        &self,
        discord: &Client,
        channel_id: Id<ChannelMarker>,
        reply: Id<MessageMarker>,
    ) -> anyhow::Result<()> {
        let mut tries = 1;
        loop {
            match discord.delete_message(channel_id, reply).await {
                Ok(_) => return Ok(()),
                Err(error) if is_not_found(error.kind()) => return Ok(()),
                Err(error) if tries == DELETE_TRIES || is_rejected(error.kind()) => {
                    return Err(error.into());
                }
                Err(error) => debug!(?error, "could not delete a reply, trying it again"),
            }
            sleep(self.delay * tries).await;
            tries += 1;
        }
    }

    /// Returns the embeds of a message as soon as they are complete, or what's there after some time
    async fn wait_for_embeds(
        &self,
        discord: &Client,
        channel_id: Id<ChannelMarker>,
        message_id: Id<MessageMarker>,
        is_complete: impl Fn(&[Embed]) -> bool,
    ) -> Vec<Embed> {
        let mut embeds = Vec::new();
        for _ in 0..EMBED_CHECKS {
            sleep(self.delay).await;
            let response = match discord.message(channel_id, message_id).await {
                Ok(response) => response,
                // deleted meanwhile
                Err(error) if is_not_found(error.kind()) => return Vec::new(),
                Err(error) => {
                    warn!(?error, "could not check the embeds of a message");
                    continue;
                }
            };
            match response.model().await {
                Ok(message) => embeds = message.embeds,
                Err(error) => {
                    // the source could contain parts of the message
                    warn!(%error, "could not read the embeds of a message");
                    continue;
                }
            }
            if is_complete(&embeds) {
                break;
            }
        }
        embeds
    }

    /// The path of each link, or None if it's unknown
    async fn find_paths(
        &self,
        discord: &Client,
        message: &Message,
        found: &[Found],
    ) -> Vec<Option<String>> {
        let mut posts = self
            .find_video_posts(discord, message, found)
            .await
            .into_iter();
        found
            .iter()
            .map(|found| match &found.link {
                Link::Post(_, path) => Some(path.clone()),
                Link::Video(_) => posts.next(),
            })
            .collect()
    }

    /// The paths of the posts of all videos. Empty, if it's not clear which one belongs to which video.
    async fn find_video_posts(
        &self,
        discord: &Client,
        message: &Message,
        found: &[Found],
    ) -> Vec<String> {
        let videos = found
            .iter()
            .filter(|found| matches!(found.link, Link::Video(_)))
            .count();
        if videos == 0 {
            return Vec::new();
        }

        let mut linked = Vec::new();
        for found in found {
            if let Link::Post(Site::Reddit, path) = &found.link {
                // the embed of a share link would look like the one of a video
                let Some(id) = post_id(path) else {
                    return Vec::new();
                };
                linked.push(id);
            }
        }
        // some of them have no embed
        if found.len() > MAX_LINKS {
            return Vec::new();
        }

        // Reddit blocks bots which follow the link of a video, but not Discord
        let mut posts = find_posts(&message.embeds, &linked);
        if posts.len() < videos {
            let embeds = self
                .wait_for_embeds(discord, message.channel_id, message.id, |embeds| {
                    find_posts(embeds, &linked).len() >= videos
                })
                .await;
            posts = find_posts(&embeds, &linked);
            if posts.len() != videos {
                let urls: Vec<_> = embeds.iter().flat_map(embed_urls).collect();
                warn!(
                    ?urls,
                    "could not find the posts of all videos in the embeds"
                );
            }
        }
        if posts.len() != videos {
            posts.clear();
        }
        posts
    }
}

/// Waits until there is a change
async fn changed(changes: &mut Changes) {
    // fails if the answer was forgotten, then it's outdated as well
    let _ = changes.wait_for(Option::is_some).await;
}

fn flags_of(message: &Message) -> MessageFlags {
    message.flags.unwrap_or(MessageFlags::empty())
}

fn can_be_answered(message: &Message) -> bool {
    !message.author.bot
        && matches!(message.kind, MessageType::Regular | MessageType::Reply)
        && !flags_of(message).contains(MessageFlags::SUPPRESS_EMBEDS)
}

/// Nothing else of a message of somebody else can be changed. Returns whether it worked.
async fn set_flags(discord: &Client, message: &Message, flags: MessageFlags) -> bool {
    // the builder would add the default allowed mentions
    let body = format!(r#"{{"flags":{}}}"#, flags.bits());
    let result = discord
        .update_message(message.channel_id, message.id)
        .payload_json(body.as_bytes())
        .await;
    if let Err(error) = &result {
        warn!(
            ?error,
            "could not hide or show the embeds, is the permission to manage messages missing?"
        );
    }
    result.is_ok()
}

async fn send_reply(
    discord: &Client,
    message: &Message,
    content: &str,
) -> anyhow::Result<Id<MessageMarker>> {
    let reply = discord
        .create_message(message.channel_id)
        .reply(message.id)
        .allowed_mentions(Some(&AllowedMentions::default())) // nobody, not even the author
        .content(content)
        .await?
        .model()
        .await?;
    Ok(reply.id)
}

fn is_not_found(error: &ErrorType) -> bool {
    matches!(error, ErrorType::Response { status, .. } if status.get() == StatusCode::NOT_FOUND)
}

/// The same request would be rejected again
fn is_rejected(error: &ErrorType) -> bool {
    matches!(error, ErrorType::Response { status, .. } if status.get() < 500)
}

/// How many links the embeds belong to. One link can have several with the same address, e.g. for
/// each picture.
fn count_links<'a>(embeds: impl Iterator<Item = &'a Embed>) -> usize {
    let mut urls = HashSet::new();
    embeds
        .filter(|embed| embed.url.as_ref().is_none_or(|url| urls.insert(url)))
        .count()
}

/// The addresses in an embed which can tell the post
fn embed_urls(embed: &Embed) -> impl Iterator<Item = &str> {
    let thumbnail = embed.thumbnail.as_ref().map(|thumbnail| &thumbnail.url);
    let image = embed.image.as_ref().map(|image| &image.url);
    [embed.url.as_ref(), thumbnail, image]
        .into_iter()
        .flatten()
        .map(String::as_str)
}

/// The paths of all Reddit posts with an embed, except of those which are linked themselves
fn find_posts(embeds: &[Embed], linked: &[&str]) -> Vec<String> {
    embeds
        .iter()
        .filter_map(|embed| {
            embed_urls(embed).find_map(|url| match parse(&Url::parse(url).ok()?) {
                Some(Link::Post(Site::Reddit, path)) => Some(path),
                _ => None,
            })
        })
        .filter(|path| post_id(path).is_some_and(|id| !linked.contains(&id)))
        .collect()
}

/// Share links don't contain it
fn post_id(path: &str) -> Option<&str> {
    path.split('/')
        .skip_while(|segment| *segment != "comments")
        .nth(1)
}

fn is_working(embed: &Embed) -> bool {
    let has_media = embed.image.is_some() || embed.video.is_some() || embed.thumbnail.is_some();
    // https://docs.discord.com/developers/link-previews/component-embeds
    if has_media || embed.kind == "components" {
        return true;
    }
    ![&embed.title, &embed.description]
        .into_iter()
        .flatten()
        .any(|text| {
            let text = text.trim_start().to_lowercase();
            EMBED_ERRORS.iter().any(|error| text.starts_with(error))
        })
}

fn link_text(site: Site) -> &'static str {
    match site {
        Site::Reddit => "Reddit-Vorschau",
        Site::Instagram => "Instagram-Vorschau",
        Site::X => "X-Vorschau",
        Site::Steam => "Workshop-Vorschau",
    }
}

/// Returns None, if the site isn't enabled
fn embed_host(config: &EmbedConfig, default: &str) -> Option<String> {
    let host = clean_host(&config.embed_host);
    let host = if host.is_empty() { default } else { host };
    config.enabled.then(|| host.to_owned())
}

/// Also allows an address like `https://vxreddit.com/`
fn clean_host(host: &str) -> &str {
    let host = host.trim();
    host.strip_prefix("https://")
        .unwrap_or(host)
        .trim_end_matches('/')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embed_host_can_be_an_address() {
        let host = |enabled, host: &str| {
            let embed_host = host.to_owned();
            embed_host_of(&EmbedConfig {
                enabled,
                embed_host,
            })
        };
        for address in ["a.example", "https://a.example", " https://a.example/ "] {
            assert_eq!(host(true, address).as_deref(), Some("a.example"));
        }
        assert_eq!(host(true, "").as_deref(), Some("default.example"));
        assert_eq!(host(false, "a.example"), None);
    }

    fn embed_host_of(config: &EmbedConfig) -> Option<String> {
        embed_host(config, "default.example")
    }

    #[test]
    fn finds_the_post_of_a_video_in_the_embed() {
        let find = |json, linked: &[&str]| {
            find_posts(&serde_json::from_str::<Vec<_>>(json).unwrap(), linked)
        };
        let url =
            r#"[{ "type": "link", "url": "https://www.reddit.com/r/aww/comments/aaa/title/" }]"#;
        let preview = r#"[{ "type": "link", "url": "https://v.redd.it/xyz",
            "thumbnail": { "url": "https://share.redd.it/preview/post/aaa" } }]"#;
        let other = r#"[{ "type": "link", "url": "https://v.redd.it/xyz" },
            { "type": "video", "url": "https://www.instagram.com/p/aaa/" }]"#;

        assert_eq!(find(url, &["bbb"]), ["/r/aww/comments/aaa/title"]);
        assert_eq!(find(preview, &[]), ["/comments/aaa"]);
        assert!(find(url, &["aaa"]).is_empty());
        assert!(find(other, &[]).is_empty());
    }

    #[test]
    fn recognizes_errors_of_the_embed_sites() {
        let check = |json| is_working(&serde_json::from_str(json).unwrap());

        for error in [
            r#"{ "type": "rich", "description": "Reddit blocked the request.\nReddit is actively" }"#,
            r#"{ "type": "link", "title": "Reddit blocked the request." }"#,
            r#"{ "type": "link", "title": "vxReddit", "description": "Failed to get data from Reddit" }"#,
            r#"{ "type": "article", "title": "Post unavailable", "description": "This post" }"#,
            r#"{ "type": "link", "title": "FixupX", "description": "Sorry, that post doesn't exist :(" }"#,
        ] {
            assert!(!check(error), "{error}");
        }
        for embed in [
            r#"{ "type": "components" }"#,
            r#"{ "type": "link", "title": "vxReddit", "description": "Title of a text post" }"#,
            r#"{ "type": "link", "title": "Why Reddit blocked the request" }"#,
            r#"{ "type": "video", "title": "Invalid post path", "video": { "url": "https://x" } }"#,
        ] {
            assert!(check(embed), "{embed}");
        }
    }
}
