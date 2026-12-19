//! Lets members manage the offtopic channels

use std::cmp::Ordering;

use anyhow::{Context as _, anyhow};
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
        marker::{ChannelMarker, GuildMarker, RoleMarker, UserMarker},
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

#[derive(Clone)]
pub struct Offtopic {
    guild_id: Id<GuildMarker>,
    allowed_roles: Vec<Id<RoleMarker>>,
    main: Id<ChannelMarker>,
    archive: Id<ChannelMarker>,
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
    pub fn new(guild_id: Id<GuildMarker>, config: &OfftopicConfig) -> Option<Self> {
        Some(Self {
            guild_id,
            allowed_roles: config.allowed_roles.clone(),
            main: config.main_category?,
            archive: config.archive_category?,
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
                // otherwise every failed try would leave a role behind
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
        // the channel is already usable, so this is no reason to report a failure
        if let Err(error) = self.order_category(http, self.main).await {
            warn!(?error, "could not sort the new channel");
        }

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

    /// Only people with the role are ever able to see the channel
    async fn create_channel(
        &self,
        http: &Client,
        name: &str,
        description: &str,
        role_id: Id<RoleMarker>,
    ) -> anyhow::Result<Channel> {
        let category = self.load_channel(http, self.main).await?;
        let permissions = private_permissions(&category, self.guild_id, role_id);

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
        // Discord allows only two name changes in ten minutes, so this can take a while
        responder.defer(true).await?;

        let channel = self.load_channel(http, channel_id).await?;
        let category = self.check_category(&channel)?;

        http.update_channel(channel_id)
            .name(fields.text(NAME_FIELD))
            .topic(fields.text(DESCRIPTION_FIELD))
            .await?;
        self.order_category(http, category).await?;

        responder
            .edit(&format!(
                "Diggi 😎 bin fertig. <#{channel_id}> wurde nach deinen Wünschen editiert!\n\
                **Die Gruppe musst aber selber anpassen!**"
            ))
            .await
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
        self.order_category(http, to).await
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

/// The permissions of the category, but only people with the role can see the channel
fn private_permissions(
    category: &Channel,
    guild_id: Id<GuildMarker>,
    role_id: Id<RoleMarker>,
) -> Vec<PermissionOverwrite> {
    let everyone = guild_id.cast(); // the role @everyone has the id of the server
    let mut permissions: Vec<_> = category
        .permission_overwrites
        .iter()
        .flatten()
        .filter(|overwrite| overwrite.id != everyone)
        .copied()
        .collect();

    permissions.push(PermissionOverwrite {
        allow: Permissions::empty(),
        deny: Permissions::VIEW_CHANNEL,
        id: everyone,
        kind: PermissionOverwriteType::Role,
    });
    permissions.push(PermissionOverwrite {
        allow: Permissions::VIEW_CHANNEL,
        deny: Permissions::empty(),
        id: role_id.cast(),
        kind: PermissionOverwriteType::Role,
    });
    permissions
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
