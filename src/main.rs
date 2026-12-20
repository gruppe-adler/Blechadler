use std::{
    env,
    io::{Write as _, stdin, stdout},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, anyhow, bail};
use blechadler::{
    bot::Bot,
    bulk,
    commands::{gallery::Gallery, offtopic::Offtopic, teamspeak::announce},
    config::Config,
    embeds::EmbedFixer,
    gallery::GalleryClient,
    teamspeak::Teamspeak,
};
use serde::Deserialize;
use tokio::{signal::unix::SignalKind, sync::mpsc, task::JoinSet, time::sleep};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;
use twilight_gateway::{
    Event, EventTypeFlags, Intents, Shard, ShardId, StreamExt as _,
    error::{ReceiveMessageError, ReceiveMessageErrorType},
};
use twilight_http::Client;
use twilight_model::channel::message::AllowedMentions;

const DEFAULT_CONFIG_PATH: &str = "config/config.json";
const TEAMSPEAK_RECONNECT_DELAY: Duration = Duration::from_millis(500);
const GALLERY_RETRY_DELAY: Duration = Duration::from_secs(1);
/// Docker kills the container earlier, unless its stop timeout is increased
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(60);

#[tokio::main]
async fn main() -> ExitCode {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .init();

    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            error!(?error, "stopped");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> anyhow::Result<()> {
    let path = env::var_os("BLECHADLER_CONFIG").map_or(DEFAULT_CONFIG_PATH.into(), PathBuf::from);
    let config = Config::load(&path)?;
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .map_err(|_| anyhow!("crypto provider is already installed"))?;

    let args: Vec<_> = env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => run_bot(config).await,
        ["--check-config"] => {
            println!("{} ist in Ordnung", path.display());
            Ok(())
        }
        ["--gallery-export", folder] => {
            let http = Client::new(config.token.clone());
            let client = gallery_client(&config)?.context("gallery token is not set")?;
            bulk::export(&http, &client, &config, Path::new(folder)).await
        }
        ["--gallery-import", folder, selection] => {
            let client = gallery_client(&config)?.context("gallery token is not set")?;
            let selection = bulk::Selection::load(Path::new(folder), Path::new(selection))?;
            if !confirm(&format!(
                "{} Bilder und Videos auf {} veröffentlichen?",
                selection.len(),
                config.gallery.url
            ))? {
                println!("Abgebrochen, es wurde nichts hochgeladen.");
                return Ok(());
            }
            selection.upload(&client).await
        }
        _ => bail!(
            "unknown arguments, possible are: --check-config, --gallery-export <folder>, \
            --gallery-import <folder> <selection>"
        ),
    }
}

fn confirm(question: &str) -> anyhow::Result<bool> {
    print!("{question} [j/N] ");
    stdout().flush()?;
    let mut answer = String::new();
    stdin().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "j" | "J" | "ja"))
}

async fn run_bot(config: Config) -> anyhow::Result<()> {
    let token = config.token.clone();
    let bot = Arc::new(create_bot(config));
    bot.register_commands().await?;

    listen(bot, token).await
}

fn create_bot(config: Config) -> Bot {
    let http = Arc::new(
        Client::builder()
            .token(config.token.clone())
            // nobody gets pinged, unless a message explicitly allows it
            .default_allowed_mentions(AllowedMentions::default())
            .build(),
    );

    let (event_sender, events) = mpsc::channel(256);
    let teamspeak = Teamspeak::connect(
        config.teamspeak.clone(),
        TEAMSPEAK_RECONNECT_DELAY,
        event_sender,
    );
    tokio::spawn(announce(
        Arc::clone(&http),
        config.guild_id,
        config.teamspeak.clone(),
        events,
    ));

    let offtopic = Offtopic::new(config.guild_id, config.client_id, &config.offtopic);
    if offtopic.is_none() {
        warn!("offtopic is disabled, because the categories are not configured");
    }

    Bot {
        gallery: create_gallery(&config),
        http,
        teamspeak,
        offtopic,
        embeds: EmbedFixer::new(&config),
        config,
    }
}

/// Returns None, if there is no token
fn gallery_client(config: &Config) -> anyhow::Result<Option<GalleryClient>> {
    let token_from_env = env::var("GALLERY_TOKEN").ok();
    let Some(token) = config.gallery.token(token_from_env.as_deref()) else {
        return Ok(None);
    };
    if !config.gallery.token.is_empty() && config.gallery.token.trim() != token {
        warn!("GALLERY_TOKEN is used instead of the different token in the config file");
    }
    GalleryClient::new(&config.gallery.url, &token, GALLERY_RETRY_DELAY).map(Some)
}

/// Without a working gallery, everything else should still work
fn create_gallery(config: &Config) -> Option<Gallery> {
    if !config.gallery.is_configured() {
        info!("gallery is disabled, because no channels and roles are configured");
        return None;
    }
    match gallery_client(config) {
        Ok(Some(client)) => Some(Gallery::new(client, config.guild_id, &config.gallery)),
        Ok(None) => {
            error!("gallery is disabled, because its token is not set");
            None
        }
        Err(error) => {
            error!(?error, "gallery is disabled");
            None
        }
    }
}

/// Interactions don't need any intents, only the embed fixer does
async fn listen(bot: Arc<Bot>, token: String) -> anyhow::Result<()> {
    let mut intents = Intents::empty();
    let mut events = EventTypeFlags::READY | EventTypeFlags::INTERACTION_CREATE;
    if bot.embeds.is_some() {
        intents |= Intents::GUILD_MESSAGES | Intents::MESSAGE_CONTENT;
        events |= EventTypeFlags::MESSAGE_CREATE
            | EventTypeFlags::MESSAGE_UPDATE
            | EventTypeFlags::MESSAGE_DELETE
            | EventTypeFlags::MESSAGE_DELETE_BULK;
    }
    let mut shard = Shard::new(ShardId::ONE, token, intents);
    let mut terminate = tokio::signal::unix::signal(SignalKind::terminate())?;

    let mut commands = JoinSet::new();

    let result = loop {
        let event = tokio::select! {
            event = shard.next_event(events) => event,
            _ = terminate.recv() => break Ok(()),
            _ = tokio::signal::ctrl_c() => break Ok(()),
            // only removes it from the set
            Some(_) = commands.join_next() => continue,
        };
        let Some(event) = event else {
            break Err(anyhow!(
                "Discord closed the connection, is the token correct? reddit.enabled and instagram.enabled also need \
                the Message Content Intent in the Developer Portal"
            ));
        };
        match event {
            Ok(Event::Ready(ready)) => info!(user = ready.user.name, "connected to Discord"),
            Ok(Event::InteractionCreate(interaction)) => {
                let bot = Arc::clone(&bot);
                commands.spawn(async move { bot.handle(interaction.0).await });
            }
            Ok(Event::MessageCreate(message)) => {
                let bot = Arc::clone(&bot);
                commands.spawn(async move { bot.handle_message(message.message).await });
            }
            Ok(Event::MessageUpdate(message)) => {
                let bot = Arc::clone(&bot);
                commands.spawn(async move { bot.handle_edited_message(message.0).await });
            }
            Ok(Event::MessageDelete(deleted)) => {
                let bot = Arc::clone(&bot);
                commands.spawn(async move {
                    bot.handle_deleted_messages(deleted.channel_id, &[deleted.id])
                        .await;
                });
            }
            Ok(Event::MessageDeleteBulk(deleted)) => {
                let bot = Arc::clone(&bot);
                commands.spawn(async move {
                    bot.handle_deleted_messages(deleted.channel_id, &deleted.ids)
                        .await;
                });
            }
            Ok(_) => {}
            Err(error) => warn!(error = describe(&error), "could not receive event"),
        }
    };

    info!("shutting down");
    bot.stop();
    finish(commands, SHUTDOWN_TIMEOUT).await;
    result
}

/// The error itself contains the whole event, and its source can contain parts of it. Messages of members
/// don't belong in the logs.
fn describe(error: &ReceiveMessageError) -> String {
    #[derive(Deserialize)]
    struct EventType {
        t: String,
    }

    match error.kind() {
        ReceiveMessageErrorType::Deserializing { event } => {
            let event_type = serde_json::from_str::<EventType>(event).map(|event| event.t);
            let event_type = event_type.as_deref().unwrap_or("unknown");
            format!("event of type {event_type} could not be deserialized")
        }
        _ => format!("{error:?}"),
    }
}

/// Otherwise e.g. a new offtopic channel could be left behind without anyone who can see it
async fn finish(mut commands: JoinSet<()>, timeout: Duration) {
    if commands.is_empty() {
        return;
    }
    info!(count = commands.len(), "waiting for running commands");

    let all = async { while commands.join_next().await.is_some() {} };
    tokio::select! {
        () = all => {}
        () = sleep(timeout) => warn!("stopped commands which took too long"),
        _ = tokio::signal::ctrl_c() => warn!("stopped running commands"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    async fn is_finished(duration: Duration, timeout: Duration) -> bool {
        let finished = Arc::new(AtomicBool::new(false));
        let mut commands = JoinSet::new();
        let command = Arc::clone(&finished);
        commands.spawn(async move {
            sleep(duration).await;
            command.store(true, Ordering::Relaxed);
        });
        finish(commands, timeout).await;
        finished.load(Ordering::Relaxed)
    }

    #[test]
    fn messages_are_not_logged() {
        let describe_event = |event: &str| {
            let events = EventTypeFlags::MESSAGE_CREATE;
            describe(&twilight_gateway::parse(event.to_owned(), events).unwrap_err())
        };
        let event = r#"{ "op": 0, "s": 1, "t": "MESSAGE_CREATE", "d": { "content": "secret", "id": "secret" } }"#;

        let description = describe_event(event);
        assert!(description.contains("MESSAGE_CREATE"), "{description}");
        assert!(!description.contains("secret"), "{description}");
        assert!(!describe_event(r#"{ "content": "secret" "#).contains("secret"));
    }

    #[tokio::test]
    async fn running_commands_are_finished_before_stopping() {
        let (short, long) = (Duration::from_millis(20), Duration::from_secs(30));

        assert!(is_finished(short, long).await);
        assert!(!is_finished(long, short).await);
    }
}
