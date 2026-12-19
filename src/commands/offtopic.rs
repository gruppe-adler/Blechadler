//! Lets members manage the offtopic channels

use std::{
    cmp::Ordering,
    collections::HashMap,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use anyhow::{Context as _, anyhow};
use tokio::time::timeout;
use tracing::warn;
use twilight_http::Client;
use twilight_model::{
    application::{
        command::{Command, CommandType},
        interaction::application_command::{CommandData, CommandDataOption, CommandOptionValue},
    },
    channel::{
        Channel, ChannelType,
        message::component::TextInputStyle,
        permission_overwrite::{PermissionOverwrite, PermissionOverwriteType},
    },
    guild::{PartialMember, Permissions},
    http::channel_position::Position,
    id::{
        Id,
        marker::{
            ApplicationMarker, ChannelMarker, GenericMarker, GuildMarker, RoleMarker, UserMarker,
        },
    },
};
use twilight_util::builder::command::{ChannelBuilder, CommandBuilder, SubCommandBuilder};

use crate::{
    config::OfftopicConfig,
    discord::{ModalFields, Responder, TextField, UserError, has_any_role},
};

pub const NAME: &str = "offtopic";
pub const CREATE_MODAL: &str = "offtopic-create";
/// Followed by the id of the channel
pub const EDIT_MODAL: &str = "offtopic-edit:";

const NAME_FIELD: &str = "channel_name";
const ROLE_FIELD: &str = "role_name";
const DESCRIPTION_FIELD: &str = "description";
const ROLE_PREFIX: &str = "OT_";
const DONE: &str = "Bin fertig 😎";

/// Discord allows only this many changes of the name or topic of a channel in `EDIT_PERIOD`
const MAX_EDITS: usize = 2;
const EDIT_PERIOD: Duration = Duration::from_secs(10 * 60);
/// Above this limit the client would repeat the request until Discord accepts it
const EDIT_TIMEOUT: Duration = Duration::from_secs(15);

pub struct Offtopic {
    guild_id: Id<GuildMarker>,
    bot_id: Id<UserMarker>,
    allowed_roles: Vec<Id<RoleMarker>>,
    main: Id<ChannelMarker>,
    archive: Id<ChannelMarker>,
    /// When the channels were edited
    edits: Mutex<HashMap<Id<ChannelMarker>, Vec<Instant>>>,
}

pub fn command() -> Command {
    let channel = |description| ChannelBuilder::new("channel", description).required(true);

    CommandBuilder::new(NAME, "Manage offtopic channels", CommandType::ChatInput)
        .option(SubCommandBuilder::new(
            "create",
            "Create a offtopic channel",
        ))
        .option(
            SubCommandBuilder::new("archive", "Archive a offtopic channel")
                .option(channel("Channel to archive")),
        )
        .option(
            SubCommandBuilder::new("unarchive", "Unarchive a offtopic channel")
                .option(channel("Channel to unarchive")),
        )
        .option(
            SubCommandBuilder::new("edit", "Edit a offtopic channel")
                .option(channel("Channel to edit")),
        )
        .option(SubCommandBuilder::new(
            "order",
            "Order offtopic channels alphabetically",
        ))
        .build()
}

impl Offtopic {
    /// Returns None, if the categories aren't configured
    pub fn new(
        guild_id: Id<GuildMarker>,
        client_id: Id<ApplicationMarker>,
        config: &OfftopicConfig,
    ) -> Option<Self> {
        Some(Self {
            guild_id,
            // the user of a bot has the same id as its application
            bot_id: client_id.cast(),
            allowed_roles: config.allowed_roles.clone(),
            main: config.main_category?,
            archive: config.archive_category?,
            edits: Mutex::default(),
        })
    }

    fn check_role(&self, member: &PartialMember) -> Result<(), UserError> {
        if has_any_role(member, &self.allowed_roles) {
            Ok(())
        } else {
            Err(UserError::new("Diggi du bist ja gar kein Adler 🥱"))
        }
    }

    pub async fn run(
        &self,
        http: &Client,
        data: &CommandData,
        member: &PartialMember,
        responder: &Responder,
    ) -> anyhow::Result<()> {
        self.check_role(member)?;

        let Some(CommandDataOption {
            name,
            value: CommandOptionValue::SubCommand(options),
        }) = data.options.first()
        else {
            return Err(anyhow!("subcommand is missing"));
        };

        match name.as_str() {
            "create" => Self::show_create_modal(responder).await,
            "edit" => {
                self.show_edit_modal(http, visible_channel(data, options)?, responder)
                    .await
            }
            "archive" => {
                let channel_id = visible_channel(data, options)?;
                responder.defer(true).await?;
                self.move_channel(http, channel_id, self.main, self.archive)
                    .await?;
                responder.edit(DONE).await
            }
            "unarchive" => {
                let channel_id = visible_channel(data, options)?;
                responder.defer(true).await?;
                self.move_channel(http, channel_id, self.archive, self.main)
                    .await?;
                responder.edit(DONE).await
            }
            "order" => {
                responder.defer(true).await?;
                self.order_category(http, self.main).await?;
                self.order_category(http, self.archive).await?;
                responder.edit(DONE).await
            }
            _ => Err(UserError::new(format!(
                "Ich hab das Command {name} nicht gefunden du Dulli 🙄"
            ))
            .into()),
        }
    }

    async fn show_create_modal(responder: &Responder) -> anyhow::Result<()> {
        let fields = vec![
            TextField {
                id: NAME_FIELD,
                label: "Channel Name",
                description: None,
                placeholder: Some("r6-siege"),
                value: None,
                max_length: 100,
                required: true,
                style: TextInputStyle::Short,
            }
            .into(),
            TextField {
                id: ROLE_FIELD,
                label: "Rollen Name",
                description: Some("Wenn du nichts angibst, heißt die Rolle wie der Channel"),
                placeholder: Some("R6Siege"),
                value: None,
                max_length: 97, // together with the prefix a role name can have 100 characters
                required: false,
                style: TextInputStyle::Short,
            }
            .into(),
            description_field(None),
        ];
        responder
            .modal(
                CREATE_MODAL.to_owned(),
                "Offtopic Channel erstellen",
                fields,
            )
            .await
    }

    pub async fn submit_create(
        &self,
        http: &Client,
        fields: &ModalFields,
        member: &PartialMember,
        user_id: Id<UserMarker>,
        responder: &Responder,
    ) -> anyhow::Result<()> {
        self.check_role(member)?;

        let name = fields.text(NAME_FIELD);
        let role_name = match fields.text(ROLE_FIELD) {
            "" => name,
            role_name => role_name,
        };
        // a channel name can be longer than the name of a role without prefix
        let role_name: String = format!("{ROLE_PREFIX}{role_name}")
            .chars()
            .take(100)
            .collect();

        responder
            .reply_ephemeral(&format!(
                "Warte digga ich erstelle nen channel mit dem Namen {name} und der Permission {role_name}"
            ))
            .await?;

        let role = http
            .create_role(self.guild_id)
            .name(&role_name)
            .permissions(Permissions::empty())
            .await?
            .model()
            .await?;

        let channel = self
            .create_channel(http, name, fields.text(DESCRIPTION_FIELD), role.id)
            .await;
        let channel = match channel {
            Ok(channel) => channel,
            Err(error) => {
                // otherwise every failed try would leave a role behind, or even a channel nobody can see
                self.delete_leftover_channel(http, role.id).await;
                self.delete_unused_role(http, role.id).await;
                return Err(error);
            }
        };

        let added = http.add_guild_member_role(self.guild_id, user_id, role.id);
        if let Err(error) = added.await {
            // without the role the user can't see the channel and would create another one
            if let Err(error) = http.delete_channel(channel.id).await {
                warn!(?error, "could not delete unused channel");
            }
            self.delete_unused_role(http, role.id).await;
            return Err(error.into());
        }
        self.try_order_category(http, self.main).await;

        responder
            .edit(&format!(
                "Diggi 😎 bin fertig. Viel Spaß mit deinem Channel <#{}>!",
                channel.id
            ))
            .await
    }

    async fn delete_unused_role(&self, http: &Client, role_id: Id<RoleMarker>) {
        if let Err(error) = http.delete_role(self.guild_id, role_id).await {
            warn!(?error, "could not delete unused role");
        }
    }

    /// Discord can create the channel, although its answer got lost. The role was created just before,
    /// so a channel which knows it can't be any other one.
    async fn delete_leftover_channel(&self, http: &Client, role_id: Id<RoleMarker>) {
        let result = async {
            let channels = http.guild_channels(self.guild_id).await?.models().await?;
            let leftover = channels.into_iter().find(|channel| {
                channel.parent_id == Some(self.main)
                    && channel
                        .permission_overwrites
                        .iter()
                        .flatten()
                        .any(|overwrite| overwrite.id == role_id.cast())
            });
            if let Some(channel) = leftover {
                http.delete_channel(channel.id).await?;
            }
            anyhow::Ok(())
        };
        if let Err(error) = result.await {
            warn!(?error, "an unused channel could be left over");
        }
    }

    /// The channel is never visible for @everyone, not even for a moment
    async fn create_channel(
        &self,
        http: &Client,
        name: &str,
        description: &str,
        role_id: Id<RoleMarker>,
    ) -> anyhow::Result<Channel> {
        let category = self.load_channel(http, self.main).await?;
        let permissions = private_permissions(&category, self.guild_id, self.bot_id, role_id);

        let channel = http
            .create_guild_channel(self.guild_id, name)
            .kind(ChannelType::GuildText)
            .parent_id(self.main)
            .topic(description)
            .permission_overwrites(&permissions)
            .await?
            .model()
            .await?;
        Ok(channel)
    }

    async fn show_edit_modal(
        &self,
        http: &Client,
        channel_id: Id<ChannelMarker>,
        responder: &Responder,
    ) -> anyhow::Result<()> {
        let channel = self.load_channel(http, channel_id).await?;
        self.check_category(&channel)?;
        // before someone writes a description for nothing
        self.check_edits(channel_id)?;

        let fields = vec![
            TextField {
                id: NAME_FIELD,
                label: "Channel Name",
                description: None,
                placeholder: Some("r6-siege"),
                value: channel.name,
                max_length: 100,
                required: true,
                style: TextInputStyle::Short,
            }
            .into(),
            description_field(channel.topic),
        ];
        responder
            .modal(
                format!("{EDIT_MODAL}{channel_id}"),
                "Offtopic Channel bearbeiten",
                fields,
            )
            .await
    }

    pub async fn submit_edit(
        &self,
        http: &Client,
        channel_id: Id<ChannelMarker>,
        fields: &ModalFields,
        member: &PartialMember,
        responder: &Responder,
    ) -> anyhow::Result<()> {
        self.check_role(member)?;
        responder.defer(true).await?;

        let channel = self.load_channel(http, channel_id).await?;
        let category = self.check_category(&channel)?;

        let name = fields.text(NAME_FIELD);
        let topic = fields.text(DESCRIPTION_FIELD);
        let is_renamed = channel.name.as_deref() != Some(name);
        let has_new_topic = channel.topic.as_deref().unwrap_or_default() != topic;

        if is_renamed || has_new_topic {
            self.check_edits(channel_id)?;
            let mut update = http.update_channel(channel_id);
            if is_renamed {
                update = update.name(name);
            }
            if has_new_topic {
                update = update.topic(topic);
            }
            timeout(EDIT_TIMEOUT, update).await.map_err(|_| {
                UserError::new(
                    "Discord lässt mich den Channel gerade nicht ändern 😴 Versuch es in zehn Minuten nochmal.",
                )
            })??;
            self.remember_edit(channel_id);
        }
        self.try_order_category(http, category).await;

        responder
            .edit(&format!(
                "Diggi 😎 bin fertig. <#{channel_id}> wurde nach deinen Wünschen editiert!\n\
                **Die Gruppe musst aber selber anpassen!**"
            ))
            .await
    }

    fn check_edits(&self, channel_id: Id<ChannelMarker>) -> Result<(), UserError> {
        let mut edits = self.edits.lock().unwrap_or_else(PoisonError::into_inner);
        edits.retain(|_, times| {
            times.retain(|time| time.elapsed() < EDIT_PERIOD);
            !times.is_empty()
        });

        match edits.get(&channel_id).map(Vec::as_slice) {
            Some(times @ [oldest, ..]) if times.len() >= MAX_EDITS => {
                let wait = EDIT_PERIOD.saturating_sub(oldest.elapsed());
                Err(UserError::new(format!(
                    "Discord erlaubt nur {MAX_EDITS} Änderungen in zehn Minuten 😴 \
                    Versuch es in {} min nochmal.",
                    wait.as_secs().div_ceil(60).max(1)
                )))
            }
            _ => Ok(()),
        }
    }

    fn remember_edit(&self, channel_id: Id<ChannelMarker>) {
        self.edits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(channel_id)
            .or_default()
            .push(Instant::now());
    }

    async fn move_channel(
        &self,
        http: &Client,
        channel_id: Id<ChannelMarker>,
        from: Id<ChannelMarker>,
        to: Id<ChannelMarker>,
    ) -> anyhow::Result<()> {
        let channel = self.load_channel(http, channel_id).await?;
        if channel.parent_id == Some(to) {
            return Err(UserError::new(format!(
                "Diggi 🤔 der Channel ist doch schon in <#{to}> 😑"
            ))
            .into());
        }
        if channel.parent_id != Some(from) {
            return Err(UserError::new(format!(
                "Diggi 🤔 der Channel ist doch gar nicht in <#{from}> 😑"
            ))
            .into());
        }

        // the permissions of the channel stay as they are
        http.update_channel(channel_id).parent_id(Some(to)).await?;
        self.try_order_category(http, to).await;
        Ok(())
    }

    /// After another change, which already worked. So this is no reason to report a failure.
    async fn try_order_category(&self, http: &Client, category: Id<ChannelMarker>) {
        if let Err(error) = self.order_category(http, category).await {
            warn!(?error, %category, "could not sort the category");
        }
    }

    async fn order_category(
        &self,
        http: &Client,
        category: Id<ChannelMarker>,
    ) -> anyhow::Result<()> {
        let channels = http.guild_channels(self.guild_id).await?.models().await?;
        let positions = changed_positions(channels, category);
        if !positions.is_empty() {
            http.update_guild_channel_positions(self.guild_id, &positions)
                .await?;
        }
        Ok(())
    }

    async fn load_channel(
        &self,
        http: &Client,
        channel_id: Id<ChannelMarker>,
    ) -> anyhow::Result<Channel> {
        let channel = http.channel(channel_id).await?.model().await?;
        if channel.guild_id != Some(self.guild_id) {
            return Err(anyhow!("channel {channel_id} belongs to another server"));
        }
        Ok(channel)
    }

    fn check_category(&self, channel: &Channel) -> Result<Id<ChannelMarker>, UserError> {
        channel
            .parent_id
            .filter(|id| [self.main, self.archive].contains(id))
            .ok_or_else(|| {
                UserError::new(format!(
                    "Diggi 🤔 der Channel ist doch gar nicht in <#{}> oder <#{}> 😑",
                    self.main, self.archive
                ))
            })
    }
}

fn channel_option(options: &[CommandDataOption]) -> anyhow::Result<Id<ChannelMarker>> {
    options
        .iter()
        .find_map(|option| match option.value {
            CommandOptionValue::Channel(id) => Some(id),
            _ => None,
        })
        .context("channel option is missing")
}

/// The channel of the command, if the user can see it. The bot can see more channels than most users.
fn visible_channel(
    data: &CommandData,
    options: &[CommandDataOption],
) -> anyhow::Result<Id<ChannelMarker>> {
    let channel_id = channel_option(options)?;
    let is_visible = data
        .resolved
        .as_ref()
        .and_then(|resolved| resolved.channels.get(&channel_id))
        .is_some_and(|channel| {
            channel
                .permissions
                .intersects(Permissions::VIEW_CHANNEL | Permissions::ADMINISTRATOR)
        });
    if !is_visible {
        return Err(
            UserError::new("Diggi 🤔 den Channel kannst du doch gar nicht sehen 😑").into(),
        );
    }
    Ok(channel_id)
}

fn description_field(value: Option<String>) -> twilight_model::channel::message::Component {
    TextField {
        id: DESCRIPTION_FIELD,
        label: "Beschreibung",
        description: None,
        placeholder: Some("Geiler Channel"),
        value,
        max_length: 1024,
        required: false,
        style: TextInputStyle::Paragraph,
    }
    .into()
}

/// The permissions of the category, but hidden for @everyone and visible for the bot and people with the role.
/// Other roles which can see the category are meant to see all of its channels.
/// Without its own permission the bot couldn't edit or archive the channel later.
fn private_permissions(
    category: &Channel,
    guild_id: Id<GuildMarker>,
    bot_id: Id<UserMarker>,
    role_id: Id<RoleMarker>,
) -> Vec<PermissionOverwrite> {
    let mut permissions = category.permission_overwrites.clone().unwrap_or_default();

    let everyone = guild_id.cast(); // the role @everyone has the id of the server
    let hidden = overwrite_of(&mut permissions, everyone, PermissionOverwriteType::Role);
    hidden.allow.remove(Permissions::VIEW_CHANNEL);
    hidden.deny.insert(Permissions::VIEW_CHANNEL);

    for (id, kind) in [
        (role_id.cast(), PermissionOverwriteType::Role),
        (bot_id.cast(), PermissionOverwriteType::Member),
    ] {
        let visible = overwrite_of(&mut permissions, id, kind);
        visible.allow.insert(Permissions::VIEW_CHANNEL);
        visible.deny.remove(Permissions::VIEW_CHANNEL);
    }
    permissions
}

/// The existing overwrite, because there can be only one for each role or member, or else a new one
fn overwrite_of(
    permissions: &mut Vec<PermissionOverwrite>,
    id: Id<GenericMarker>,
    kind: PermissionOverwriteType,
) -> &mut PermissionOverwrite {
    let index = permissions
        .iter()
        .position(|overwrite| overwrite.id == id)
        .unwrap_or_else(|| {
            permissions.push(PermissionOverwrite {
                allow: Permissions::empty(),
                deny: Permissions::empty(),
                id,
                kind,
            });
            permissions.len() - 1
        });
    &mut permissions[index]
}

/// The new positions of all channels in the category which aren't in alphabetical order
fn changed_positions(channels: Vec<Channel>, category: Id<ChannelMarker>) -> Vec<Position> {
    let mut channels: Vec<_> = channels
        .into_iter()
        .filter(|channel| channel.parent_id == Some(category))
        .collect();
    channels.sort_by(|a, b| {
        compare_names(
            a.name.as_deref().unwrap_or_default(),
            b.name.as_deref().unwrap_or_default(),
        )
    });

    (0..)
        .zip(channels)
        .filter(|(position, channel)| channel.position != Some(*position))
        .map(|(position, channel)| Position::from((channel.id, position.unsigned_abs().into())))
        .collect()
}

fn compare_names(a: &str, b: &str) -> Ordering {
    let key = |name: &str| {
        name.to_lowercase()
            .replace('ä', "a")
            .replace('ö', "o")
            .replace('ü', "u")
            .replace('ß', "ss")
    };
    key(a).cmp(&key(b)).then_with(|| a.cmp(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn umlauts_are_sorted_like_their_vowels() {
        let mut names = ["zelda", "übung", "Arma", "über", "valorant", "ark"];
        names.sort_by(|a, b| compare_names(a, b));

        assert_eq!(names, ["ark", "Arma", "über", "übung", "valorant", "zelda"]);
    }
}
