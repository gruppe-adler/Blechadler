//! Adds images and videos of a message to the gallery on the homepage

use std::{
    collections::HashMap,
    fmt::Write as _,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use anyhow::anyhow;
use tracing::{info, warn};
use twilight_http::Client;
use twilight_model::{
    application::{
        command::{Command, CommandType},
        interaction::application_command::CommandData,
    },
    channel::{
        Attachment, Message,
        message::{
            Component,
            component::{SelectMenuType, TextInputStyle},
        },
    },
    guild::PartialMember,
    id::{
        Id,
        marker::{ChannelMarker, GuildMarker, InteractionMarker, RoleMarker},
    },
    user::User,
};
use twilight_util::builder::{
    command::CommandBuilder,
    message::{LabelBuilder, SelectMenuBuilder, SelectMenuOptionBuilder, TextDisplayBuilder},
};

use crate::{
    config::GalleryConfig,
    discord::{
        MAX_MESSAGE_LENGTH, ModalFields, Responder, TextField, UserError, escape_markdown,
        has_any_role, truncate,
    },
    gallery::{
        Added, Fields, GalleryClient, IMAGE_TYPES, MAX_IMAGE_BYTES, MAX_IMAGE_PIXELS,
        MAX_TEXT_LENGTH, Size, UploadError,
    },
    youtube::find_video_ids,
};

pub const NAME: &str = "Zur Galerie hinzufügen";
/// Followed by the id of the interaction which opened the modal
pub const MODAL: &str = "gallery:";

const TITLE_FIELD: &str = "title";
const AUTHOR_FIELD: &str = "author";
const SIZE_FIELD: &str = "size";
const ITEMS_FIELD: &str = "items";

/// A select menu can't have more options
const MAX_ITEMS: usize = 25;
/// Opening a modal has to happen within three seconds
const NICKNAME_TIMEOUT: Duration = Duration::from_millis(1500);
const MODAL_LIFETIME: Duration = Duration::from_secs(60 * 60);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Item {
    Image {
        source: String,
        filename: String,
        content_type: &'static str,
        url: String,
    },
    Video {
        source: String,
        id: String,
    },
}

impl Item {
    fn source(&self) -> &str {
        match self {
            Self::Image { source, .. } | Self::Video { source, .. } => source,
        }
    }

    fn name(&self) -> String {
        match self {
            Self::Image { filename, .. } => filename.clone(),
            Self::Video { id, .. } => format!("YouTube-Video {id}"),
        }
    }
}

/// An opened modal. Its answer contains only the inputs, but not the message.
struct Pending {
    items: Vec<Item>,
    created_at: String,
    opened: Instant,
}

pub struct Gallery {
    client: GalleryClient,
    guild_id: Id<GuildMarker>,
    channel_ids: Vec<Id<ChannelMarker>>,
    allowed_roles: Vec<Id<RoleMarker>>,
    pending: Mutex<HashMap<String, Pending>>,
    /// The homepage processes one image at a time anyway, so don't send several at once
    uploading: tokio::sync::Mutex<()>,
}

pub fn command() -> Command {
    // message commands can't have a description
    CommandBuilder::new(NAME, "", CommandType::Message).build()
}

impl Gallery {
    pub fn new(client: GalleryClient, guild_id: Id<GuildMarker>, config: &GalleryConfig) -> Self {
        Self {
            client,
            guild_id,
            channel_ids: config.discord_channel_ids.clone(),
            allowed_roles: config.allowed_roles.clone(),
            pending: Mutex::default(),
            uploading: tokio::sync::Mutex::default(),
        }
    }

    fn check_role(&self, member: &PartialMember) -> Result<(), UserError> {
        if has_any_role(member, &self.allowed_roles) {
            Ok(())
        } else {
            Err(UserError::new(
                "Diggi du darfst nichts zur Galerie hinzufügen 🥱",
            ))
        }
    }

    pub async fn run(
        &self,
        http: &Client,
        interaction_id: Id<InteractionMarker>,
        channel_id: Option<Id<ChannelMarker>>,
        data: &CommandData,
        member: &PartialMember,
        responder: &Responder,
    ) -> anyhow::Result<()> {
        if !channel_id.is_some_and(|id| self.channel_ids.contains(&id)) {
            let channels: Vec<_> = self
                .channel_ids
                .iter()
                .map(|id| format!("<#{id}>"))
                .collect();
            return Err(
                UserError::new(format!("Das geht nur in {} 🙄", channels.join(", "))).into(),
            );
        }
        self.check_role(member)?;

        let message = data
            .target_id
            .zip(data.resolved.as_ref())
            .and_then(|(id, resolved)| resolved.messages.get(&id.cast()))
            .ok_or_else(|| anyhow!("message is missing"))?;

        let items = find_items(message);
        if items.is_empty() {
            return Err(UserError::new(
                "Hier gibt es nichts für die Galerie 🤔 Es gehen JPEG-, PNG- und WebP-Bilder bis 40 MB \
                und Links zu YouTube-Videos.",
            )
            .into());
        }

        let author = self.nickname(http, &message.author).await;
        let modal = modal_components(&items, &author);

        let key = interaction_id.to_string();
        let custom_id = format!("{MODAL}{key}");
        self.remember(
            key,
            Pending {
                items,
                created_at: message.timestamp.iso_8601().to_string(),
                opened: Instant::now(),
            },
        );
        responder.modal(custom_id, NAME, modal).await
    }

    /// Falls back to the username and not to the display name, because that's often a real name
    async fn nickname(&self, http: &Client, user: &User) -> String {
        let request = async {
            anyhow::Ok(
                http.guild_member(self.guild_id, user.id)
                    .await?
                    .model()
                    .await?
                    .nick,
            )
        };
        match tokio::time::timeout(NICKNAME_TIMEOUT, request).await {
            Ok(Ok(nickname)) => nickname,
            Ok(Err(error)) => {
                info!(?error, "could not load nickname");
                None
            }
            Err(_) => None,
        }
        .unwrap_or_else(|| user.name.clone())
    }

    fn remember(&self, key: String, pending: Pending) {
        let mut all = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|_, pending| pending.opened.elapsed() < MODAL_LIFETIME);
        all.insert(key, pending);
    }

    pub async fn submit(
        &self,
        key: &str,
        fields: &ModalFields,
        member: &PartialMember,
        responder: &Responder,
    ) -> anyhow::Result<()> {
        self.check_role(member)?;

        let pending = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key)
            .ok_or_else(|| {
                UserError::new("Das hat zu lange gedauert 😴 Öffne das Formular bitte nochmal.")
            })?;
        responder.defer(true).await?;

        let items = selected_items(pending.items, fields.values(ITEMS_FIELD));
        let mut report = String::new();

        let _uploading = self.uploading.lock().await;
        for (index, item) in items.iter().enumerate() {
            let name = escape_markdown(&truncate(&item.name(), 60));
            let result = self.upload(item, fields, &pending.created_at).await;
            let _ = match &result {
                Ok(Added::New) => writeln!(report, "✅ {name}: hinzugefügt"),
                Ok(Added::AlreadyThere) => {
                    writeln!(report, "☑️ {name}: war schon in der Galerie")
                }
                Err(error) => {
                    writeln!(report, "❌ {name}: {}", truncate(&error.to_string(), 300))
                }
            };
            let is_unavailable = matches!(result, Err(UploadError::Unavailable(_)));
            if is_unavailable && index + 1 < items.len() {
                report.push_str("Den Rest habe ich deshalb gar nicht erst versucht.\n");
            }

            // also shows the progress. If it fails, the upload should continue nevertheless.
            if let Err(error) = responder.edit(&truncate(&report, MAX_MESSAGE_LENGTH)).await {
                warn!(?error, "could not show upload progress");
            }
            if is_unavailable {
                break;
            }
        }
        Ok(())
    }

    async fn upload(
        &self,
        item: &Item,
        form: &ModalFields,
        created_at: &str,
    ) -> Result<Added, UploadError> {
        let text = |id| truncate(form.text(id), MAX_TEXT_LENGTH.into());
        let fields = |source: &str, author| Fields {
            source: source.to_owned(),
            title: text(TITLE_FIELD),
            author,
            size: match form.text(SIZE_FIELD) {
                "full" => Size::Full,
                "third" => Size::Third,
                _ => Size::Half,
            },
            created_at: created_at.to_owned(),
        };

        let result = match item {
            Item::Image {
                source,
                content_type,
                url,
                ..
            } => {
                let data = self.client.download(url).await?;
                self.client
                    .add_image(data, content_type, &fields(source, text(AUTHOR_FIELD)))
                    .await
            }
            // without an author the homepage uses the YouTube channel
            Item::Video { source, id } => {
                self.client
                    .add_video(id, &fields(source, String::new()))
                    .await
            }
        };
        // without the url, because everyone who has it can open the image
        info!(source = item.source(), ?result, "gallery upload");
        result
    }
}

fn supported_type(attachment: &Attachment) -> Option<&'static str> {
    let content_type = attachment.content_type.as_deref()?;
    let content_type = content_type.split(';').next()?.trim();
    IMAGE_TYPES
        .into_iter()
        .find(|supported| supported.eq_ignore_ascii_case(content_type))
}

fn find_items(message: &Message) -> Vec<Item> {
    let images = message.attachments.iter().filter_map(|attachment| {
        let pixels = attachment.width.unwrap_or(0) * attachment.height.unwrap_or(0);
        if attachment.size > MAX_IMAGE_BYTES || pixels > MAX_IMAGE_PIXELS {
            return None;
        }
        Some(Item::Image {
            source: format!("discord:{}", attachment.id),
            filename: attachment.filename.clone(),
            content_type: supported_type(attachment)?,
            url: attachment.url.clone(),
        })
    });
    let videos = find_video_ids(&message.content)
        .into_iter()
        .map(|id| Item::Video {
            source: format!("discord:{}:{id}", message.id),
            id,
        });
    images.chain(videos).take(MAX_ITEMS).collect()
}

fn modal_components(items: &[Item], author: &str) -> Vec<Component> {
    let mut components = vec![
        Component::TextDisplay(
            TextDisplayBuilder::new(
                "Alles, was du hier abschickst, ist danach **öffentlich** auf gruppe-adler.de zu sehen. \
                Löschen geht nur auf der Homepage, nicht hier im Discord.",
            )
            .build(),
        ),
        TextField {
            id: TITLE_FIELD,
            label: "Titel",
            description: Some("Gilt für alles Ausgewählte. Videos heißen sonst wie auf YouTube."),
            placeholder: None,
            value: None,
            max_length: MAX_TEXT_LENGTH,
            required: false,
            style: TextInputStyle::Short,
        }
        .into(),
    ];

    if items.iter().any(|item| matches!(item, Item::Image { .. })) {
        components.push(
            TextField {
                id: AUTHOR_FIELD,
                label: "Von wem sind die Bilder?",
                description: Some("Bitte keine echten Namen!"),
                placeholder: None,
                value: Some(truncate(author, MAX_TEXT_LENGTH.into())),
                max_length: MAX_TEXT_LENGTH,
                required: false,
                style: TextInputStyle::Short,
            }
            .into(),
        );
    }

    let sizes = [
        ("full", "Volle Breite"),
        ("half", "Halbe Breite"),
        ("third", "Ein Drittel"),
    ];
    let mut size = SelectMenuBuilder::new(SIZE_FIELD, SelectMenuType::Text);
    for (value, label) in sizes {
        size = size.option(SelectMenuOptionBuilder::new(label, value).default(value == "half"));
    }
    components.push(Component::Label(
        LabelBuilder::new("Größe", Component::SelectMenu(size.build())).build(),
    ));

    if items.len() > 1 {
        let max_values = u8::try_from(items.len()).unwrap_or(u8::MAX);
        let mut select = SelectMenuBuilder::new(ITEMS_FIELD, SelectMenuType::Text)
            .min_values(1)
            .max_values(max_values);
        for (index, item) in items.iter().enumerate() {
            // the names alone could be the same, e.g. image.png
            let label = truncate(&format!("{}. {}", index + 1, item.name()), 100);
            select =
                select.option(SelectMenuOptionBuilder::new(label, index.to_string()).default(true));
        }
        components.push(Component::Label(
            LabelBuilder::new(
                "Was soll in die Galerie?",
                Component::SelectMenu(select.build()),
            )
            .build(),
        ));
    }
    components
}

/// With a single item there is nothing to select
fn selected_items(items: Vec<Item>, selected: &[String]) -> Vec<Item> {
    if items.len() == 1 {
        return items;
    }
    items
        .into_iter()
        .enumerate()
        .filter(|(index, _)| selected.contains(&index.to_string()))
        .map(|(_, item)| item)
        .collect()
}
