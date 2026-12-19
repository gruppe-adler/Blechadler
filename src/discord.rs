//! Small helpers around twilight, which are shared by all commands

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use twilight_http::{Client, client::InteractionClient};
use twilight_model::{
    application::interaction::{Interaction, modal::ModalInteractionComponent},
    channel::message::{
        AllowedMentions, Component, MessageFlags,
        component::{TextInput, TextInputStyle},
    },
    guild::PartialMember,
    http::interaction::{InteractionResponse, InteractionResponseData, InteractionResponseType},
    id::{
        Id,
        marker::{ApplicationMarker, InteractionMarker, RoleMarker},
    },
};
use twilight_util::builder::message::LabelBuilder;

pub const MAX_MESSAGE_LENGTH: usize = 2000;

pub const OOPS: &str = "Da is irgendetwas schief gelaufen 😰. Bitte hau mich nicht 🥺";

/// An error whose message is meant for the user. Everything else is only logged.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct UserError(pub String);

impl UserError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// Answers a single interaction and keeps track of whether it already was answered
pub struct Responder {
    http: Arc<Client>,
    application_id: Id<ApplicationMarker>,
    interaction_id: Id<InteractionMarker>,
    token: String,
    responded: AtomicBool,
}

impl Responder {
    pub fn new(http: Arc<Client>, interaction: &Interaction) -> Self {
        Self {
            http,
            application_id: interaction.application_id,
            interaction_id: interaction.id,
            token: interaction.token.clone(),
            responded: AtomicBool::new(false),
        }
    }

    fn client(&self) -> InteractionClient<'_> {
        self.http.interaction(self.application_id)
    }

    async fn respond(
        &self,
        kind: InteractionResponseType,
        data: InteractionResponseData,
    ) -> anyhow::Result<()> {
        let response = InteractionResponse {
            kind,
            data: Some(data),
        };
        self.client()
            .create_response(self.interaction_id, &self.token, &response)
            .await?;
        self.responded.store(true, Ordering::Relaxed);
        Ok(())
    }

    async fn respond_with_message(&self, content: &str, ephemeral: bool) -> anyhow::Result<()> {
        let data = InteractionResponseData {
            allowed_mentions: Some(AllowedMentions::default()), // nobody
            content: Some(content.to_owned()),
            flags: ephemeral.then_some(MessageFlags::EPHEMERAL),
            ..Default::default()
        };
        self.respond(InteractionResponseType::ChannelMessageWithSource, data)
            .await
    }

    /// Answers with a message everybody can see
    pub async fn reply(&self, content: &str) -> anyhow::Result<()> {
        self.respond_with_message(content, false).await
    }

    /// Answers with a message only the user can see
    pub async fn reply_ephemeral(&self, content: &str) -> anyhow::Result<()> {
        self.respond_with_message(content, true).await
    }

    /// Has to be called within three seconds, if the answer could take longer
    pub async fn defer(&self, ephemeral: bool) -> anyhow::Result<()> {
        let data = InteractionResponseData {
            flags: ephemeral.then_some(MessageFlags::EPHEMERAL),
            ..Default::default()
        };
        self.respond(
            InteractionResponseType::DeferredChannelMessageWithSource,
            data,
        )
        .await
    }

    pub async fn modal(
        &self,
        custom_id: String,
        title: &str,
        components: Vec<Component>,
    ) -> anyhow::Result<()> {
        let data = InteractionResponseData {
            custom_id: Some(custom_id),
            title: Some(title.to_owned()),
            components: Some(components),
            ..Default::default()
        };
        self.respond(InteractionResponseType::Modal, data).await
    }

    /// Replaces the message of an earlier answer
    pub async fn edit(&self, content: &str) -> anyhow::Result<()> {
        self.client()
            .update_response(&self.token)
            .content(Some(content))
            .await?;
        Ok(())
    }

    /// Sends another message after the first answer, visible for everybody
    pub async fn followup(&self, content: &str) -> anyhow::Result<()> {
        self.client()
            .create_followup(&self.token)
            .content(content)
            .await?;
        Ok(())
    }

    pub async fn error(&self, content: &str) -> anyhow::Result<()> {
        if self.responded.load(Ordering::Relaxed) {
            self.edit(content).await
        } else {
            self.reply_ephemeral(content).await
        }
    }
}

pub fn has_any_role(member: &PartialMember, allowed: &[Id<RoleMarker>]) -> bool {
    member.roles.iter().any(|role| allowed.contains(role))
}

pub struct TextField<'a> {
    pub id: &'a str,
    pub label: &'a str,
    pub description: Option<&'a str>,
    pub placeholder: Option<&'a str>,
    pub value: Option<String>,
    pub max_length: u16,
    pub required: bool,
    pub style: TextInputStyle,
}

impl From<TextField<'_>> for Component {
    fn from(field: TextField<'_>) -> Self {
        #[allow(deprecated)] // the label of the input itself has to be set to None
        let input = TextInput {
            custom_id: field.id.to_owned(),
            id: None,
            label: None,
            max_length: Some(field.max_length),
            min_length: None,
            placeholder: field.placeholder.map(ToOwned::to_owned),
            required: Some(field.required),
            style: field.style,
            value: field.value.filter(|value| !value.is_empty()),
        };

        let mut label = LabelBuilder::new(field.label, Component::TextInput(input));
        if let Some(description) = field.description {
            label = label.description(description);
        }
        Component::Label(label.build())
    }
}

/// The submitted values of a modal by the id of their input
pub struct ModalFields(HashMap<String, Vec<String>>);

impl ModalFields {
    pub fn new(components: Vec<ModalInteractionComponent>) -> Self {
        let mut fields = HashMap::new();
        for component in components {
            Self::collect(component, &mut fields);
        }
        Self(fields)
    }

    fn collect(component: ModalInteractionComponent, fields: &mut HashMap<String, Vec<String>>) {
        match component {
            ModalInteractionComponent::Label(label) => Self::collect(*label.component, fields),
            ModalInteractionComponent::TextInput(input) => {
                fields.insert(input.custom_id, vec![input.value]);
            }
            ModalInteractionComponent::StringSelect(select) => {
                fields.insert(select.custom_id, select.values);
            }
            _ => {}
        }
    }

    pub fn values(&self, id: &str) -> &[String] {
        self.0.get(id).map_or(&[], Vec::as_slice)
    }

    /// The trimmed text of an input, empty if there is none
    pub fn text(&self, id: &str) -> &str {
        self.values(id).first().map_or("", |value| value.trim())
    }
}

/// Prevents names from being formatted as markdown
pub fn escape_markdown(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(
            c,
            '\\' | '*' | '_' | '~' | '`' | '|' | '>' | '<' | '#' | '[' | ']' | '(' | ')'
        ) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// For names chosen by strangers: neither formatted as markdown, nor turned into links or invites
pub fn escape_name(name: &str) -> String {
    escape_markdown(&break_links(name))
}

/// Adds invisible spaces, so that Discord doesn't recognize links like `https://…` and `discord.gg/…`
pub fn break_links(text: &str) -> String {
    let mut broken = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        broken.push(c);
        if matches!(c, '.' | ':') && chars.peek().is_some_and(|next| !next.is_whitespace()) {
            broken.push('\u{200b}');
        }
    }
    broken
}

pub fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut truncated: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    truncated.push('…');
    truncated
}

/// Splits a text at line breaks into parts which are short enough for a message
pub fn split_message(text: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut part = String::new();
    let mut length = 0;

    for line in text.split_inclusive('\n') {
        let line = truncate(line, MAX_MESSAGE_LENGTH);
        let line_length = line.chars().count();
        if length + line_length > MAX_MESSAGE_LENGTH {
            parts.push(std::mem::take(&mut part));
            length = 0;
        }
        part.push_str(&line);
        length += line_length;
    }
    if !part.trim().is_empty() {
        parts.push(part);
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_markdown() {
        assert_eq!(escape_markdown("[GA] Foo_Bar*"), r"\[GA\] Foo\_Bar\*");
        assert_eq!(escape_markdown("Jörg 😎"), "Jörg 😎");
    }

    #[test]
    fn names_are_not_links() {
        assert_eq!(
            escape_name("https://example.org"),
            "https:\u{200b}//example.\u{200b}org"
        );
        assert_eq!(escape_name("discord.gg/a_b"), "discord.\u{200b}gg/a\\_b");
        assert_eq!(escape_name("Dr. Foo :"), "Dr. Foo :");
    }

    #[test]
    fn truncates_by_characters() {
        assert_eq!(truncate("äöü", 3), "äöü");
        assert_eq!(truncate("äöüß", 3), "äö…");
    }

    #[test]
    fn splits_long_messages_at_line_breaks() {
        let line = format!("{}\n", "ä".repeat(999));
        let parts = split_message(&line.repeat(5));

        assert_eq!(parts.len(), 3);
        assert!(
            parts
                .iter()
                .all(|part| part.chars().count() <= MAX_MESSAGE_LENGTH)
        );
        assert_eq!(parts.concat(), line.repeat(5));
    }

    #[test]
    fn short_messages_are_not_split() {
        assert_eq!(split_message("a\nb"), ["a\nb"]);
    }
}
