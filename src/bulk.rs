//! Imports what was posted in the gallery channels before the bot had the command for it.
//! Someone has to choose what gets published, so it's split into an export and an import.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, bail};
use serde::{Deserialize, Serialize};
use tokio::fs;
use twilight_http::Client;
use twilight_model::{
    channel::Message,
    id::{
        Id,
        marker::{ChannelMarker, UserMarker},
    },
};

use crate::{
    commands::gallery::nickname,
    config::Config,
    discord::truncate,
    gallery::{Added, Fields, GalleryClient, MAX_TEXT_LENGTH, Size, UploadError},
    item::{Item, find_items},
};

/// The page to choose what gets published
const PAGE: &str = include_str!("bulk.html");
const ENTRIES_FILE: &str = "items.json";
const PAGE_SIZE: u16 = 100;

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    source: String,
    name: String,
    author: String,
    created_at: String,
    /// To the message
    link: String,
    media: Media,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum Media {
    Image { file: String, content_type: String },
    Video { id: String },
}

/// Saves everything from the gallery channels and a page to choose from it
pub async fn export(
    http: &Client,
    client: &GalleryClient,
    config: &Config,
    folder: &Path,
) -> anyhow::Result<()> {
    fs::create_dir_all(folder.join("images"))
        .await
        .with_context(|| format!("could not create {}", folder.display()))?;

    let mut export = Export {
        http,
        client,
        config,
        folder,
        nicknames: HashMap::new(),
        entries: Vec::new(),
        skipped: 0,
        failed: 0,
    };
    for &channel_id in &config.gallery.discord_channel_ids {
        export.add_channel(channel_id).await?;
    }

    let Export {
        mut entries,
        skipped,
        failed,
        ..
    } = export;
    entries.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    let json = serde_json::to_string(&entries)?;
    fs::write(folder.join("data.js"), format!("window.ITEMS = {json};")).await?;
    fs::write(folder.join(ENTRIES_FILE), json).await?;
    fs::write(folder.join("index.html"), PAGE).await?;

    println!(
        "{} Bilder und Videos gespeichert. {skipped} andere oder zu große Dateien ausgelassen.",
        entries.len()
    );
    println!(
        "Zum Auswählen im Browser öffnen: {}",
        folder.join("index.html").display()
    );
    if failed > 0 {
        bail!("{failed} images could not be downloaded, start the export again to retry them");
    }
    Ok(())
}

struct Export<'a> {
    http: &'a Client,
    client: &'a GalleryClient,
    config: &'a Config,
    folder: &'a Path,
    nicknames: HashMap<Id<UserMarker>, String>,
    entries: Vec<Entry>,
    skipped: usize,
    failed: usize,
}

impl Export<'_> {
    async fn add_channel(&mut self, channel_id: Id<ChannelMarker>) -> anyhow::Result<()> {
        let mut before = None;
        let mut count = 0;
        // Discord never hides messages from or to the bot, so they don't tell if the intent is missing.
        // The user of a bot has the same id as its application.
        let bot_id = self.config.client_id.cast::<UserMarker>();
        let mut could_be_hidden = false;
        let mut has_content = false;

        loop {
            let request = self.http.channel_messages(channel_id);
            // from new to old
            let messages = match before {
                Some(id) => request.before(id).limit(PAGE_SIZE).await,
                None => request.limit(PAGE_SIZE).await,
            }
            .with_context(|| format!("could not read channel {channel_id}"))?
            .models()
            .await?;

            count += messages.len();
            before = messages.last().map(|message| message.id);
            for message in &messages {
                let is_always_visible = message.author.id == bot_id
                    || message.mentions.iter().any(|mention| mention.id == bot_id);
                if !is_always_visible {
                    could_be_hidden = true;
                    has_content |= !message.content.is_empty() || !message.attachments.is_empty();
                }
                // right now, because the links to the attachments expire
                self.add_message(message).await?;
            }
            println!(
                "{count} Nachrichten gelesen, {} gefunden",
                self.entries.len()
            );

            if messages.len() < PAGE_SIZE.into() {
                break;
            }
        }

        if could_be_hidden && !has_content {
            bail!(
                "Discord hides the content of all messages in channel {channel_id}. \
                Turn on the Message Content Intent of the bot in the Developer Portal."
            );
        }
        Ok(())
    }

    async fn add_message(&mut self, message: &Message) -> anyhow::Result<()> {
        let items = find_items(message);
        let images = items
            .iter()
            .filter(|item| matches!(item, Item::Image { .. }))
            .count();
        self.skipped += message.attachments.len() - images;
        if items.is_empty() {
            return Ok(());
        }

        let author = if let Some(nickname) = self.nicknames.get(&message.author.id) {
            nickname.clone()
        } else {
            let nickname = nickname(self.http, self.config.guild_id, &message.author).await;
            self.nicknames.insert(message.author.id, nickname.clone());
            nickname
        };

        for item in items {
            let entry = Entry {
                source: item.source().to_owned(),
                name: item.name(),
                author: author.clone(),
                created_at: message.timestamp.iso_8601().to_string(),
                link: format!(
                    "https://discord.com/channels/{}/{}/{}",
                    self.config.guild_id, message.channel_id, message.id
                ),
                media: match item {
                    Item::Video { id, .. } => Media::Video { id },
                    Item::Image {
                        source,
                        content_type,
                        url,
                        size,
                        ..
                    } => {
                        // the original name could be the same as of another image
                        let id = source.trim_start_matches("discord:");
                        let extension = content_type.trim_start_matches("image/");
                        let file = format!("images/{id}.{extension}");
                        if !self.download(&url, size, &file).await? {
                            self.failed += 1;
                            continue;
                        }
                        Media::Image {
                            file,
                            content_type: content_type.to_owned(),
                        }
                    }
                },
            };
            self.entries.push(entry);
        }
        Ok(())
    }

    /// Images of an earlier, interrupted export are kept
    async fn download(&self, url: &str, size: u64, file: &str) -> anyhow::Result<bool> {
        let path = self.folder.join(file);
        if fs::metadata(&path)
            .await
            .is_ok_and(|metadata| metadata.len() == size)
        {
            return Ok(true);
        }
        match self.client.download(url).await {
            Ok(data) => {
                fs::write(&path, data)
                    .await
                    .with_context(|| format!("could not write {}", path.display()))?;
                Ok(true)
            }
            Err(error) => {
                println!("{file}: {error}");
                Ok(false)
            }
        }
    }
}

/// The file which is saved by the page
#[derive(Deserialize)]
struct SelectionFile {
    items: Vec<SelectedItem>,
}

#[derive(Deserialize)]
struct SelectedItem {
    source: String,
    title: String,
    author: String,
    size: Size,
}

pub struct Selection {
    folder: PathBuf,
    items: Vec<(Entry, SelectedItem)>,
}

impl Selection {
    pub fn load(folder: &Path, selection: &Path) -> anyhow::Result<Self> {
        let read = |path: &Path| {
            std::fs::read_to_string(path)
                .with_context(|| format!("could not read {}", path.display()))
        };
        let entries: Vec<Entry> = serde_json::from_str(&read(&folder.join(ENTRIES_FILE))?)
            .context("export is damaged, start it again")?;
        let selected: SelectionFile = serde_json::from_str(&read(selection)?)
            .with_context(|| format!("{} is not a saved selection", selection.display()))?;

        let mut entries: HashMap<_, _> = entries
            .into_iter()
            .map(|entry| (entry.source.clone(), entry))
            .collect();
        let mut seen = HashSet::new();
        let items = selected
            .items
            .into_iter()
            .filter(|item| seen.insert(item.source.clone()))
            .map(|item| {
                let entry = entries
                    .remove(&item.source)
                    .with_context(|| format!("{} is not in {}", item.source, folder.display()))?;
                Ok((entry, item))
            })
            .collect::<anyhow::Result<_>>()?;

        Ok(Self {
            folder: folder.to_owned(),
            items,
        })
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// One after another, because the homepage processes only one at a time
    pub async fn upload(&self, client: &GalleryClient) -> anyhow::Result<()> {
        let (mut added, mut skipped, mut failed) = (0, 0, 0);

        for (index, (entry, selected)) in self.items.iter().enumerate() {
            let result = self.upload_item(client, entry, selected).await?;
            let status = match &result {
                Ok(Added::New) => {
                    added += 1;
                    "hinzugefügt".to_owned()
                }
                Ok(Added::AlreadyThere) => {
                    skipped += 1;
                    "war schon in der Galerie".to_owned()
                }
                Err(error) => {
                    failed += 1;
                    format!("FEHLER: {error}")
                }
            };
            println!(
                "[{}/{}] {} ({}): {status}",
                index + 1,
                self.items.len(),
                entry.name,
                entry.link
            );
            if let Err(UploadError::Unavailable(_)) = result {
                bail!("the homepage does not work, start the import again later");
            }
        }

        println!("{added} hinzugefügt, {skipped} schon vorhanden, {failed} fehlgeschlagen");
        if failed > 0 {
            bail!("{failed} items could not be added");
        }
        Ok(())
    }

    /// The outer error is a problem on this computer
    async fn upload_item(
        &self,
        client: &GalleryClient,
        entry: &Entry,
        selected: &SelectedItem,
    ) -> anyhow::Result<Result<Added, UploadError>> {
        let text = |text: &str| truncate(text.trim(), MAX_TEXT_LENGTH.into());
        let mut fields = Fields {
            source: entry.source.clone(),
            title: text(&selected.title),
            author: String::new(), // videos show the channel
            size: selected.size,
            created_at: entry.created_at.clone(),
        };

        Ok(match &entry.media {
            Media::Image { file, content_type } => {
                fields.author = text(&selected.author);
                let path = self.folder.join(file);
                let data = fs::read(&path)
                    .await
                    .with_context(|| format!("could not read {}", path.display()))?;
                client.add_image(data.into(), content_type, &fields).await
            }
            Media::Video { id } => client.add_video(id, &fields).await,
        })
    }
}
