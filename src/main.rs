use std::{env, path::PathBuf, process::ExitCode, sync::Arc, time::Duration};

use anyhow::{Context as _, anyhow};
use blechadler::{
    bot::Bot,
    commands::{gallery::Gallery, offtopic::Offtopic, teamspeak::announce},
    config::Config,
    gallery::GalleryClient,
    teamspeak::Teamspeak,
};
use tokio::{signal::unix::SignalKind, sync::mpsc};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;
use twilight_gateway::{Event, EventTypeFlags, Intents, Shard, ShardId, StreamExt as _};
use twilight_http::Client;
use twilight_model::channel::message::AllowedMentions;

const DEFAULT_CONFIG_PATH: &str = "config/config.json";
const TEAMSPEAK_RECONNECT_DELAY: Duration = Duration::from_millis(500);
const GALLERY_RETRY_DELAY: Duration = Duration::from_secs(1);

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
    if env::args().nth(1).as_deref() == Some("--check-config") {
        println!("{} ist in Ordnung", path.display());
        return Ok(());
    }

    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .map_err(|_| anyhow!("crypto provider is already installed"))?;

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

    let offtopic = Offtopic::new(config.guild_id, &config.offtopic);
    if offtopic.is_none() {
        warn!("offtopic is disabled, because the categories are not configured");
    }

    Bot {
        gallery: create_gallery(&config),
        http,
        teamspeak,
        offtopic,
        config,
    }
}

/// Without a working gallery, everything else should still work
fn create_gallery(config: &Config) -> Option<Gallery> {
    if !config.gallery.is_configured() {
        info!("gallery is disabled, because no channels and roles are configured");
        return None;
    }
    let token_from_env = env::var("GALLERY_TOKEN").ok();
    let Some(token) = config.gallery.token(token_from_env.as_deref()) else {
        error!("gallery is disabled, because its token is not set");
        return None;
    };
    if !config.gallery.token.is_empty() && config.gallery.token.trim() != token {
        warn!("GALLERY_TOKEN is used instead of the different token in the config file");
    }
    match GalleryClient::new(&config.gallery.url, &token, GALLERY_RETRY_DELAY) {
        Ok(client) => Some(Gallery::new(client, config.guild_id, &config.gallery)),
        Err(error) => {
            error!(?error, "gallery is disabled");
            None
        }
    }
}

/// Interactions don't need any intents
async fn listen(bot: Arc<Bot>, token: String) -> anyhow::Result<()> {
    let mut shard = Shard::new(ShardId::ONE, token, Intents::empty());
    let mut terminate = tokio::signal::unix::signal(SignalKind::terminate())?;
    let events = EventTypeFlags::READY | EventTypeFlags::INTERACTION_CREATE;

    loop {
        let event = tokio::select! {
            event = shard.next_event(events) => event,
            _ = terminate.recv() => break,
            _ = tokio::signal::ctrl_c() => break,
        };
        match event.context("Discord closed the connection, is the token correct?")? {
            Ok(Event::Ready(ready)) => info!(user = ready.user.name, "connected to Discord"),
            Ok(Event::InteractionCreate(interaction)) => {
                let bot = Arc::clone(&bot);
                tokio::spawn(async move { bot.handle(interaction.0).await });
            }
            Ok(_) => {}
            Err(error) => warn!(?error, "could not receive event"),
        }
    }

    info!("shutting down");
    Ok(())
}
