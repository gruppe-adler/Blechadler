//! Finds `YouTube` videos in messages, with the same rules as the homepage

use reqwest::Url;

pub fn parse_video_id(link: &str) -> Option<String> {
    let url = Url::parse(link).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }

    let host = url.host_str()?;
    let host = ["www.", "m.", "music."]
        .iter()
        .find_map(|prefix| host.strip_prefix(prefix))
        .unwrap_or(host);
    let mut path = url
        .path_segments()?
        .filter(|segment| !segment.is_empty())
        .map(ToOwned::to_owned);

    let id = match host {
        "youtu.be" => path.next(),
        "youtube.com" | "youtube-nocookie.com" => match path.next().as_deref() {
            Some("shorts" | "live" | "embed") => path.next(),
            _ => url
                .query_pairs()
                .find(|(key, _)| key == "v")
                .map(|(_, value)| value.into_owned()),
        },
        _ => None,
    }?;

    let is_valid = id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    is_valid.then_some(id)
}

/// All videos linked in a message, without duplicates
pub fn find_video_ids(text: &str) -> Vec<String> {
    let mut ids = Vec::new();
    // besides spaces, these surround links in markdown: <link>, [text](link), ||link||
    for word in text.split(|c: char| c.is_whitespace() || "<>()[]|\"".contains(c)) {
        let Some(start) = word.find("http") else {
            continue;
        };
        let link = word[start..].trim_end_matches(['.', ',', '!', ';', ':', '*', '\'']);
        if let Some(id) = parse_video_id(link)
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "dQw4w9WgXcQ";

    #[test]
    fn knows_all_kinds_of_links() {
        for link in [
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://youtube.com/watch?list=abc&v=dQw4w9WgXcQ&t=10s",
            "http://m.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://music.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://youtu.be/dQw4w9WgXcQ?si=abc",
            "https://www.youtube.com/shorts/dQw4w9WgXcQ",
            "https://www.youtube.com/live/dQw4w9WgXcQ",
            "https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ",
        ] {
            assert_eq!(parse_video_id(link).as_deref(), Some(ID), "{link}");
        }
    }

    #[test]
    fn ignores_other_links() {
        for link in [
            "https://www.youtube.com/@gruppeadler",
            "https://www.youtube.com/watch?v=short",
            "https://youtube.com.example.org/watch?v=dQw4w9WgXcQ",
            "https://example.org/watch?v=dQw4w9WgXcQ",
            "ftp://youtu.be/dQw4w9WgXcQ",
        ] {
            assert_eq!(parse_video_id(link), None, "{link}");
        }
    }

    #[test]
    fn finds_links_in_messages() {
        let text = "Schaut mal: https://youtu.be/dQw4w9WgXcQ, oder <https://youtu.be/aaaaaaaaaaa>\n\
            [Video](https://youtu.be/bbbbbbbbbbb) und nochmal https://www.youtube.com/watch?v=dQw4w9WgXcQ";

        assert_eq!(find_video_ids(text), [ID, "aaaaaaaaaaa", "bbbbbbbbbbb"]);
        assert!(find_video_ids("kein Link, nur http und youtu.be").is_empty());
    }
}
