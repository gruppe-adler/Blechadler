//! Shows when a message was sent, down to the millisecond.
//! Used to find out who was the first to post at 13:37.

use anyhow::Context as _;
use jiff::{Timestamp, civil::Time, tz::TimeZoneDatabase};
use twilight_model::application::{
    command::{Command, CommandType},
    interaction::application_command::{CommandData, CommandOptionValue},
};
use twilight_util::builder::command::{CommandBuilder, StringBuilder};

use crate::discord::{Responder, UserError};

pub const NAME: &str = "leet";
/// The same for a message which was right-clicked
pub const MESSAGE_NAME: &str = "Leet-Zeit anzeigen";

const OPTION: &str = "snowflake";
/// Discord counts the milliseconds since 2015
const DISCORD_EPOCH: u64 = 1_420_070_400_000;
const TIME_ZONE: &str = "Europe/Berlin";

pub fn command() -> Command {
    CommandBuilder::new(
        NAME,
        "Gibt einen timestamp für eine Nachricht zurück",
        CommandType::ChatInput,
    )
    .option(StringBuilder::new(OPTION, "ID der Nachricht").required(true))
    .build()
}

pub fn message_command() -> Command {
    // message commands can't have a description
    CommandBuilder::new(MESSAGE_NAME, "", CommandType::Message).build()
}

pub async fn run(data: &CommandData, leet: Time, responder: &Responder) -> anyhow::Result<()> {
    let snowflake = data
        .options
        .iter()
        .find_map(|option| match &option.value {
            CommandOptionValue::String(value) if option.name == OPTION => Some(value.trim()),
            _ => None,
        })
        .unwrap_or_default();

    let time = describe(parse_snowflake(snowflake)?, leet)?;
    responder.reply(&time).await
}

pub async fn run_for_message(
    data: &CommandData,
    leet: Time,
    responder: &Responder,
) -> anyhow::Result<()> {
    let message = data
        .target_id
        .zip(data.resolved.as_ref())
        .and_then(|(id, resolved)| resolved.messages.get(&id.cast()))
        .context("message is missing")?;

    let time = describe(message.id.get(), leet)?;
    responder
        .reply(&format!("{time} · <@{}>", message.author.id))
        .await
}

fn parse_snowflake(text: &str) -> Result<u64, UserError> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(UserError::new(
            "That doesn't look like a snowflake. Snowflakes contain only numbers.",
        ));
    }
    let snowflake: u64 = text.parse().map_err(|_| {
        UserError::new("That doesn't look like a snowflake. Snowflakes have fewer digits.")
    })?;
    if snowflake >> 22 == 0 {
        return Err(UserError::new(
            "That doesn't look like a snowflake. Snowflakes are much larger numbers.",
        ));
    }
    Ok(snowflake)
}

/// Always has the same width around 13:37, so that several answers can be compared at a glance
fn describe(snowflake: u64, leet: Time) -> anyhow::Result<String> {
    let milliseconds = (snowflake >> 22) + DISCORD_EPOCH;
    let time = Timestamp::from_millisecond(milliseconds.try_into()?)?
        .to_zoned_datetime(TimeZoneDatabase::bundled().get(TIME_ZONE)?);
    let leet = time
        .date()
        .to_datetime(leet)
        .to_zoned_datetime(time.time_zone().clone())?;
    let distance = time.timestamp().as_millisecond() - leet.timestamp().as_millisecond();

    let clock = time.strftime("%H:%M:%S%.3f");
    let date = time.strftime("%d.%m.%Y");
    // only the minute itself counts, but also show who was up to a minute too early or too late
    if !(-60_000..120_000).contains(&distance) {
        return Ok(format!("`{clock}` · {date}"));
    }

    let emoji = if (0..60_000).contains(&distance) {
        "✅"
    } else {
        "❌"
    };
    let sign = if distance < 0 { '-' } else { '+' };
    let distance = distance.unsigned_abs();
    Ok(format!(
        "{emoji} `{clock}` `{sign}{:02}.{:03} s` · {date}",
        distance / 1000,
        distance % 1000
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEET: Time = Time::constant(13, 37, 0, 0);

    fn describe_time(time: &str) -> String {
        let milliseconds: Timestamp = time.parse().unwrap();
        let milliseconds = u64::try_from(milliseconds.as_millisecond()).unwrap();
        describe((milliseconds - DISCORD_EPOCH) << 22, LEET).unwrap()
    }

    #[test]
    fn shows_time_of_snowflake() {
        // example from the Discord docs: 2016-04-30 11:18:25.796 UTC
        assert_eq!(
            describe(175_928_847_299_117_063, LEET).unwrap(),
            "`13:18:25.796` · 30.04.2016"
        );
    }

    #[test]
    fn shows_distance_to_leet() {
        // in winter
        assert_eq!(
            describe_time("2026-12-19T12:37:00.042Z"),
            "✅ `13:37:00.042` `+00.042 s` · 19.12.2026"
        );
        assert_eq!(
            describe_time("2026-12-19T12:36:59.999Z"),
            "❌ `13:36:59.999` `-00.001 s` · 19.12.2026"
        );
        // in summer
        assert_eq!(
            describe_time("2026-07-01T11:37:59.999Z"),
            "✅ `13:37:59.999` `+59.999 s` · 01.07.2026"
        );
        assert_eq!(
            describe_time("2026-07-01T11:38:00Z"),
            "❌ `13:38:00.000` `+60.000 s` · 01.07.2026"
        );
        assert_eq!(
            describe_time("2026-07-01T11:39:00Z"),
            "`13:39:00.000` · 01.07.2026"
        );
        assert_eq!(
            describe_time("2026-07-01T11:35:59.999Z"),
            "`13:35:59.999` · 01.07.2026"
        );
    }

    #[test]
    fn other_time_for_testing() {
        assert_eq!(
            describe(175_928_847_299_117_063, Time::constant(13, 18, 0, 0)).unwrap(),
            "✅ `13:18:25.796` `+25.796 s` · 30.04.2016"
        );
    }

    #[test]
    fn explains_what_is_wrong() {
        let error = |snowflake| parse_snowflake(snowflake).unwrap_err().to_string();

        assert!(error("abc").ends_with("only numbers."));
        assert!(error("-5").ends_with("only numbers."));
        assert!(error("").ends_with("only numbers."));
        assert!(error("1337").ends_with("larger numbers."));
        assert!(error("99999999999999999999999").ends_with("fewer digits."));
    }
}
