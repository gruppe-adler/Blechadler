//! Finds the Reddit, Instagram, X and Steam Workshop links in messages

use std::ops::Range;

use reqwest::Url;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Site {
    Reddit,
    Instagram,
    X,
    /// Only the Workshop
    Steam,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    /// Path of a post, comment, story or share link, which the embed host understands
    Post(Site, String),
    /// Id of a Reddit video. Only the embed of Discord tells to which post it belongs.
    Video(String),
}

impl Link {
    pub fn site(&self) -> Site {
        match self {
            Self::Post(site, _) => *site,
            Self::Video(_) => Site::Reddit,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Found {
    pub link: Link,
    pub spoiler: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Links {
    pub known: Vec<Found>,
    /// Whether there are other links, which could have an embed as well
    pub others: bool,
}

pub fn parse(url: &Url) -> Option<Link> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let segments: Vec<_> = url
        .path_segments()?
        .filter(|segment| !segment.is_empty())
        .collect();

    let host = url.host_str()?;
    match (host.strip_prefix("www.").unwrap_or(host), &segments[..]) {
        ("v.redd.it", [id, ..]) if is_id(id) => Some(Link::Video((*id).to_owned())),
        // the second one is the preview image of a post
        ("redd.it", [id]) | ("share.redd.it", ["preview", "post", id]) if is_id(id) => {
            Some(reddit_post(id))
        }
        ("instagram.com" | "m.instagram.com" | "instagr.am", segments) => {
            parse_instagram(url, segments)
        }
        ("x.com" | "twitter.com" | "mobile.x.com" | "mobile.twitter.com", segments) => {
            parse_x(segments)
        }
        ("steamcommunity.com", segments) => parse_steam(url, segments),
        (host, segments) if host == "reddit.com" || host.ends_with(".reddit.com") => {
            parse_reddit(segments)
        }
        _ => None,
    }
}

fn parse_reddit(segments: &[&str]) -> Option<Link> {
    let length = match segments {
        ["video", id, ..] if is_id(id) => return Some(Link::Video((*id).to_owned())),
        ["gallery", id, ..] if is_id(id) => return Some(reddit_post(id)),
        // followed by the title and a comment
        ["comments", id, ..] if is_id(id) => 4,
        ["r" | "u" | "user", _, "comments", id, ..] if is_id(id) => 6,
        ["r" | "u" | "user", _, "s", id, ..] if is_id(id) => 4,
        _ => return None,
    };
    path(Site::Reddit, &segments[..segments.len().min(length)])
}

fn reddit_post(id: &str) -> Link {
    Link::Post(Site::Reddit, format!("/comments/{id}"))
}

/// Profiles are ignored, because they are not about a picture or video
fn parse_instagram(url: &Url, segments: &[&str]) -> Option<Link> {
    let segments = match segments {
        // the sound of reels
        ["reel" | "reels", "audio", ..] => return None,
        ["p" | "reel" | "reels", _, ..] => &segments[..2],
        // old videos, which are also available as a post
        ["tv", id, ..] => &["p", id],
        ["share", "p" | "reel", _, ..] | ["stories", _, _, ..] => &segments[..3],
        ["share", id, ..] if !matches!(*id, "p" | "reel") => &segments[..2],
        // with the name of the user
        [_, "p" | "reel", _, ..] => &segments[1..3],
        _ => return None,
    };
    let Link::Post(site, mut path) = path(Site::Instagram, segments)? else {
        return None;
    };
    // the selected picture of a post
    let index = url
        .query_pairs()
        .find(|(key, _)| key == "img_index")
        .and_then(|(_, index)| index.parse::<u8>().ok());
    if let Some(index @ 1..=50) = index {
        path = format!("{path}?img_index={index}");
    }
    Some(Link::Post(site, path))
}

/// Profiles are ignored like those of Instagram
fn parse_x(segments: &[&str]) -> Option<Link> {
    let (name, kind, id) = match segments {
        ["i", "web", kind, id, ..] => ("i", *kind, *id),
        // without a selected picture, because then the others would be missing
        [name, kind, id, ..] => (*name, *kind, *id),
        _ => return None,
    };
    let is_post = matches!(kind, "status" | "statuses" | "article");
    let is_number = !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit());
    if !is_post || !is_number {
        return None;
    }
    path(Site::X, &[name, kind, id])
}

/// Workshop items and collections. The embed host has its own path for them.
fn parse_steam(url: &Url, segments: &[&str]) -> Option<Link> {
    if !matches!(segments, ["sharedfiles" | "workshop", "filedetails"]) {
        return None;
    }
    let id = url
        .query_pairs()
        .find(|(key, _)| key == "id")
        .map(|(_, id)| id)?;
    let is_number = !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit());
    is_number.then(|| Link::Post(Site::Steam, format!("/post/{id}")))
}

/// Returns None, if something could break out of the markdown link
fn path(site: Site, segments: &[&str]) -> Option<Link> {
    let is_safe = segments.iter().all(|segment| {
        segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.~%".contains(&b))
    });
    is_safe.then(|| Link::Post(site, format!("/{}", segments.join("/"))))
}

fn is_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

#[derive(Default)]
struct Markup {
    code: Vec<Range<usize>>,
    /// The positions of all `||` which are neither escaped nor in code
    spoilers: Vec<usize>,
}

impl Markup {
    fn new(text: &str) -> Self {
        let text = text.as_bytes();
        let mut markup = Self::default();
        let mut position = 0;
        while let Some(rest) = text.get(position..).filter(|rest| !rest.is_empty()) {
            match rest {
                [b'\\', ..] => position += 2,
                [b'|', b'|', ..] => {
                    markup.spoilers.push(position);
                    position += 2;
                }
                [b'`', ..] => {
                    let start = position;
                    let length = count_backticks(rest);
                    position += length;
                    if let Some(end) = find_code_end(text, position, length) {
                        markup.code.push(start..end);
                        position = end;
                    }
                }
                _ => position += 1,
            }
        }
        markup
    }
}

fn count_backticks(text: &[u8]) -> usize {
    text.iter().take_while(|b| **b == b'`').count()
}

/// Code ends with as many backticks as it starts with
fn find_code_end(text: &[u8], mut position: usize, length: usize) -> Option<usize> {
    while position < text.len() {
        let count = count_backticks(&text[position..]);
        if count == length {
            return Some(position + count);
        }
        position += count.max(1);
    }
    None
}

/// All links which have an embed, without duplicates
pub fn find_links(text: &str) -> Links {
    let mut links = Links::default();
    let markup = Markup::new(text);
    let mut end = 0;
    for (start, _) in text.match_indices("http") {
        // a link inside of another link
        if start < end {
            continue;
        }
        let rest = &text[start..];
        let length = rest
            .find(|c: char| c.is_whitespace() || "<>()[]|\"`".contains(c))
            .unwrap_or(rest.len());
        let link = rest[..length].trim_end_matches(['.', ',', '!', ';', ':', '*', '\'']);
        let Ok(url) = Url::parse(link) else { continue };
        if !matches!(url.scheme(), "http" | "https") {
            continue;
        }
        end = start + length;

        let (before, after) = (&text[..start], &text[end..]);
        let is_hidden = before.ends_with('<') && after.starts_with('>');
        let is_code = markup.code.iter().any(|code| code.contains(&start));
        if is_hidden || is_code {
            continue;
        }

        let Some(link) = parse(&url) else {
            links.others = true;
            continue;
        };
        // if it's not clear, it's better to hide too much
        let markers = markup.spoilers.iter().filter(|marker| **marker < start);
        let is_open = markers.count() % 2 == 1 || before.matches("||").count() % 2 == 1;
        let spoiler = is_open && after.contains("||");
        if let Some(known) = links.known.iter_mut().find(|found| found.link == link) {
            known.spoiler |= spoiler;
        } else {
            links.known.push(Found { link, spoiler });
        }
    }
    links
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_str(link: &str) -> Option<Link> {
        parse(&Url::parse(link).unwrap())
    }

    fn post(path: &str) -> Link {
        Link::Post(Site::Reddit, path.to_owned())
    }

    #[test]
    fn knows_all_kinds_of_reddit_links() {
        for (link, path) in [
            (
                "https://www.reddit.com/r/aww/comments/90bu6w/heat_index/?utm_source=share",
                "/r/aww/comments/90bu6w/heat_index",
            ),
            (
                "https://old.reddit.com/r/aww/comments/90bu6w",
                "/r/aww/comments/90bu6w",
            ),
            (
                "https://reddit.com/r/aww/comments/90bu6w/comment/ops7719/",
                "/r/aww/comments/90bu6w/comment/ops7719",
            ),
            (
                "https://www.reddit.com/user/foo/comments/90bu6w/bar/",
                "/user/foo/comments/90bu6w/bar",
            ),
            (
                "https://www.reddit.com/r/aww/s/PfFj7TdhlT",
                "/r/aww/s/PfFj7TdhlT",
            ),
            ("https://www.reddit.com/gallery/90bu6w", "/comments/90bu6w"),
            ("https://redd.it/90bu6w", "/comments/90bu6w"),
        ] {
            assert_eq!(parse_str(link), Some(post(path)), "{link}");
        }
        for link in [
            "https://v.redd.it/zv89llsvexdz",
            "https://v.redd.it/zv89llsvexdz/DASH_720.mp4",
            "https://www.reddit.com/video/zv89llsvexdz",
        ] {
            let video = Link::Video("zv89llsvexdz".to_owned());
            assert_eq!(parse_str(link), Some(video), "{link}");
        }
    }

    #[test]
    fn knows_all_kinds_of_instagram_links() {
        for (link, path) in [
            ("https://www.instagram.com/p/Ab_1-2/?igsh=abc", "/p/Ab_1-2"),
            ("https://instagram.com/reel/Ab_1-2", "/reel/Ab_1-2"),
            ("https://www.instagram.com/reels/Ab_1-2/", "/reels/Ab_1-2"),
            ("https://www.instagram.com/tv/Ab_1-2/", "/p/Ab_1-2"),
            ("https://instagr.am/p/Ab_1-2/", "/p/Ab_1-2"),
            ("https://www.instagram.com/foo.bar/p/Ab_1-2/", "/p/Ab_1-2"),
            ("https://www.instagram.com/foo/reel/Ab_1-2/", "/reel/Ab_1-2"),
            (
                "https://www.instagram.com/share/BAblI6LDIl",
                "/share/BAblI6LDIl",
            ),
            (
                "https://www.instagram.com/share/reel/BAblI6/",
                "/share/reel/BAblI6",
            ),
            (
                "https://www.instagram.com/stories/foo.bar/123456/?igsh=abc",
                "/stories/foo.bar/123456",
            ),
            (
                "https://www.instagram.com/p/Ab_1-2/?igsh=abc&img_index=3",
                "/p/Ab_1-2?img_index=3",
            ),
            (
                "https://www.instagram.com/p/Ab_1-2/?img_index=99",
                "/p/Ab_1-2",
            ),
        ] {
            let expected = Link::Post(Site::Instagram, path.to_owned());
            assert_eq!(parse_str(link), Some(expected), "{link}");
        }
    }

    #[test]
    fn knows_all_kinds_of_x_links() {
        for (link, path) in [
            (
                "https://x.com/jack_1/status/20?s=20&t=abc",
                "/jack_1/status/20",
            ),
            ("https://www.x.com/jack/status/20/", "/jack/status/20"),
            ("https://twitter.com/jack/status/20", "/jack/status/20"),
            (
                "https://mobile.twitter.com/jack/statuses/20",
                "/jack/statuses/20",
            ),
            ("https://x.com/jack/status/20/photo/2", "/jack/status/20"),
            ("https://x.com/i/status/20", "/i/status/20"),
            ("https://x.com/i/web/status/20", "/i/status/20"),
            ("https://x.com/jack/article/20", "/jack/article/20"),
        ] {
            let expected = Link::Post(Site::X, path.to_owned());
            assert_eq!(parse_str(link), Some(expected), "{link}");
        }
    }

    #[test]
    fn knows_all_kinds_of_steam_links() {
        for link in [
            "https://steamcommunity.com/sharedfiles/filedetails/?id=3796043119",
            "https://steamcommunity.com/sharedfiles/filedetails?id=3796043119",
            "https://steamcommunity.com/workshop/filedetails/?id=3796043119",
            "https://steamcommunity.com/sharedfiles/filedetails/?searchtext=&id=3796043119",
        ] {
            let expected = Link::Post(Site::Steam, "/post/3796043119".to_owned());
            assert_eq!(parse_str(link), Some(expected), "{link}");
        }
    }

    #[test]
    fn ignores_other_links() {
        for link in [
            "https://www.reddit.com/",
            "https://www.reddit.com/r/aww/",
            "https://www.reddit.com/user/foo",
            "https://www.reddit.com/login/?dest=https://www.reddit.com/r/aww/comments/90bu6w",
            "https://i.redd.it/abc.jpg",
            "https://www.instagram.com/",
            "https://www.instagram.com/gruppe_adler/",
            "https://www.instagram.com/explore/tags/arma/",
            "https://www.instagram.com/reels/audio/123456/",
            "https://www.instagram.com/share/p",
            "https://www.instagram.com/p/a)b/",
            "https://oginstagram.com/p/Ab_12/",
            "https://notinstagram.com/p/Ab_12/",
            "https://x.com/",
            "https://x.com/jack",
            "https://x.com/jack/status/",
            "https://x.com/jack/status/abc",
            "https://x.com/i/spaces/123",
            "https://x.com/a)b/status/20",
            "https://fixupx.com/jack/status/20",
            "https://notx.com/jack/status/20",
            "https://vxreddit.com/r/aww/comments/90bu6w",
            "https://notreddit.com/r/aww/comments/90bu6w",
            "https://reddit.com.example.org/r/aww/comments/90bu6w",
            "https://www.reddit.com/r/aww/comments/90bu6w/a)b",
            "https://steamcommunity.com/",
            "https://steamcommunity.com/id/foo",
            "https://steamcommunity.com/app/1874880/workshop/",
            "https://steamcommunity.com/workshop/browse/?appid=1874880",
            "https://steamcommunity.com/sharedfiles/filedetails/",
            "https://steamcommunity.com/sharedfiles/filedetails/?id=abc",
            "https://steamcommunity.com/sharedfiles/filedetails/?id=1)2",
            "https://fixsteamcommunity.com/post/3796043119",
            "https://store.steampowered.com/app/1874880/",
        ] {
            assert_eq!(parse_str(link), None, "{link}");
        }
    }

    #[test]
    fn finds_links_in_messages() {
        let links = find_links(
            "Schaut mal: https://redd.it/aaa, ||https://redd.it/bbb|| und [hier](https://redd.it/ccc)\n\
            nochmal https://redd.it/aaa",
        );

        let found = |id, spoiler| Found {
            link: post(&format!("/comments/{id}")),
            spoiler,
        };
        assert_eq!(
            links.known,
            [found("aaa", false), found("bbb", true), found("ccc", false)]
        );
        assert!(!links.others);
    }

    #[test]
    fn ignores_links_without_embed() {
        for text in [
            "kein Link, nur http und redd.it",
            "<https://redd.it/aaa>",
            "`https://redd.it/aaa`",
            "```\nhttps://redd.it/aaa\n```",
        ] {
            assert_eq!(find_links(text), Links::default(), "{text}");
        }
    }

    #[test]
    fn spoilers_stay_hidden() {
        for (text, spoiler) in [
            ("||https://redd.it/aaa||", true),
            ("`a || b` ||https://redd.it/aaa||", true),
            ("```\na || b\n``` ||https://redd.it/aaa||", true),
            ("``a ` || b`` ||https://redd.it/aaa||", true),
            (r"\|| ||https://redd.it/aaa||", true),
            // the backticks are not code, because the spoiler begins earlier
            ("||a ` b|| ä ` ||https://redd.it/aaa||", true),
            ("||a|| https://redd.it/aaa ||b||", false),
            ("`a || b` https://redd.it/aaa", false),
            ("a ` b https://redd.it/aaa", false),
        ] {
            let links = find_links(text);
            assert_eq!(links.known.len(), 1, "{text}");
            assert_eq!(links.known[0].spoiler, spoiler, "{text}");
        }
    }

    #[test]
    fn notices_other_links() {
        assert!(find_links("https://redd.it/aaa https://youtu.be/dQw4w9WgXcQ").others);
        assert!(!find_links("https://redd.it/aaa <https://youtu.be/dQw4w9WgXcQ>").others);
    }
}
