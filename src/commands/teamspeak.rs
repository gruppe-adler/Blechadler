//! Shows who is on the `TeamSpeak` server and announces who joins and leaves

use std::{
    fmt::Write as _,
    sync::Arc,
    time::{Duration, Instant},
};

use tokio::sync::mpsc;
use tracing::{error, warn};
use twilight_http::Client;
use twilight_model::{
    application::command::{Command, CommandType},
    channel::message::{AllowedMentions, MentionType},
    id::{
        Id,
        marker::{ChannelMarker, GuildMarker},
    },
};
use twilight_util::builder::command::CommandBuilder;

use crate::{
    config::TeamspeakConfig,
    discord::{Responder, UserError, break_links, escape_name, split_message},
    teamspeak::{Channel, ChannelsError, Event, Teamspeak, User},
};

pub const NAME: &str = "ts";
/// Everyone can create new `TeamSpeak` identities, so they must not be able to ping all the time
const PING_COOLDOWN: Duration = Duration::from_secs(10 * 60);
const LINE: &str = "▬▬▬▬▬▬▬▬▬▬▬▬▬▬▬▬▬▬▬";

pub fn command() -> Command {
    CommandBuilder::new(
        NAME,
        "Aktuelle Teamspeak Nutzer anzeigen",
        CommandType::ChatInput,
    )
    .build()
}

pub async fn run(
    config: &TeamspeakConfig,
    teamspeak: &Teamspeak,
    channel_id: Option<Id<ChannelMarker>>,
    responder: &Responder,
) -> anyhow::Result<()> {
    if !channel_id.is_some_and(|id| config.discord_channel_ids.contains(&id)) {
        return Err(UserError::new("Du bist im falschen Channel unterwegs 🙄").into());
    }
    responder.defer(false).await?;

    let channels = match teamspeak.channels().await {
        Ok(channels) => channels,
        Err(ChannelsError::Disconnected) => {
            return Err(UserError::new(
                "Ich habe aktuell keine Verbindung zum Teamspeak 😰. Bitte hau mich nicht 🥺",
            )
            .into());
        }
        Err(error) => return Err(error.into()),
    };

    let mut parts = split_message(&render(&channels)).into_iter();
    if let Some(part) = parts.next() {
        responder.edit(&part).await?;
    }
    for part in parts {
        responder.followup(&part).await?;
    }
    Ok(())
}

fn count_users(channels: &[Channel]) -> usize {
    channels
        .iter()
        .map(|channel| channel.users.len() + count_users(&channel.children))
        .sum()
}

fn render(channels: &[Channel]) -> String {
    let count = count_users(channels);
    if count == 0 {
        return "Keiner online".to_owned();
    }

    let mut text = format!("{LINE}\n**Benutzer online:** {count}\n");
    render_channels(channels, &mut text);
    text.push_str(LINE);
    text
}

fn render_channels(channels: &[Channel], text: &mut String) {
    for channel in channels {
        if !channel.users.is_empty() {
            let name = escape_name(&channel.name);
            let _ = writeln!(text, "\n**{name}** ({})", channel.users.len());
            for user in &channel.users {
                text.push_str(&render_user(user));
                text.push('\n');
            }
        }
        render_channels(&channel.children, text);
    }
}

fn render_user(user: &User) -> String {
    let nickname = escape_name(&user.nickname);
    match user.idle.as_secs() / 3600 {
        0 => format!("🔹 {nickname}"),
        hours => format!("🔸 {nickname} (Idle {hours}h)"),
    }
}

/// Posts who joins and leaves until the sender of the events is dropped
pub async fn announce(
    http: Arc<Client>,
    guild_id: Id<GuildMarker>,
    config: TeamspeakConfig,
    mut events: mpsc::Receiver<Event>,
) {
    let [join_emoji, leave_emoji] = load_emojis(&http, guild_id, &config).await;
    let mut last_ping: Option<Instant> = None;

    while let Some(event) = events.recv().await {
        match event {
            Event::Joined { nickname, is_new } => {
                let name = escape_name(&nickname);
                let message = format!("{join_emoji}  **{name}** joined");
                send(&http, &config, &message, &[]).await;
                if is_new {
                    let message = new_user_message(&nickname);
                    if last_ping.is_none_or(|ping| ping.elapsed() >= PING_COOLDOWN) {
                        last_ping = Some(Instant::now());
                        send(&http, &config, &message, &[MentionType::Everyone]).await;
                    } else {
                        send(&http, &config, &message, &[]).await;
                    }
                }
            }
            Event::Left { nickname } => {
                let name = escape_name(&nickname);
                let message = format!("{leave_emoji}  **{name}** left");
                send(&http, &config, &message, &[]).await;
            }
        }
    }
}

/// The only message which is allowed to ping, so the nickname must not be able to add a mention
fn new_user_message(nickname: &str) -> String {
    let nickname = break_links(nickname)
        .replace('`', "'")
        .replace('@', "@\u{200b}");
    format!("@here `{nickname}` ist neu")
}

async fn send(
    http: &Client,
    config: &TeamspeakConfig,
    content: &str,
    allowed_mentions: &[MentionType],
) {
    let allowed_mentions = AllowedMentions {
        parse: allowed_mentions.to_vec(),
        ..Default::default()
    };
    for &channel_id in &config.discord_channel_ids {
        let result = http
            .create_message(channel_id)
            .content(content)
            .allowed_mentions(Some(&allowed_mentions))
            .await;
        if let Err(error) = result {
            error!(%channel_id, ?error, "could not send TeamSpeak message");
        }
    }
}

/// The configured emojis for joining and leaving, or standard ones if the server doesn't have them
async fn load_emojis(
    http: &Client,
    guild_id: Id<GuildMarker>,
    config: &TeamspeakConfig,
) -> [String; 2] {
    let emojis = async { anyhow::Ok(http.emojis(guild_id).await?.models().await?) }
        .await
        .unwrap_or_else(|error| {
            warn!(?error, "could not load emojis");
            Vec::new()
        });

    [(&config.join_emoji, "➡️"), (&config.leave_emoji, "⬅️")].map(|(name, fallback)| {
        emojis.iter().find(|emoji| emoji.name == *name).map_or_else(
            || fallback.to_owned(),
            |emoji| {
                let prefix = if emoji.animated { "a" } else { "" };
                format!("<{prefix}:{}:{}>", emoji.name, emoji.id)
            },
        )
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn user(nickname: &str, idle_hours: u64) -> User {
        User {
            nickname: nickname.into(),
            idle: Duration::from_secs(idle_hours * 3600 + 59),
        }
    }

    #[test]
    fn renders_channels_with_users() {
        let channels = [
            Channel {
                name: "Lobby".into(),
                users: vec![user("Foo_Bar", 0), user("AFK", 25)],
                children: vec![
                    Channel {
                        name: "Leer".into(),
                        ..Default::default()
                    },
                    Channel {
                        name: "Einsatz".into(),
                        users: vec![user("Baz", 1)],
                        children: vec![],
                    },
                ],
            },
            Channel {
                name: "Auch leer".into(),
                ..Default::default()
            },
        ];

        assert_eq!(
            render(&channels),
            format!(
                "{LINE}\n**Benutzer online:** 3\n\
                \n**Lobby** (2)\n🔹 Foo\\_Bar\n🔸 AFK (Idle 25h)\n\
                \n**Einsatz** (1)\n🔸 Baz (Idle 1h)\n{LINE}"
            )
        );
    }

    #[test]
    fn nobody_online() {
        assert_eq!(render(&[]), "Keiner online");
    }

    #[test]
    fn nickname_can_not_ping() {
        assert_eq!(
            new_user_message("`@everyone`"),
            "@here `'@\u{200b}everyone'` ist neu"
        );
    }
}
