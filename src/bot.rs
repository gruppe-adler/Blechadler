//! Passes interactions to the commands and messages to the embed fixer

use std::sync::Arc;

use anyhow::{Context as _, anyhow};
use tracing::{error, info};
use twilight_http::Client;
use twilight_model::{
    application::{
        command::Command,
        interaction::{
            Interaction, InteractionData, application_command::CommandData,
            modal::ModalInteractionData,
        },
    },
    channel::Message,
    id::{
        Id,
        marker::{ChannelMarker, MessageMarker},
    },
};

use crate::{
    commands::{
        gallery::{self, Gallery},
        leet,
        offtopic::{self, Offtopic},
        teamspeak,
    },
    config::Config,
    discord::{ModalFields, OOPS, Responder, UserError},
    embeds::EmbedFixer,
    teamspeak::Teamspeak,
};

pub struct Bot {
    pub http: Arc<Client>,
    pub config: Config,
    pub teamspeak: Teamspeak,
    pub offtopic: Option<Offtopic>,
    pub gallery: Option<Gallery>,
    pub embeds: Option<EmbedFixer>,
}

impl Bot {
    pub fn commands(&self) -> Vec<Command> {
        let mut commands = vec![
            leet::command(),
            leet::message_command(),
            teamspeak::command(),
        ];
        if self.offtopic.is_some() {
            commands.push(offtopic::command());
        }
        if self.gallery.is_some() {
            commands.push(gallery::command());
        }
        commands
    }

    pub async fn register_commands(&self) -> anyhow::Result<()> {
        self.http
            .interaction(self.config.client_id)
            .set_guild_commands(self.config.guild_id, &self.commands())
            .await
            .context("could not register commands")?;
        info!("registered commands");
        Ok(())
    }

    pub async fn handle(&self, mut interaction: Interaction) {
        let responder = Responder::new(Arc::clone(&self.http), &interaction);

        let result = match interaction.data.take() {
            Some(InteractionData::ApplicationCommand(data)) => {
                self.run_command(&interaction, &data, &responder).await
            }
            Some(InteractionData::ModalSubmit(data)) => {
                self.submit_modal(&interaction, *data, &responder).await
            }
            _ => return,
        };

        let Err(error) = result else { return };
        let message = if let Some(UserError(message)) = error.downcast_ref() {
            message
        } else {
            error!(?error, "interaction failed");
            OOPS
        };
        if let Err(error) = responder.error(message).await {
            error!(?error, "could not tell the user about an error");
        }
    }

    pub async fn handle_message(&self, message: Message) {
        if let Some(embeds) = &self.embeds
            && message.guild_id == Some(self.config.guild_id)
        {
            embeds.handle_message(&self.http, message).await;
        }
    }

    pub async fn handle_edited_message(&self, message: Message) {
        if let Some(embeds) = &self.embeds {
            embeds.handle_edit(&self.http, message).await;
        }
    }

    pub async fn handle_deleted_messages(
        &self,
        channel_id: Id<ChannelMarker>,
        message_ids: &[Id<MessageMarker>],
    ) {
        let Some(embeds) = &self.embeds else { return };
        for &message_id in message_ids {
            embeds
                .handle_deletion(&self.http, channel_id, message_id)
                .await;
        }
    }

    /// Running commands still have to be finished after that
    pub fn stop(&self) {
        if let Some(embeds) = &self.embeds {
            embeds.stop();
        }
    }

    async fn run_command(
        &self,
        interaction: &Interaction,
        data: &CommandData,
        responder: &Responder,
    ) -> anyhow::Result<()> {
        let member = interaction.member.as_ref().context("member is missing")?;
        let channel_id = channel_id(interaction);

        match (data.name.as_str(), &self.offtopic, &self.gallery) {
            (leet::NAME, ..) => leet::run(data, self.config.leet.time, responder).await,
            (leet::MESSAGE_NAME, ..) => {
                leet::run_for_message(data, self.config.leet.time, responder).await
            }
            (teamspeak::NAME, ..) => {
                teamspeak::run(
                    &self.config.teamspeak,
                    &self.teamspeak,
                    channel_id,
                    responder,
                )
                .await
            }
            (offtopic::NAME, Some(offtopic), _) => {
                offtopic.run(&self.http, data, member, responder).await
            }
            (gallery::NAME, _, Some(gallery)) => {
                gallery
                    .run(
                        &self.http,
                        interaction.id,
                        channel_id,
                        data,
                        member,
                        responder,
                    )
                    .await
            }
            _ => Err(
                UserError::new("Diesen Befehl kenne ich nicht 😰. Bitte hau mich nicht 🥺").into(),
            ),
        }
    }

    async fn submit_modal(
        &self,
        interaction: &Interaction,
        data: ModalInteractionData,
        responder: &Responder,
    ) -> anyhow::Result<()> {
        let member = interaction.member.as_ref().context("member is missing")?;
        let user_id = interaction.author_id().context("user is missing")?;
        let fields = ModalFields::new(data.components);

        if let (Some(key), Some(gallery)) =
            (data.custom_id.strip_prefix(gallery::MODAL), &self.gallery)
        {
            return gallery.submit(key, &fields, member, responder).await;
        }
        if let Some(offtopic) = &self.offtopic {
            if data.custom_id == offtopic::CREATE_MODAL {
                return offtopic
                    .submit_create(&self.http, &fields, member, user_id, responder)
                    .await;
            }
            if let Some(channel_id) = data.custom_id.strip_prefix(offtopic::EDIT_MODAL) {
                return offtopic
                    .submit_edit(&self.http, channel_id.parse()?, &fields, member, responder)
                    .await;
            }
        }
        Err(anyhow!("unknown modal {}", data.custom_id))
    }
}

fn channel_id(interaction: &Interaction) -> Option<Id<ChannelMarker>> {
    interaction.channel.as_ref().map(|channel| channel.id)
}
