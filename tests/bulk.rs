//! Tests the export from a fake Discord and the import to a fake homepage

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use blechadler::{
    bulk::{Selection, export},
    config::Config,
    gallery::GalleryClient,
};
use serde_json::{Value, json};
use twilight_http::Client;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_bytes, method, path, query_param, query_param_is_missing},
};

struct Test {
    discord: MockServer,
    homepage: MockServer,
    http: Client,
    client: GalleryClient,
    config: Config,
    folder: PathBuf,
}

impl Test {
    async fn start(name: &str) -> Self {
        let discord = MockServer::start().await;
        let homepage = MockServer::start().await;
        let config: Config = serde_json::from_value(json!({
            "token": "token", "clientId": "1", "guildId": "2",
            "teamspeak": {
                "ip": "", "port": 1, "sid": 1, "username": "", "password": "",
                "joinEmoji": "", "leaveEmoji": "", "discordChannelIDs": []
            },
            "gallery": {
                "url": homepage.uri(), "discordChannelIDs": ["80"], "allowedRoles": ["50"]
            }
        }))
        .unwrap();

        let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = std::fs::remove_dir_all(&folder);

        Self {
            http: Client::builder()
                .token("token".into())
                .proxy(discord.address().to_string(), true)
                .ratelimiter(None)
                .build(),
            client: GalleryClient::new(&config.gallery.url, &"x".repeat(32), Duration::ZERO)
                .unwrap(),
            discord,
            homepage,
            config,
            folder,
        }
    }

    async fn export(&self) -> anyhow::Result<()> {
        export(&self.http, &self.client, &self.config, &self.folder).await
    }

    /// The first and, if there is one, the second page of the history
    async fn history(&self, first: Vec<Value>, second: Option<Vec<Value>>) {
        let route = "/api/v10/channels/80/messages";
        if let Some(second) = second {
            Mock::given(path(route))
                .and(query_param(
                    "before",
                    first.last().unwrap()["id"].as_str().unwrap(),
                ))
                .respond_with(ResponseTemplate::new(200).set_body_json(second))
                .expect(1)
                .mount(&self.discord)
                .await;
        }
        Mock::given(path(route))
            .and(query_param_is_missing("before"))
            .respond_with(ResponseTemplate::new(200).set_body_json(first))
            .mount(&self.discord)
            .await;
    }

    fn entries(&self) -> Vec<Value> {
        let json = std::fs::read_to_string(self.folder.join("items.json")).unwrap();
        serde_json::from_str(&json).unwrap()
    }

    fn select(&self, items: &Value) -> anyhow::Result<Selection> {
        let file = self.folder.join("selection.json");
        std::fs::write(&file, json!({ "version": 1, "items": items }).to_string()).unwrap();
        Selection::load(&self.folder, &file)
    }
}

fn message(id: u64, author: &str, content: &str, attachments: &[Value]) -> Value {
    json!({
        "id": id.to_string(), "channel_id": "80", "type": 0, "content": content,
        "author": { "id": author, "username": format!("user{author}"), "discriminator": "0", "avatar": null },
        "attachments": attachments, "embeds": [], "mentions": [], "mention_roles": [],
        "mention_everyone": false, "pinned": false, "tts": false, "components": [], "flags": 0,
        "timestamp": format!("2025-01-01T12:{:02}:00.000000+00:00", id % 60), "edited_timestamp": null,
    })
}

fn attachment(test: &Test, id: &str, content_type: &str) -> Value {
    json!({
        "id": id, "filename": "image.png", "content_type": content_type, "size": 5,
        "url": format!("{}/attachments/{id}", test.homepage.uri()), "proxy_url": "",
        "width": 100, "height": 100,
    })
}

#[tokio::test]
async fn exports_the_whole_history_and_imports_the_selection() {
    let test = Test::start("whole_history").await;

    // a full page without anything for the gallery
    let first = (200..300).rev().map(|id| message(id, "61", "Hallo", &[]));
    let second = vec![
        message(
            102,
            "61",
            "https://youtu.be/dQw4w9WgXcQ",
            &[
                attachment(&test, "301", "image/png"),
                attachment(&test, "302", "image/gif"),
            ],
        ),
        message(101, "62", "", &[attachment(&test, "303", "image/jpeg")]),
    ];
    test.history(first.collect(), Some(second)).await;
    // the other one isn't on the server anymore
    Mock::given(path("/api/v10/guilds/2/members/61"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "deaf": false, "mute": false, "flags": 0, "roles": [], "joined_at": null, "nick": "Nick",
            "user": { "id": "61", "username": "user61", "discriminator": "0", "avatar": null },
        })))
        .expect(1)
        .mount(&test.discord)
        .await;
    for (id, body) in [("301", b"first"), ("303", b"third")] {
        Mock::given(path(format!("/attachments/{id}")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
            .expect(1) // not again by the second export
            .mount(&test.homepage)
            .await;
    }

    test.export().await.unwrap();

    let entries = test.entries();
    let summary: Vec<_> = entries
        .iter()
        .map(|entry| [&entry["source"], &entry["author"]].map(|value| value.as_str().unwrap()))
        .collect();
    assert_eq!(
        summary,
        [
            ["discord:303", "user62"],
            ["discord:301", "Nick"],
            ["discord:102:dQw4w9WgXcQ", "Nick"],
        ]
    );
    assert_eq!(entries[1]["link"], "https://discord.com/channels/2/80/102");
    assert_eq!(
        std::fs::read(test.folder.join("images/301.png")).unwrap(),
        b"first"
    );
    assert!(test.folder.join("index.html").exists());
    let data = std::fs::read_to_string(test.folder.join("data.js")).unwrap();
    assert!(data.starts_with("window.ITEMS = [{"));

    Mock::given(method("POST"))
        .and(path("/image"))
        .and(query_param("source", "discord:301"))
        .and(query_param("title", "Titel"))
        .and(query_param("author", "Anderer"))
        .and(query_param("size", "full"))
        .and(query_param("createdAt", "2025-01-01T12:42:00.000000+00:00"))
        .and(body_bytes(b"first"))
        .respond_with(ResponseTemplate::new(201))
        .expect(1)
        .mount(&test.homepage)
        .await;
    Mock::given(method("POST"))
        .and(path("/video"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&test.homepage)
        .await;

    let selection = test
        .select(&json!([
            { "source": "discord:301", "title": "Titel", "author": "Anderer", "size": "full" },
            { "source": "discord:102:dQw4w9WgXcQ", "title": "", "author": "Nick", "size": "half" },
        ]))
        .unwrap();
    assert_eq!(selection.len(), 2);
    selection.upload(&test.client).await.unwrap();
}

#[tokio::test]
async fn interrupted_export_keeps_images() {
    let test = Test::start("interrupted").await;
    test.history(
        vec![message(
            101,
            "61",
            "",
            &[attachment(&test, "301", "image/png")],
        )],
        None,
    )
    .await;
    Mock::given(path("/attachments/301"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"12345"))
        .expect(1)
        .mount(&test.homepage)
        .await;

    test.export().await.unwrap();
    test.export().await.unwrap();

    assert_eq!(test.entries().len(), 1);
}

#[tokio::test]
async fn explains_missing_intent() {
    let test = Test::start("missing_intent").await;
    test.history(vec![message(101, "61", "", &[])], None).await;

    let error = test.export().await.unwrap_err().to_string();
    assert!(error.contains("Message Content Intent"), "{error}");
}

#[tokio::test]
async fn visible_messages_do_not_hide_the_missing_intent() {
    let test = Test::start("missing_intent_with_bot").await;
    // the bot has the id 1, its own messages and those which mention it are never hidden
    let mut mention = message(103, "61", "Hallo <@1>", &[]);
    mention["mentions"] = json!([{
        "id": "1", "username": "bot", "discriminator": "0", "avatar": null, "public_flags": 0
    }]);
    test.history(
        vec![
            mention,
            message(102, "1", "Hallo", &[]),
            message(101, "61", "", &[]),
        ],
        None,
    )
    .await;

    let error = test.export().await.unwrap_err().to_string();
    assert!(error.contains("Message Content Intent"), "{error}");
}

#[tokio::test]
async fn channel_with_only_messages_of_the_bot_is_fine() {
    let test = Test::start("only_bot").await;
    test.history(vec![message(101, "1", "", &[])], None).await;

    test.export().await.unwrap();
}

#[tokio::test]
async fn unknown_items_are_noticed_before_the_upload() {
    let test = Test::start("unknown_items").await;
    test.history(vec![message(101, "61", "Hallo", &[])], None)
        .await;
    test.export().await.unwrap();

    let selection = test.select(&json!([
        { "source": "discord:999", "title": "", "author": "", "size": "half" },
    ]));
    assert!(selection.is_err());
}

#[tokio::test]
async fn import_stops_if_the_homepage_rejects_the_token() {
    let test = Test::start("rejected_token").await;
    test.history(
        vec![message(
            101,
            "61",
            "https://youtu.be/dQw4w9WgXcQ https://youtu.be/aaaaaaaaaaa",
            &[],
        )],
        None,
    )
    .await;
    test.export().await.unwrap();
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&test.homepage)
        .await;

    let selection = test
        .select(&json!([
            { "source": "discord:101:dQw4w9WgXcQ", "title": "", "author": "", "size": "half" },
            { "source": "discord:101:aaaaaaaaaaa", "title": "", "author": "", "size": "half" },
        ]))
        .unwrap();
    assert!(selection.upload(&test.client).await.is_err());
}
