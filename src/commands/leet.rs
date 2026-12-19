//! Shows when a message was sent, down to the millisecond

use twilight_model::application::{
    command::{Command, CommandType},
    interaction::application_command::{CommandData, CommandOptionValue},
};
use twilight_util::builder::command::{CommandBuilder, StringBuilder};

use crate::discord::{Responder, UserError};

pub const NAME: &str = "leet";
const OPTION: &str = "snowflake";
/// Discord counts the milliseconds since 2015
const DISCORD_EPOCH: u64 = 1_420_070_400_000;

pub fn command() -> Command {
    CommandBuilder::new(
        NAME,
        "Gibt einen timestamp für eine Nachricht zurück",
        CommandType::ChatInput,
    )
    .option(StringBuilder::new(OPTION, "ID der Nachricht").required(true))
    .build()
}

pub async fn run(data: &CommandData, responder: &Responder) -> anyhow::Result<()> {
    let snowflake = data
        .options
        .iter()
        .find_map(|option| match &option.value {
            CommandOptionValue::String(value) if option.name == OPTION => Some(value.trim()),
            _ => None,
        })
        .unwrap_or_default();

    responder.reply(&describe(snowflake)?).await
}

fn describe(snowflake: &str) -> Result<String, UserError> {
    if snowflake.is_empty() || !snowflake.bytes().all(|b| b.is_ascii_digit()) {
        return Err(UserError::new(
            "That doesn't look like a snowflake. Snowflakes contain only numbers.",
        ));
    }
    let snowflake: u64 = snowflake.parse().map_err(|_| {
        UserError::new("That doesn't look like a snowflake. Snowflakes have fewer digits.")
    })?;
    let since_epoch = snowflake >> 22;
    if since_epoch == 0 {
        return Err(UserError::new(
            "That doesn't look like a snowflake. Snowflakes are much larger numbers.",
        ));
    }

    let timestamp = since_epoch + DISCORD_EPOCH;
    let (seconds, milliseconds) = (timestamp / 1000, timestamp % 1000);
    Ok(format!(
        "<t:{seconds}:D> <t:{seconds}:T> + {milliseconds} ms"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_time_of_snowflake() {
        // example from the Discord docs: 2016-04-30 11:18:25.796 UTC
        assert_eq!(
            describe("175928847299117063").unwrap(),
            "<t:1462015105:D> <t:1462015105:T> + 796 ms"
        );
    }

    #[test]
    fn explains_what_is_wrong() {
        let error = |snowflake| describe(snowflake).unwrap_err().to_string();

        assert!(error("abc").ends_with("only numbers."));
        assert!(error("-5").ends_with("only numbers."));
        assert!(error("").ends_with("only numbers."));
        assert!(error("1337").ends_with("larger numbers."));
        assert!(error("99999999999999999999999").ends_with("fewer digits."));
    }
}
