//! Connection to the `TeamSpeak` server query

use std::{collections::VecDeque, io, time::Duration};

use tokio::{
    io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader},
    net::TcpStream,
    time::timeout,
};

use super::protocol::{Record, escape, parse_records};

const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, thiserror::Error)]
pub enum QueryError {
    #[error("connection failed: {0}")]
    Io(#[from] io::Error),
    #[error("connection was closed")]
    Closed,
    #[error("server did not answer in time")]
    Timeout,
    #[error("not a TeamSpeak server query")]
    NotTeamspeak,
    #[error("command '{command}' failed: {message} (id {id})")]
    Command {
        command: String,
        id: u32,
        message: String,
    },
}

#[derive(Debug)]
pub struct Notification {
    pub name: String,
    pub records: Vec<Record>,
}

pub struct Query {
    stream: BufReader<TcpStream>,
    /// Bytes of an incomplete line, kept here so that reading can be cancelled
    line: Vec<u8>,
    /// Notifications received while waiting for the response of a command
    notifications: VecDeque<Notification>,
}

impl Query {
    pub async fn connect(host: &str, port: u16) -> Result<Self, QueryError> {
        timeout(TIMEOUT, async {
            let mut query = Self {
                stream: BufReader::new(TcpStream::connect((host, port)).await?),
                line: Vec::new(),
                notifications: VecDeque::new(),
            };
            if query.read_line().await? != "TS3" {
                return Err(QueryError::NotTeamspeak);
            }
            query.read_line().await?; // welcome message
            Ok(query)
        })
        .await
        .map_err(|_| QueryError::Timeout)?
    }

    /// Cancel safe
    async fn read_line(&mut self) -> Result<String, QueryError> {
        loop {
            // lines end with \n\r, so every line but the first one starts with \r
            if self.stream.read_until(b'\n', &mut self.line).await? == 0 {
                return Err(QueryError::Closed);
            }
            let bytes = std::mem::take(&mut self.line);
            let line = String::from_utf8_lossy(&bytes);
            let line = line.trim_matches(['\r', '\n']);
            if !line.is_empty() {
                return Ok(line.to_owned());
            }
        }
    }

    fn parse_notification(line: &str) -> Option<Notification> {
        let (name, data) = line.split_once(' ').unwrap_or((line, ""));
        Some(Notification {
            name: name.strip_prefix("notify")?.to_owned(),
            records: parse_records(data),
        })
    }

    /// Sends a command and waits for its response
    pub async fn command(
        &mut self,
        command: &str,
        args: &[(&str, &str)],
    ) -> Result<Vec<Record>, QueryError> {
        timeout(TIMEOUT, async {
            let mut line = command.to_owned();
            for (key, value) in args {
                line.push(' ');
                line.push_str(key);
                line.push('=');
                line.push_str(&escape(value));
            }
            line.push('\n');
            self.stream.get_mut().write_all(line.as_bytes()).await?;

            let mut response = Vec::new();
            loop {
                let line = self.read_line().await?;
                if let Some(notification) = Self::parse_notification(&line) {
                    self.notifications.push_back(notification);
                } else if let Some(status) = line.strip_prefix("error ") {
                    let status = parse_records(status).swap_remove(0);
                    return match status.number("id") {
                        Some(0) => Ok(response),
                        id => Err(QueryError::Command {
                            command: command.to_owned(),
                            id: id.unwrap_or_default(),
                            message: status.text("msg").unwrap_or_default().to_owned(),
                        }),
                    };
                } else {
                    response = parse_records(&line);
                }
            }
        })
        .await
        .map_err(|_| QueryError::Timeout)?
    }

    /// Waits for the next notification. Cancel safe.
    pub async fn notification(&mut self) -> Result<Notification, QueryError> {
        if let Some(notification) = self.notifications.pop_front() {
            return Ok(notification);
        }
        loop {
            let line = self.read_line().await?;
            if let Some(notification) = Self::parse_notification(&line) {
                return Ok(notification);
            }
        }
    }
}
