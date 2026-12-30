//! Sends interactions to the bot and checks its requests to a fake Discord and homepage

use std::{
    sync::{Arc, LazyLock},
    time::Duration,
};

use blechadler::{
    bot::Bot,
    commands::{gallery::Gallery, offtopic::Offtopic, teamspeak::announce},
    config::Config,
    embeds::EmbedFixer,
    gallery::GalleryClient,
    teamspeak::{Event, Teamspeak},
};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use twilight_http::Client;
use twilight_model::{channel::message::AllowedMentions, id::Id};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_bytes, method, path, query_param},
};

const ADLER: &str = "50";
const GALLERY_CHANNEL: &str = "80";
const EPHEMERAL: u64 = 64;

struct Test {
    discord: MockServer,
    homepage: MockServer,
    bot: Bot,
}

impl Test {
    async fn start() -> Self {
        let discord = MockServer::start().await;
        let homepage = MockServer::start().await;

        let config: Config = serde_json::from_value(json!({
            "token": "token", "clientId": "1", "guildId": "2",
            "teamspeak": {
                // nothing listens on this port
                "ip": "127.0.0.1", "port": 1, "sid": 1, "username": "", "password": "",
                "joinEmoji": "", "leaveEmoji": "", "discordChannelIDs": ["70"]
            },
            "offtopic": { "allowedRoles": [ADLER], "mainCategory": "10", "archiveCategory": "11" },
            "gallery": {
                "url": homepage.uri(), "discordChannelIDs": [GALLERY_CHANNEL], "allowedRoles": [ADLER]
            },
            "reddit": { "enabled": true, "embedHost": "embed.example" },
            "instagram": { "enabled": true, "embedHost": "insta.example" },
            "x": { "enabled": true, "embedHost": "x.example" },
            "steam": { "enabled": true, "embedHost": "steam.example" }
        }))
        .unwrap();

        let http = Client::builder()
            .token("token".into())
            .proxy(discord.address().to_string(), true)
            .ratelimiter(None)
            // like in main.rs
            .default_allowed_mentions(AllowedMentions::default())
            .build();
        let gallery =
            GalleryClient::new(&config.gallery.url, &"x".repeat(32), Duration::ZERO).unwrap();

        // answers to interactions
        Mock::given(method("POST"))
            .and(path("/api/v10/interactions/100/interaction-token/callback"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&discord)
            .await;
        Mock::given(method("PATCH"))
            .and(path(
                "/api/v10/webhooks/1/interaction-token/messages/@original",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .mount(&discord)
            .await;

        let bot = Bot {
            http: Arc::new(http),
            teamspeak: Teamspeak::connect(
                config.teamspeak.clone(),
                Duration::from_secs(60),
                mpsc::channel(1).0,
            ),
            offtopic: Offtopic::new(config.guild_id, config.client_id, &config.offtopic),
            gallery: Some(Gallery::new(gallery, config.guild_id, &config.gallery)),
            embeds: EmbedFixer::with_embed_delay(&config, Duration::from_millis(10)),
            config,
        };
        Self {
            discord,
            homepage,
            bot,
        }
    }

    async fn discord_answers(&self, verb: &str, route: &str, body: Value) {
        Mock::given(method(verb))
            .and(path(format!("/api/v10{route}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&self.discord)
            .await;
    }

    async fn interaction(&self, kind: u8, channel: &str, roles: &[&str], data: Value) {
        let interaction = json!({
            "id": "100", "application_id": "1", "type": kind, "token": "interaction-token",
            "version": 1, "attachment_size_limit": 0, "entitlements": [],
            "authorizing_integration_owners": {}, "guild_id": "2",
            "channel": { "id": channel, "type": 0 },
            "member": {
                "deaf": false, "mute": false, "flags": 0, "roles": roles, "joined_at": null,
                "nick": null, "user": user("60", "caller"),
            },
            "data": data,
        });
        self.bot
            .handle(serde_json::from_value(interaction).unwrap())
            .await;
    }

    async fn command(&self, channel: &str, roles: &[&str], name: &str, options: Value) {
        let data = json!({ "id": "200", "type": 1, "name": name, "options": options });
        self.interaction(2, channel, roles, data).await;
    }

    async fn offtopic(&self, roles: &[&str], subcommand: &str, channel: Option<&str>) {
        self.offtopic_with_permissions(roles, subcommand, channel, "1024")
            .await;
    }

    /// With the permissions of the caller in the channel
    async fn offtopic_with_permissions(
        &self,
        roles: &[&str],
        subcommand: &str,
        channel: Option<&str>,
        permissions: &str,
    ) {
        let resolved: serde_json::Map<_, _> = channel
            .map(|id| {
                let channel =
                    json!({ "id": id, "type": 0, "name": "x", "permissions": permissions });
                (id.to_owned(), channel)
            })
            .into_iter()
            .collect();
        let options: Vec<_> = channel
            .map(|id| json!({ "name": "channel", "type": 7, "value": id }))
            .into_iter()
            .collect();
        let subcommand = json!([{ "name": subcommand, "type": 1, "options": options }]);
        let data = json!({
            "id": "200", "type": 1, "name": "offtopic", "options": subcommand,
            "resolved": { "channels": resolved },
        });
        self.interaction(2, "70", roles, data).await;
    }

    async fn submit(&self, roles: &[&str], custom_id: &str, fields: &[(&str, Value)]) {
        let components: Vec<_> = fields
            .iter()
            .map(|(id, value)| {
                let component = if value.is_array() {
                    json!({ "type": 3, "id": 2, "custom_id": id, "values": value })
                } else {
                    json!({ "type": 4, "id": 2, "custom_id": id, "value": value })
                };
                json!({ "type": 18, "id": 1, "component": component })
            })
            .collect();
        let data = json!({ "custom_id": custom_id, "components": components });
        self.interaction(5, "70", roles, data).await;
    }

    /// The bodies of all requests with this method to a route of Discord
    async fn requests(&self, verb: &str, route: &str) -> Vec<Value> {
        self.discord
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| {
                request.method.as_str() == verb && request.url.path() == format!("/api/v10{route}")
            })
            .map(|request| serde_json::from_slice(&request.body).unwrap_or_default())
            .collect()
    }

    async fn allow_deleting(&self) {
        Mock::given(method("DELETE"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .mount(&self.discord)
            .await;
    }

    /// The paths of everything the bot tried to delete
    async fn deleted(&self) -> Vec<String> {
        self.discord
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| request.method.as_str() == "DELETE")
            .map(|request| request.url.path().to_owned())
            .collect()
    }

    /// The first answer to the interaction
    async fn answer(&self) -> Value {
        let mut answers = self
            .requests("POST", "/interactions/100/interaction-token/callback")
            .await;
        assert_eq!(answers.len(), 1, "only one answer is allowed");
        answers.remove(0)
    }

    /// The final text, after the answer was edited
    async fn edited(&self) -> String {
        self.requests("PATCH", "/webhooks/1/interaction-token/messages/@original")
            .await
            .last()
            .expect("answer was not edited")["content"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

fn user(id: &str, name: &str) -> Value {
    json!({ "id": id, "username": name, "discriminator": "0", "avatar": null, "global_name": "Echter Name" })
}

fn channel(id: &str, parent: &str, name: &str, position: i32) -> Value {
    json!({ "id": id, "type": 0, "guild_id": "2", "parent_id": parent, "name": name, "position": position })
}

fn text(answer: &Value) -> &str {
    answer["data"]["content"].as_str().unwrap()
}

#[tokio::test]
async fn registers_all_commands() {
    let test = Test::start().await;
    let route = "/applications/1/guilds/2/commands";
    test.discord_answers("PUT", route, json!([])).await;

    test.bot.register_commands().await.unwrap();

    let commands = test.requests("PUT", route).await.remove(0);
    let names: Vec<_> = commands
        .as_array()
        .unwrap()
        .iter()
        .map(|command| (command["name"].as_str().unwrap(), command["type"].as_u64()))
        .collect();
    assert_eq!(
        names,
        [
            ("leet", Some(1)),
            ("Leet-Zeit anzeigen", Some(3)),
            ("ts", Some(1)),
            ("offtopic", Some(1)),
            ("Zur Galerie hinzufügen", Some(3)),
        ]
    );
}

#[tokio::test]
async fn leet_answers_with_timestamp() {
    let test = Test::start().await;
    let options = json!([{ "name": "snowflake", "type": 3, "value": "175928847299117063" }]);
    test.command("70", &[], "leet", options).await;

    assert_eq!(text(&test.answer().await), "`13:18:25.796` · 30.04.2016");
}

#[tokio::test]
async fn leet_of_a_message_shows_the_author_without_a_ping() {
    let test = Test::start().await;
    let message = json!({
        "id": "175928847299117063", "channel_id": "70", "type": 0, "content": "1337",
        "author": user("61", "author"), "attachments": [], "embeds": [], "mentions": [],
        "mention_roles": [], "mention_everyone": false, "pinned": false, "tts": false,
        "timestamp": "2016-04-30T11:18:25.796000+00:00", "edited_timestamp": null,
        "components": [], "flags": 0,
    });
    let data = json!({
        "id": "200", "type": 3, "name": "Leet-Zeit anzeigen", "target_id": "175928847299117063",
        "resolved": { "messages": { "175928847299117063": message } },
    });
    test.interaction(2, "70", &[], data).await;

    let answer = test.answer().await;
    assert_eq!(text(&answer), "`13:18:25.796` · 30.04.2016 · <@61>");
    assert_eq!(answer["data"]["allowed_mentions"]["parse"], json!([]));
}

#[tokio::test]
async fn ts_only_works_in_its_channel() {
    let test = Test::start().await;
    test.command("71", &[], "ts", json!([])).await;

    let answer = test.answer().await;
    assert_eq!(text(&answer), "Du bist im falschen Channel unterwegs 🙄");
    assert_eq!(answer["data"]["flags"], EPHEMERAL);
}

#[tokio::test]
async fn ts_tells_if_there_is_no_connection() {
    let test = Test::start().await;
    test.command("70", &[], "ts", json!([])).await;

    assert_eq!(test.answer().await["type"], 5);
    assert!(test.edited().await.contains("keine Verbindung"));
}

#[tokio::test]
async fn unknown_command() {
    let test = Test::start().await;
    test.command("70", &[], "foo", json!([])).await;

    assert!(text(&test.answer().await).starts_with("Diesen Befehl kenne ich nicht"));
}

#[tokio::test]
async fn offtopic_is_only_for_adler() {
    let test = Test::start().await;
    test.offtopic(&["51"], "order", None).await;
    assert!(text(&test.answer().await).contains("gar kein Adler"));

    let test = Test::start().await;
    test.submit(&["51"], "offtopic-create", &[("channel_name", json!("x"))])
        .await;
    assert!(text(&test.answer().await).contains("gar kein Adler"));
    assert!(test.requests("POST", "/guilds/2/roles").await.is_empty());
}

#[tokio::test]
async fn offtopic_channels_of_others_stay_private() {
    for subcommand in ["edit", "archive", "unarchive"] {
        let test = Test::start().await;
        // the bot itself could see it
        test.discord_answers("GET", "/channels/20", channel("20", "10", "secret", 0))
            .await;

        test.offtopic_with_permissions(&[ADLER], subcommand, Some("20"), "2048")
            .await;

        assert!(text(&test.answer().await).contains("gar nicht sehen"));
        assert!(test.requests("GET", "/channels/20").await.is_empty());
        assert!(test.requests("PATCH", "/channels/20").await.is_empty());
    }
}

#[tokio::test]
async fn archive_keeps_permissions_and_sorts_the_category() {
    let test = Test::start().await;
    test.discord_answers("GET", "/channels/20", channel("20", "10", "b", 0))
        .await;
    test.discord_answers("PATCH", "/channels/20", channel("20", "11", "b", 0))
        .await;
    test.discord_answers(
        "GET",
        "/guilds/2/channels",
        json!([
            channel("21", "11", "c", 1),
            channel("20", "11", "b", 0),
            channel("22", "11", "A", 2),
            channel("23", "10", "other category", 5),
        ]),
    )
    .await;
    test.discord_answers("PATCH", "/guilds/2/channels", json!(null))
        .await;

    test.offtopic(&[ADLER], "archive", Some("20")).await;

    assert_eq!(test.edited().await, "Bin fertig 😎");
    assert_eq!(
        test.requests("PATCH", "/channels/20").await,
        [json!({ "parent_id": "11" })]
    );
    // a single request with everything which has to move
    assert_eq!(
        test.requests("PATCH", "/guilds/2/channels").await,
        [json!([
            { "id": "22", "position": 0 },
            { "id": "20", "position": 1 },
            { "id": "21", "position": 2 },
        ])]
    );
}

#[tokio::test]
async fn only_channels_of_the_right_category_can_be_moved() {
    for (parent, expected) in [("11", "ist doch schon in <#11>"), ("12", "nicht in <#10>")] {
        let test = Test::start().await;
        test.discord_answers("GET", "/channels/20", channel("20", parent, "b", 0))
            .await;

        test.offtopic(&[ADLER], "archive", Some("20")).await;

        assert!(test.edited().await.contains(expected));
        assert!(test.requests("PATCH", "/channels/20").await.is_empty());
    }
}

fn role(id: &str) -> Value {
    json!({
        "id": id, "name": "OT_games", "color": 0, "hoist": false, "managed": false,
        "colors": { "primary_color": 0, "secondary_color": null, "tertiary_color": null },
        "mentionable": false, "permissions": "0", "position": 1, "flags": 0,
    })
}

#[tokio::test]
async fn new_channel_is_private_from_the_start() {
    let test = Test::start().await;
    let mut category = channel("10", "10", "Offtopic", 0);
    category["parent_id"] = Value::Null;
    category["permission_overwrites"] = json!([
        // everyone can see the category, but not mention everyone
        { "id": "2", "type": 0, "allow": "1024", "deny": "131072" },
        // can see it and send messages
        { "id": "55", "type": 0, "allow": "3072", "deny": "0" },
    ]);
    test.discord_answers("GET", "/channels/10", category).await;
    test.discord_answers("POST", "/guilds/2/roles", role("56"))
        .await;
    test.discord_answers(
        "POST",
        "/guilds/2/channels",
        channel("24", "10", "games", 0),
    )
    .await;
    test.discord_answers("PUT", "/guilds/2/members/60/roles/56", json!(null))
        .await;
    test.discord_answers("GET", "/guilds/2/channels", json!([]))
        .await;

    test.submit(
        &[ADLER],
        "offtopic-create",
        &[
            ("channel_name", json!("games")),
            ("role_name", json!("")),
            ("description", json!("Spiele")),
        ],
    )
    .await;

    assert!(test.edited().await.contains("<#24>"));
    let roles = test.requests("POST", "/guilds/2/roles").await;
    assert_eq!(roles[0]["name"], "OT_games");
    let channels = test.requests("POST", "/guilds/2/channels").await;
    assert_eq!(channels[0]["topic"], "Spiele");
    assert_eq!(
        channels[0]["permission_overwrites"],
        json!([
            { "id": "2", "type": 0, "allow": "0", "deny": "132096" },
            // can see all offtopic channels
            { "id": "55", "type": 0, "allow": "3072", "deny": "0" },
            { "id": "56", "type": 0, "allow": "1024", "deny": "0" },
            // the bot itself
            { "id": "1", "type": 1, "allow": "1024", "deny": "0" },
        ])
    );
    let members = test.requests("PUT", "/guilds/2/members/60/roles/56").await;
    assert_eq!(members.len(), 1);
}

#[tokio::test]
async fn role_is_deleted_if_channel_can_not_be_created() {
    let test = Test::start().await;
    test.discord_answers("POST", "/guilds/2/roles", role("56"))
        .await;
    test.discord_answers("DELETE", "/guilds/2/roles/56", json!(null))
        .await;

    test.submit(
        &[ADLER],
        "offtopic-create",
        &[("channel_name", json!("games"))],
    )
    .await;

    assert!(test.edited().await.contains("schief gelaufen"));
    assert_eq!(test.requests("DELETE", "/guilds/2/roles/56").await.len(), 1);
}

#[tokio::test]
async fn nothing_is_left_behind_if_the_user_does_not_get_the_role() {
    let test = Test::start().await;
    let mut category = channel("10", "10", "Offtopic", 0);
    category["parent_id"] = Value::Null;
    test.discord_answers("GET", "/channels/10", category).await;
    test.discord_answers("POST", "/guilds/2/roles", role("56"))
        .await;
    let games = channel("24", "10", "games", 0);
    test.discord_answers("POST", "/guilds/2/channels", games.clone())
        .await;
    test.discord_answers("DELETE", "/channels/24", games).await;
    test.discord_answers("DELETE", "/guilds/2/roles/56", json!(null))
        .await;

    test.submit(
        &[ADLER],
        "offtopic-create",
        &[("channel_name", json!("games"))],
    )
    .await;

    assert!(test.edited().await.contains("schief gelaufen"));
    assert_eq!(test.requests("DELETE", "/channels/24").await.len(), 1);
    assert_eq!(test.requests("DELETE", "/guilds/2/roles/56").await.len(), 1);
}

#[tokio::test]
async fn channel_is_deleted_if_the_answer_of_discord_got_lost() {
    let test = Test::start().await;
    let mut category = channel("10", "10", "Offtopic", 0);
    category["parent_id"] = Value::Null;
    test.discord_answers("GET", "/channels/10", category).await;
    test.discord_answers("POST", "/guilds/2/roles", role("56"))
        .await;
    // Discord created the channel, but the bot doesn't get to know its id
    test.discord_answers("POST", "/guilds/2/channels", json!({}))
        .await;
    let with_role = |id, parent, role| {
        let mut channel = channel(id, parent, "games", 0);
        channel["permission_overwrites"] =
            json!([{ "id": role, "type": 0, "allow": "1024", "deny": "0" }]);
        channel
    };
    test.discord_answers(
        "GET",
        "/guilds/2/channels",
        json!([
            channel("20", "10", "games", 0),
            with_role("21", "10", "57"),
            with_role("22", "12", "56"),
            with_role("24", "10", "56"),
        ]),
    )
    .await;
    test.allow_deleting().await;

    test.submit(
        &[ADLER],
        "offtopic-create",
        &[("channel_name", json!("games"))],
    )
    .await;

    assert!(test.edited().await.contains("schief gelaufen"));
    assert_eq!(
        test.deleted().await,
        ["/api/v10/channels/24", "/api/v10/guilds/2/roles/56"]
    );
}

#[tokio::test]
async fn existing_channels_are_never_deleted() {
    for parent in ["10", "11", "12"] {
        for subcommand in ["archive", "unarchive", "order", "edit", "submit edit"] {
            // everything after these steps fails
            for steps in 0..=4 {
                let test = Test::start().await;
                test.allow_deleting().await;
                let games = channel("20", parent, "games", 3);
                let all = json!([
                    games,
                    channel("21", "10", "a", 2),
                    channel("22", "11", "b", 1)
                ]);
                for (verb, route, body) in [
                    ("GET", "/channels/20", games.clone()),
                    ("PATCH", "/channels/20", games.clone()),
                    ("GET", "/guilds/2/channels", all),
                    ("PATCH", "/guilds/2/channels", json!(null)),
                ]
                .into_iter()
                .take(steps)
                {
                    test.discord_answers(verb, route, body).await;
                }

                if subcommand == "submit edit" {
                    let fields = [("channel_name", json!("new")), ("description", json!(""))];
                    test.submit(&[ADLER], "offtopic-edit:20", &fields).await;
                } else {
                    let channel = (subcommand != "order").then_some("20");
                    test.offtopic(&[ADLER], subcommand, channel).await;
                }

                assert!(
                    test.deleted().await.is_empty(),
                    "{subcommand} in {parent} after {steps} steps"
                );
            }
        }
    }
}

/// The moved or edited channel can't be sorted, because loading all channels fails
#[tokio::test]
async fn failed_sorting_is_not_reported_as_failure() {
    let test = Test::start().await;
    let games = channel("20", "10", "games", 0);
    test.discord_answers("GET", "/channels/20", games.clone())
        .await;
    test.discord_answers("PATCH", "/channels/20", games).await;

    test.offtopic(&[ADLER], "archive", Some("20")).await;
    assert_eq!(test.edited().await, "Bin fertig 😎");

    let fields = [("channel_name", json!("new")), ("description", json!(""))];
    test.submit(&[ADLER], "offtopic-edit:20", &fields).await;
    assert!(test.edited().await.contains("<#20> wurde"));
}

#[tokio::test]
async fn only_two_edits_in_ten_minutes() {
    let test = Test::start().await;
    for id in ["20", "21"] {
        let mut games = channel(id, "10", "games", 0);
        games["topic"] = json!("Spiele");
        let route = format!("/channels/{id}");
        test.discord_answers("GET", &route, games.clone()).await;
        test.discord_answers("PATCH", &route, games).await;
    }
    let edit = async |id: &str, name: &str, topic: &str| {
        let fields = [("channel_name", json!(name)), ("description", json!(topic))];
        test.submit(&[ADLER], &format!("offtopic-edit:{id}"), &fields)
            .await;
        test.edited().await
    };

    // without a change there is nothing to count
    assert!(edit("20", "games", "Spiele").await.contains("wurde"));
    assert!(edit("20", "new", "Spiele").await.contains("wurde"));
    assert!(edit("20", "games", "").await.contains("wurde"));
    assert!(edit("20", "new", "Spiele").await.contains("in 10 min"));
    assert_eq!(
        test.requests("PATCH", "/channels/20").await,
        [json!({ "name": "new" }), json!({ "topic": "" })]
    );

    assert!(edit("21", "new", "Spiele").await.contains("<#21> wurde"));
}

#[tokio::test]
async fn new_teamspeak_users_ping_only_once_in_a_while() {
    let test = Test::start().await;
    let (sender, events) = mpsc::channel(2);
    for nickname in ["discord.gg/a", "b"] {
        let nickname = nickname.to_owned();
        let event = Event::Joined {
            nickname,
            is_new: true,
        };
        sender.send(event).await.unwrap();
    }
    drop(sender);

    announce(
        Arc::clone(&test.bot.http),
        test.bot.config.guild_id,
        test.bot.config.teamspeak.clone(),
        events,
    )
    .await;

    let messages = test.requests("POST", "/channels/70/messages").await;
    let pings: Vec<_> = messages
        .iter()
        .map(|message| &message["allowed_mentions"]["parse"])
        .collect();
    assert_eq!(
        pings,
        [&json!([]), &json!(["everyone"]), &json!([]), &json!([])]
    );
    assert!(
        messages
            .iter()
            .all(|message| !message["content"].as_str().unwrap().contains("discord.gg"))
    );
}

#[tokio::test]
async fn edit_modal_remembers_the_channel() {
    let test = Test::start().await;
    let mut games = channel("20", "10", "games", 0);
    games["topic"] = json!("Spiele");
    test.discord_answers("GET", "/channels/20", games.clone())
        .await;
    test.discord_answers("PATCH", "/channels/20", games).await;
    test.discord_answers("GET", "/guilds/2/channels", json!([]))
        .await;

    test.offtopic(&[ADLER], "edit", Some("20")).await;
    let modal = test.answer().await;
    assert_eq!(modal["type"], 9);
    assert_eq!(modal["data"]["custom_id"], "offtopic-edit:20");
    assert_eq!(
        modal["data"]["components"][0]["component"]["value"],
        "games"
    );

    let test = Test::start().await;
    test.discord_answers("GET", "/channels/20", channel("20", "10", "games", 0))
        .await;
    test.discord_answers("PATCH", "/channels/20", channel("20", "10", "new", 0))
        .await;
    test.discord_answers("GET", "/guilds/2/channels", json!([]))
        .await;
    test.submit(
        &[ADLER],
        "offtopic-edit:20",
        &[
            ("channel_name", json!("new")),
            ("description", json!("Neu")),
        ],
    )
    .await;

    assert_eq!(test.answer().await["type"], 5, "answered before the work");
    assert_eq!(
        test.requests("PATCH", "/channels/20").await,
        [json!({ "name": "new", "topic": "Neu" })]
    );
    assert!(test.edited().await.contains("<#20> wurde"));
}

impl Test {
    async fn add_to_gallery(&self, channel: &str, roles: &[&str], content: &str) {
        let attachment = |id: &str, name: &str, content_type: &str, size: u64| {
            json!({
                "id": id, "filename": name, "content_type": content_type, "size": size,
                "url": format!("{}/attachments/{name}", self.homepage.uri()),
                "proxy_url": "", "width": 100, "height": 100,
            })
        };
        let attachments = if content == "nothing" {
            json!([])
        } else {
            json!([
                attachment("301", "a.png", "image/png", 5),
                attachment("302", "b.jpg", "image/jpeg", 5),
                attachment("303", "c.gif", "image/gif", 5),
                attachment("304", "d.png", "image/png", 41 * 1024 * 1024),
            ])
        };
        let message = json!({
            "id": "300", "channel_id": channel, "type": 0, "content": content,
            "author": user("61", "author"), "attachments": attachments, "embeds": [],
            "mentions": [], "mention_roles": [], "mention_everyone": false, "pinned": false,
            "tts": false, "timestamp": "2026-12-01T18:30:00.123000+00:00", "edited_timestamp": null,
            "components": [], "flags": 0,
        });
        let data = json!({
            "id": "200", "type": 3, "name": "Zur Galerie hinzufügen", "target_id": "300",
            "resolved": { "messages": { "300": message } },
        });
        self.interaction(2, channel, roles, data).await;
    }
}

#[tokio::test]
async fn gallery_needs_role_channel_and_content() {
    for (channel, role, content, expected) in [
        ("81", ADLER, "", "Das geht nur in <#80>"),
        (GALLERY_CHANNEL, "51", "", "du darfst nichts"),
        (GALLERY_CHANNEL, ADLER, "nothing", "Hier gibt es nichts"),
    ] {
        let test = Test::start().await;
        test.add_to_gallery(channel, &[role], content).await;

        let answer = test.answer().await;
        assert!(text(&answer).contains(expected), "{answer}");
        assert_eq!(answer["data"]["flags"], EPHEMERAL);
    }
}

#[tokio::test]
async fn gallery_falls_back_to_the_username() {
    let test = Test::start().await; // loading the member fails
    test.add_to_gallery(GALLERY_CHANNEL, &[ADLER], "").await;

    let modal = test.answer().await;
    let author = &modal["data"]["components"][2]["component"];
    assert_eq!(author["custom_id"], "author");
    assert_eq!(author["value"], "author");
}

#[tokio::test]
async fn gallery_uploads_selected_items() {
    let test = Test::start().await;
    test.discord_answers(
        "GET",
        "/guilds/2/members/61",
        json!({
            "deaf": false, "mute": false, "flags": 0, "roles": [], "joined_at": null,
            "nick": "[GA] Autor", "user": user("61", "author"),
        }),
    )
    .await;
    test.add_to_gallery(
        GALLERY_CHANNEL,
        &[ADLER],
        "Video: https://youtu.be/dQw4w9WgXcQ",
    )
    .await;

    let modal = test.answer().await;
    assert_eq!(modal["type"], 9);
    let components = modal["data"]["components"].as_array().unwrap();
    assert_eq!(components.len(), 5, "Discord doesn't allow more");
    assert_eq!(components[2]["component"]["value"], "[GA] Autor");
    let options: Vec<_> = components[4]["component"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| option["label"].as_str().unwrap())
        .collect();
    assert_eq!(
        options,
        ["1. a.png", "2. b.jpg", "3. YouTube-Video dQw4w9WgXcQ"],
        "GIFs and too large images are not offered"
    );

    Mock::given(method("GET"))
        .and(path("/attachments/b.jpg"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"jpeg"))
        .expect(1)
        .mount(&test.homepage)
        .await;
    Mock::given(method("POST"))
        .and(path("/image"))
        .and(query_param("source", "discord:302"))
        .and(query_param("title", "Titel"))
        .and(query_param("author", "Autor"))
        .and(query_param("size", "third"))
        .and(query_param("createdAt", "2026-12-01T18:30:00.123000+00:00"))
        .and(body_bytes(b"jpeg"))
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

    let custom_id = modal["data"]["custom_id"].as_str().unwrap();
    let fields = [
        ("title", json!(" Titel ")),
        ("author", json!("Autor")),
        ("size", json!(["third"])),
        ("items", json!(["1", "2"])),
    ];
    test.submit(&[ADLER], custom_id, &fields).await;

    assert_eq!(
        test.edited().await,
        "✅ b.jpg: hinzugefügt\n☑️ YouTube-Video dQw4w9WgXcQ: war schon in der Galerie\n"
    );
    let video = test
        .homepage
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .find(|request| request.url.path() == "/video")
        .unwrap();
    let video: Value = serde_json::from_slice(&video.body).unwrap();
    assert_eq!(video["source"], "discord:300:dQw4w9WgXcQ");
    assert_eq!(video.get("author"), None, "the homepage uses the channel");
}

#[tokio::test]
async fn gallery_stops_if_the_homepage_rejects_the_token() {
    let test = Test::start().await;
    test.add_to_gallery(GALLERY_CHANNEL, &[ADLER], "").await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"image"))
        .mount(&test.homepage)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&test.homepage)
        .await;

    let fields = [("items", json!(["0", "1"]))];
    test.submit(&[ADLER], "gallery:100", &fields).await;

    let report = test.edited().await;
    assert!(report.starts_with("❌ a.png"), "{report}");
    assert!(report.contains("Den Rest"), "{report}");
}

#[tokio::test]
async fn gallery_modal_works_only_once() {
    let test = Test::start().await;
    test.submit(&[ADLER], "gallery:999", &[]).await;

    assert!(text(&test.answer().await).contains("zu lange gedauert"));
}

const REPLY: &str = "/channels/70/messages";
const ORIGINAL: &str = "/channels/70/messages/300";
const SENT_REPLY: &str = "/channels/70/messages/301";
const REPLY_PATH: &str = "/api/v10/channels/70/messages/301";

static VIDEO_EMBED: LazyLock<Value> = LazyLock::new(
    || json!({ "type": "video", "title": "Titel", "video": { "url": "https://embed.example/v" } }),
);
static ERROR_EMBED: LazyLock<Value> = LazyLock::new(
    || json!({ "type": "link", "description": "Reddit blocked the request.\nReddit is actively" }),
);

fn message(id: &str, content: &str) -> Value {
    json!({
        "id": id, "channel_id": "70", "guild_id": "2", "type": 0, "content": content,
        "author": user("61", "author"), "attachments": [], "embeds": [], "mentions": [],
        "mention_roles": [], "mention_everyone": false, "pinned": false, "tts": false,
        "timestamp": "2016-04-30T11:18:25.796000+00:00", "edited_timestamp": null,
        "components": [], "flags": 0,
    })
}

impl Test {
    /// Somebody writes a message, whose properties can be changed
    async fn message(&self, content: &str, changes: Value) {
        let mut message = message("300", content);
        for (key, value) in changes.as_object().unwrap() {
            message[key] = value.clone();
        }
        self.discord_answers("POST", REPLY, self::message("301", ""))
            .await;
        self.discord_answers("PATCH", ORIGINAL, json!({})).await;
        // unless the test already has other embeds
        self.reply_gets_embeds(json!([VIDEO_EMBED.clone(), { "type": "components" }]))
            .await;
        self.bot
            .handle_message(serde_json::from_value(message).unwrap())
            .await;
    }

    async fn reply_gets_embeds(&self, embeds: Value) {
        let mut reply = message("301", "");
        reply["embeds"] = embeds;
        self.discord_answers("GET", SENT_REPLY, reply).await;
    }

    /// Discord's own embeds of the message
    async fn message_gets_embeds(&self, embeds: Value) {
        let mut original = message("300", "");
        original["embeds"] = embeds;
        self.discord_answers("GET", ORIGINAL, original).await;
    }

    async fn replies(&self) -> Vec<Value> {
        self.requests("POST", REPLY).await
    }
}

#[tokio::test]
async fn reddit_link_is_answered_without_a_ping() {
    let test = Test::start().await;
    test.message(
        "lol https://www.reddit.com/r/aww/s/PfFj7TdhlT ||https://redd.it/90bu6w||",
        json!({ "flags": 4096 }),
    )
    .await;

    let replies = test.replies().await;
    assert_eq!(replies.len(), 1);
    assert_eq!(
        replies[0]["content"],
        "[Reddit-Vorschau](https://embed.example/r/aww/s/PfFj7TdhlT) von embed.example\n\
        ||[Reddit-Vorschau](https://embed.example/comments/90bu6w) von embed.example||"
    );
    assert_eq!(replies[0]["message_reference"]["message_id"], "300");
    assert_eq!(replies[0]["allowed_mentions"]["parse"], json!([]));
    assert_ne!(replies[0]["allowed_mentions"]["replied_user"], json!(true));

    // Discord doesn't allow to change anything else, and the other flags have to stay
    assert_eq!(
        test.requests("PATCH", ORIGINAL).await,
        [json!({ "flags": 4096 | 4 })]
    );
}

#[tokio::test]
async fn reddit_video_is_answered_with_the_post_of_its_embed() {
    let embed = json!({
        "type": "link", "url": "https://www.reddit.com/r/aww/comments/90bu6w/title/?share_id=x",
    });
    let expected =
        "[Reddit-Vorschau](https://embed.example/r/aww/comments/90bu6w/title) von embed.example";

    // Discord adds the embed later
    let test = Test::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/api/v10{ORIGINAL}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(message("300", "")))
        .up_to_n_times(2)
        .mount(&test.discord)
        .await;
    test.message_gets_embeds(json!([embed])).await;
    test.message("https://v.redd.it/abc123", json!({})).await;
    assert_eq!(test.replies().await[0]["content"], expected);
    assert_eq!(test.requests("GET", ORIGINAL).await.len(), 3);
    assert_eq!(test.requests("PATCH", ORIGINAL).await.len(), 1);

    // Discord already knows the link
    let test = Test::start().await;
    test.message("https://v.redd.it/abc123", json!({ "embeds": [embed] }))
        .await;
    assert_eq!(test.replies().await[0]["content"], expected);
    assert!(test.requests("GET", ORIGINAL).await.is_empty());
}

#[tokio::test]
async fn reddit_message_stays_as_it_is_if_the_post_is_unknown() {
    let unknown = json!([{ "type": "link", "url": "https://v.redd.it/abc123" }]);
    let test = Test::start().await;
    test.message_gets_embeds(unknown.clone()).await;
    test.message("https://v.redd.it/abc123", json!({})).await;
    assert!(test.replies().await.is_empty());
    assert!(test.requests("PATCH", ORIGINAL).await.is_empty());

    // deleted before the embed appeared, so there is nothing to wait for
    let test = Test::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/api/v10{ORIGINAL}")))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({
            "code": 10008, "message": "Unknown Message",
        })))
        .mount(&test.discord)
        .await;
    test.message("https://v.redd.it/abc123", json!({})).await;
    assert!(test.replies().await.is_empty());
    assert_eq!(test.requests("GET", ORIGINAL).await.len(), 1);

    // the embed of the video is the only one it has
    let test = Test::start().await;
    test.message_gets_embeds(unknown).await;
    test.message("https://v.redd.it/abc123 https://redd.it/90bu6w", json!({}))
        .await;
    assert_eq!(test.replies().await.len(), 1);
    assert!(test.requests("PATCH", ORIGINAL).await.is_empty());
}

#[tokio::test]
async fn reddit_keeps_embeds_of_other_links() {
    let test = Test::start().await;
    test.message(
        "https://redd.it/90bu6w https://youtu.be/dQw4w9WgXcQ",
        json!({}),
    )
    .await;

    assert_eq!(test.replies().await.len(), 1);
    assert!(test.requests("PATCH", ORIGINAL).await.is_empty());
}

#[tokio::test]
async fn reddit_ignores_bots_other_guilds_and_hidden_embeds() {
    let test = Test::start().await;
    let link = "https://redd.it/90bu6w";
    let mut bot = user("62", "bot");
    bot["bot"] = json!(true);

    test.message(link, json!({ "author": bot })).await;
    test.message(link, json!({ "guild_id": "3" })).await;
    test.message(link, json!({ "flags": 4 })).await;
    test.message("kein Link", json!({})).await;

    assert!(test.replies().await.is_empty());
    assert!(test.requests("PATCH", ORIGINAL).await.is_empty());
}

#[tokio::test]
async fn reddit_reply_is_deleted_with_the_message() {
    let test = Test::start().await;
    test.allow_deleting().await;
    test.message("https://redd.it/90bu6w", json!({})).await;

    test.bot
        .handle_deleted_messages(Id::new(70), &[Id::new(299)])
        .await;
    assert!(test.deleted().await.is_empty());

    // the second time there is nothing left to delete
    for _ in 0..2 {
        test.bot
            .handle_deleted_messages(Id::new(70), &[Id::new(299), Id::new(300)])
            .await;
        assert_eq!(test.deleted().await, [REPLY_PATH]);
    }
}

#[tokio::test]
async fn reddit_reply_is_deleted_if_the_message_is_deleted_while_sending() {
    let test = Test::start().await;
    test.allow_deleting().await;
    Mock::given(method("POST"))
        .and(path(format!("/api/v10{REPLY}")))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(message("301", ""))
                .set_delay(Duration::from_millis(500)),
        )
        .mount(&test.discord)
        .await;

    let delete = async {
        while test.replies().await.is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        test.bot
            .handle_deleted_messages(Id::new(70), &[Id::new(300)])
            .await;
        assert!(test.deleted().await.is_empty(), "reply is not known yet");
    };
    tokio::join!(test.message("https://redd.it/90bu6w", json!({})), delete);

    assert_eq!(test.deleted().await, [REPLY_PATH]);
    assert!(test.requests("PATCH", ORIGINAL).await.is_empty());
}

#[tokio::test]
async fn reddit_reply_is_deleted_if_its_embed_does_not_work() {
    for embeds in [json!([]), json!([*ERROR_EMBED])] {
        let test = Test::start().await;
        test.allow_deleting().await;
        test.reply_gets_embeds(embeds).await;
        test.message("https://redd.it/90bu6w", json!({})).await;

        assert_eq!(test.deleted().await, [REPLY_PATH]);
        assert!(test.requests("PATCH", ORIGINAL).await.is_empty());
    }
}

#[tokio::test]
async fn reddit_keeps_both_if_only_some_embeds_work() {
    let test = Test::start().await;
    test.allow_deleting().await;
    test.reply_gets_embeds(json!([*VIDEO_EMBED, *ERROR_EMBED]))
        .await;
    test.message("https://redd.it/aaa https://redd.it/bbb", json!({}))
        .await;

    assert!(test.deleted().await.is_empty());
    assert!(test.requests("PATCH", ORIGINAL).await.is_empty());
}

#[tokio::test]
async fn reddit_waits_for_the_embed() {
    let test = Test::start().await;
    test.allow_deleting().await;
    Mock::given(method("GET"))
        .and(path(REPLY_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(message("301", "")))
        .up_to_n_times(2)
        .mount(&test.discord)
        .await;
    test.message("https://redd.it/90bu6w", json!({})).await;

    assert_eq!(test.requests("GET", SENT_REPLY).await.len(), 3);
    assert!(test.deleted().await.is_empty());
    assert_eq!(test.requests("PATCH", ORIGINAL).await.len(), 1);
}

#[tokio::test]
async fn reddit_stops_waiting_if_the_message_is_deleted() {
    let test = Test::start().await;
    test.allow_deleting().await;
    Mock::given(method("GET"))
        .and(path(REPLY_PATH))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(message("301", ""))
                .set_delay(Duration::from_millis(300)),
        )
        .up_to_n_times(1)
        .mount(&test.discord)
        .await;

    let delete = async {
        while test.requests("GET", SENT_REPLY).await.is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        test.bot
            .handle_deleted_messages(Id::new(70), &[Id::new(300)])
            .await;
    };
    tokio::join!(test.message("https://redd.it/90bu6w", json!({})), delete);

    assert_eq!(test.requests("GET", SENT_REPLY).await.len(), 1);
    assert_eq!(test.deleted().await, [REPLY_PATH]);
    assert!(test.requests("PATCH", ORIGINAL).await.is_empty());
}

#[tokio::test]
async fn links_of_all_sites_are_answered_together() {
    let test = Test::start().await;
    test.reply_gets_embeds(json!([
        { "type": "components" }, { "type": "components" }, { "type": "components" },
        { "type": "components" },
    ]))
    .await;
    test.message(
        "https://redd.it/90bu6w https://www.instagram.com/p/Ab_12/?igsh=x&img_index=2 \
        https://x.com/jack/status/20?s=20 \
        https://steamcommunity.com/sharedfiles/filedetails/?id=3796043119",
        json!({}),
    )
    .await;

    let replies = test.replies().await;
    assert_eq!(replies.len(), 1);
    assert_eq!(
        replies[0]["content"],
        "[Reddit-Vorschau](https://embed.example/comments/90bu6w) von embed.example\n\
        [Instagram-Vorschau](https://insta.example/p/Ab_12?img_index=2) von insta.example\n\
        [X-Vorschau](https://x.example/jack/status/20) von x.example\n\
        [Workshop-Vorschau](https://steam.example/post/3796043119) von steam.example"
    );
    assert_eq!(test.requests("PATCH", ORIGINAL).await.len(), 1);
}

#[tokio::test]
async fn links_of_disabled_sites_keep_their_embed() {
    let mut test = Test::start().await;
    test.bot.config.reddit.enabled = false;
    test.bot.embeds = EmbedFixer::with_embed_delay(&test.bot.config, Duration::from_millis(10));

    test.message("https://redd.it/90bu6w", json!({})).await;
    assert!(test.replies().await.is_empty());

    test.message(
        "https://redd.it/90bu6w https://www.instagram.com/reel/Ab_12/",
        json!({}),
    )
    .await;
    assert_eq!(
        test.replies().await[0]["content"],
        "[Instagram-Vorschau](https://insta.example/reel/Ab_12) von insta.example"
    );
    assert!(test.requests("PATCH", ORIGINAL).await.is_empty());

    test.bot.config.instagram.enabled = false;
    test.bot.config.x.enabled = false;
    test.bot.config.steam.enabled = false;
    assert!(EmbedFixer::new(&test.bot.config).is_none());
}

impl Test {
    async fn edit(&self, content: &str, changes: Value) {
        let mut message = message("300", content);
        for (key, value) in changes.as_object().unwrap() {
            message[key] = value.clone();
        }
        self.bot
            .handle_edited_message(serde_json::from_value(message).unwrap())
            .await;
    }

    async fn discord_fails(&self, verb: &str, route: &str, times: u64) {
        Mock::given(method(verb))
            .and(path(format!("/api/v10{route}")))
            .respond_with(ResponseTemplate::new(502))
            .up_to_n_times(times)
            .mount(&self.discord)
            .await;
    }

    async fn wait_for_check(&self) {
        while self.requests("GET", SENT_REPLY).await.is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

#[tokio::test]
async fn several_embeds_of_one_link_count_once() {
    let embed = |url| json!({ "type": "rich", "url": url, "image": { "url": "https://x/1" } });
    let (a, b) = (
        embed("https://embed.example/a"),
        embed("https://embed.example/b"),
    );

    for (embeds, hidden) in [(json!([a, a]), 0), (json!([a, a, b]), 1)] {
        let test = Test::start().await;
        test.reply_gets_embeds(embeds).await;
        test.message("https://redd.it/aaa https://redd.it/bbb", json!({}))
            .await;
        assert_eq!(test.replies().await.len(), 1);
        assert_eq!(test.requests("PATCH", ORIGINAL).await.len(), hidden);
    }
}

#[tokio::test]
async fn reddit_video_is_not_confused_with_other_links() {
    let embed =
        json!([{ "type": "link", "url": "https://www.reddit.com/r/aww/comments/other/title/" }]);
    let posts =
        "https://redd.it/a https://redd.it/b https://redd.it/c https://redd.it/d https://redd.it/e";
    for (others, count) in [("https://www.reddit.com/r/aww/s/xyz", 1), (posts, 4)] {
        let test = Test::start().await;
        test.message(
            &format!("https://v.redd.it/abc {others}"),
            json!({ "embeds": embed }),
        )
        .await;

        let replies = test.replies().await;
        let content = replies[0]["content"].as_str().unwrap();
        assert_eq!(content.lines().count(), count, "{content}");
        assert!(!content.contains("other"), "{content}");
        assert!(test.requests("PATCH", ORIGINAL).await.is_empty());
    }
}

#[tokio::test]
async fn reddit_reply_survives_a_failed_check() {
    let test = Test::start().await;
    test.allow_deleting().await;
    test.discord_fails("GET", SENT_REPLY, 2).await;
    test.message("https://redd.it/aaa", json!({})).await;
    assert!(test.deleted().await.is_empty());
    assert_eq!(test.requests("PATCH", ORIGINAL).await.len(), 1);

    // nobody knows whether it works
    let test = Test::start().await;
    test.allow_deleting().await;
    test.discord_fails("GET", SENT_REPLY, 100).await;
    test.message("https://redd.it/aaa", json!({})).await;
    assert_eq!(test.deleted().await, [REPLY_PATH]);
    assert!(test.requests("PATCH", ORIGINAL).await.is_empty());
}

#[tokio::test]
async fn deleting_a_reply_is_tried_again() {
    let test = Test::start().await;
    test.discord_fails("DELETE", SENT_REPLY, 2).await;
    test.allow_deleting().await;
    test.message("https://redd.it/aaa", json!({})).await;

    test.bot
        .handle_deleted_messages(Id::new(70), &[Id::new(300)])
        .await;
    assert_eq!(test.deleted().await, [REPLY_PATH; 3]);
}

#[tokio::test]
async fn edited_links_get_a_new_answer() {
    let test = Test::start().await;
    test.allow_deleting().await;
    test.message("https://redd.it/aaa", json!({})).await;

    // Discord also reports new embeds and flags as an edit
    test.edit("schau: https://redd.it/aaa", json!({ "flags": 4 }))
        .await;
    assert_eq!(test.replies().await.len(), 1);
    assert!(test.deleted().await.is_empty());

    test.edit("https://redd.it/bbb", json!({ "flags": 4 }))
        .await;
    assert_eq!(test.deleted().await, [REPLY_PATH]);
    let replies = test.replies().await;
    assert_eq!(replies.len(), 2);
    assert!(replies[1]["content"].as_str().unwrap().contains("bbb"));

    // the embeds of other links are visible again
    test.edit("https://youtu.be/dQw4w9WgXcQ", json!({ "flags": 4 }))
        .await;
    assert_eq!(test.deleted().await.len(), 2);
    assert_eq!(test.replies().await.len(), 2);
    let flags: Vec<_> = test
        .requests("PATCH", ORIGINAL)
        .await
        .iter()
        .map(|body| body["flags"].as_u64().unwrap())
        .collect();
    assert_eq!(flags, [4, 0, 4, 0]);

    // there is no answer left
    test.edit("https://redd.it/ccc", json!({})).await;
    assert_eq!(test.replies().await.len(), 2);
}

#[tokio::test]
async fn edit_while_waiting_does_not_hide_other_embeds() {
    let test = Test::start().await;
    test.allow_deleting().await;
    Mock::given(method("GET"))
        .and(path(REPLY_PATH))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(message("301", ""))
                .set_delay(Duration::from_millis(300)),
        )
        .up_to_n_times(1)
        .mount(&test.discord)
        .await;

    let edit = async {
        test.wait_for_check().await;
        test.edit("https://youtu.be/dQw4w9WgXcQ", json!({})).await;
    };
    tokio::join!(test.message("https://redd.it/aaa", json!({})), edit);

    assert_eq!(test.replies().await.len(), 1);
    assert_eq!(test.deleted().await, [REPLY_PATH]);
    assert!(test.requests("PATCH", ORIGINAL).await.is_empty());
}

#[tokio::test]
async fn stopping_deletes_only_unfinished_replies() {
    let test = Test::start().await;
    test.allow_deleting().await;
    test.message("https://redd.it/aaa", json!({})).await;
    test.bot.stop();
    assert!(test.deleted().await.is_empty());

    let mut test = Test::start().await;
    // without stopping it would take minutes
    test.bot.embeds = EmbedFixer::with_embed_delay(&test.bot.config, Duration::from_secs(60));
    test.allow_deleting().await;
    let stop = async {
        while test.replies().await.is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        test.bot.stop();
    };
    let both = async { tokio::join!(test.message("https://redd.it/aaa", json!({})), stop) };
    tokio::time::timeout(Duration::from_secs(10), both)
        .await
        .expect("stopping took too long");

    assert_eq!(test.deleted().await, [REPLY_PATH]);
    assert!(test.requests("PATCH", ORIGINAL).await.is_empty());
}

#[tokio::test]
async fn too_many_links_of_one_author_are_ignored() {
    let test = Test::start().await;
    for id in 400..412 {
        test.message("https://redd.it/aaa", json!({ "id": id.to_string() }))
            .await;
    }
    assert_eq!(test.replies().await.len(), 10);

    let other = json!({ "id": "500", "author": user("62", "other") });
    test.message("https://redd.it/aaa", other).await;
    assert_eq!(test.replies().await.len(), 11);
}
