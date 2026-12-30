use std::path::Path;

use anyhow::Context as _;
use jiff::civil::Time;
use serde::{Deserialize, Deserializer, de::Error as _};
use twilight_model::id::{
    Id,
    marker::{ApplicationMarker, ChannelMarker, GuildMarker, RoleMarker},
};

/// The config file. Deliberately without `Debug`, because it contains secrets.
/// Unknown entries (e.g. `birthdays` of older versions) are ignored.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    pub token: String,
    pub client_id: Id<ApplicationMarker>,
    pub guild_id: Id<GuildMarker>,
    pub teamspeak: TeamspeakConfig,
    #[serde(default)]
    pub leet: LeetConfig,
    #[serde(default)]
    pub offtopic: OfftopicConfig,
    #[serde(default)]
    pub gallery: GalleryConfig,
    #[serde(default)]
    pub reddit: EmbedConfig,
    #[serde(default)]
    pub instagram: EmbedConfig,
    #[serde(default)]
    pub x: EmbedConfig,
    #[serde(default)]
    pub steam: EmbedConfig,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamspeakConfig {
    pub ip: String,
    pub port: u16,
    pub sid: u32,
    pub username: String,
    pub password: String,
    #[serde(rename = "discordChannelIDs")]
    pub discord_channel_ids: Vec<Id<ChannelMarker>>,
    pub join_emoji: String,
    pub leave_emoji: String,
}

#[derive(Deserialize)]
#[serde(default)]
pub struct LeetConfig {
    /// German time, can be changed for testing
    #[serde(deserialize_with = "time")]
    pub time: Time,
}

impl Default for LeetConfig {
    fn default() -> Self {
        Self {
            time: Time::constant(13, 37, 0, 0),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OfftopicConfig {
    pub allowed_roles: Vec<Id<RoleMarker>>,
    #[serde(deserialize_with = "id_or_empty")]
    pub main_category: Option<Id<ChannelMarker>>,
    #[serde(deserialize_with = "id_or_empty")]
    pub archive_category: Option<Id<ChannelMarker>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GalleryConfig {
    /// Base URL of the gallery API
    pub url: String,
    /// Can also be set with the environment variable `GALLERY_TOKEN`
    pub token: String,
    #[serde(rename = "discordChannelIDs")]
    pub discord_channel_ids: Vec<Id<ChannelMarker>>,
    pub allowed_roles: Vec<Id<RoleMarker>>,
}

impl Default for GalleryConfig {
    fn default() -> Self {
        Self {
            url: "https://gruppe-adler.de/api/v1/gallery".to_owned(),
            token: String::new(),
            discord_channel_ids: Vec::new(),
            allowed_roles: Vec::new(),
        }
    }
}

/// The answers to links of a site whose own embeds don't work
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EmbedConfig {
    /// Needs the Message Content Intent, without it Discord closes the connection
    pub enabled: bool,
    /// Has to understand the same paths as the original site, for Steam `/post/<id>`. There is a
    /// default if it's empty.
    pub embed_host: String,
}

impl GalleryConfig {
    /// Without a channel or a role nobody could use the gallery
    pub fn is_configured(&self) -> bool {
        !self.discord_channel_ids.is_empty() && !self.allowed_roles.is_empty()
    }

    /// The token from the environment takes precedence over the one from the config file
    pub fn token(&self, from_env: Option<&str>) -> Option<String> {
        [from_env, Some(&self.token)]
            .into_iter()
            .flatten()
            .map(str::trim)
            .find(|token| !token.is_empty())
            .map(ToOwned::to_owned)
    }
}

impl Config {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let json = std::fs::read_to_string(path)
            .with_context(|| format!("could not read config file {}", path.display()))?;

        serde_json::from_str(&json)
            .with_context(|| format!("config file {} is invalid", path.display()))
    }
}

fn time<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Time, D::Error> {
    String::deserialize(deserializer)?
        .parse()
        .map_err(D::Error::custom)
}

/// The sample config contains empty strings for ids which aren't set
fn id_or_empty<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Id<ChannelMarker>>, D::Error> {
    let id = String::deserialize(deserializer)?;
    if id.is_empty() {
        return Ok(None);
    }
    id.parse().map(Some).map_err(D::Error::custom)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_config_is_valid() {
        let config: Config =
            serde_json::from_str(include_str!("../config/config_sample.json")).unwrap();

        assert_eq!(config.guild_id.get(), 106_824_005_322_838_016);
        assert_eq!(config.offtopic.main_category, None);
        assert!(!config.gallery.is_configured());
    }

    #[test]
    fn leet_time_can_be_changed() {
        let parse = |json| serde_json::from_str::<LeetConfig>(json).map(|config| config.time);

        assert_eq!(parse("{}").unwrap(), Time::constant(13, 37, 0, 0));
        assert_eq!(
            parse(r#"{ "time": "20:05" }"#).unwrap(),
            Time::constant(20, 5, 0, 0)
        );
        assert!(parse(r#"{ "time": "25:00" }"#).is_err());
    }

    #[test]
    fn gallery_token_from_the_environment_takes_precedence() {
        let config: GalleryConfig = serde_json::from_str(r#"{ "token": " file " }"#).unwrap();

        assert_eq!(config.token(Some("env")).as_deref(), Some("env"));
        assert_eq!(config.token(Some("")).as_deref(), Some("file"));
        assert_eq!(config.token(None).as_deref(), Some("file"));
        assert_eq!(GalleryConfig::default().token(None), None);
    }

    #[test]
    fn config_of_the_node_version_still_works() {
        let config: Config = serde_json::from_str(
            r#"{
                "token": "t", "clientId": "1", "guildId": "2", "botChannel": "3",
                "teamspeak": {
                    "ip": "ts", "port": 10011, "sid": 2, "username": "u", "password": "p",
                    "joinEmoji": "j", "leaveEmoji": "l", "discordChannelIDs": ["4"]
                },
                "birthdays": { "discordChannelIDs": [] },
                "leet": { "discordChannelIDs": [] },
                "offtopic": { "allowedRoles": ["5"], "mainCategory": "6", "archiveCategory": "7" }
            }"#,
        )
        .unwrap();

        assert_eq!(config.teamspeak.discord_channel_ids, [Id::new(4)]);
        assert_eq!(config.offtopic.main_category, Some(Id::new(6)));
        assert!(!config.gallery.is_configured());
        assert!(!config.reddit.enabled);
        assert!(!config.instagram.enabled);
        assert!(!config.x.enabled);
        assert!(!config.steam.enabled);
    }
}
