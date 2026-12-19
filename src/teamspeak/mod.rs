//! Keeps a connection to the `TeamSpeak` server and reports who joins and leaves

pub mod protocol;
pub mod query;

use std::{
    collections::HashMap,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, MissedTickBehavior, interval, sleep_until},
};
use tracing::{debug, info, warn};

use self::{
    protocol::Record,
    query::{Notification, Query, QueryError},
};
use crate::config::TeamspeakConfig;

const MAX_RECONNECT_DELAY: Duration = Duration::from_secs(60);
/// Refreshing the nicknames also keeps the connection alive and notices when it's lost
const REFRESH_INTERVAL: Duration = Duration::from_secs(60);
const NEW_USER_SECONDS: u64 = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Joined { nickname: String, is_new: bool },
    Left { nickname: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct User {
    pub nickname: String,
    pub idle: Duration,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Channel {
    pub name: String,
    pub users: Vec<User>,
    pub children: Vec<Channel>,
}

#[derive(Debug, thiserror::Error)]
pub enum ChannelsError {
    #[error("not connected to TeamSpeak")]
    Disconnected,
    #[error(transparent)]
    Query(#[from] QueryError),
}

type ChannelsRequest = oneshot::Sender<Result<Vec<Channel>, ChannelsError>>;

#[derive(Clone)]
pub struct Teamspeak {
    requests: mpsc::Sender<ChannelsRequest>,
}

impl Teamspeak {
    /// Connects in the background until the returned handle is dropped
    pub fn connect(
        config: TeamspeakConfig,
        reconnect_delay: Duration,
        events: mpsc::Sender<Event>,
    ) -> Self {
        let (requests, receiver) = mpsc::channel(8);
        let connection = Connection {
            config,
            requests: receiver,
            events,
        };
        tokio::spawn(connection.run(reconnect_delay));
        Self { requests }
    }

    /// The channels on the top level with everyone in them
    pub async fn channels(&self) -> Result<Vec<Channel>, ChannelsError> {
        let (sender, receiver) = oneshot::channel();
        self.requests
            .send(sender)
            .await
            .map_err(|_| ChannelsError::Disconnected)?;
        receiver.await.map_err(|_| ChannelsError::Disconnected)?
    }
}

struct CachedUser {
    nickname: String,
    is_query: bool,
}

impl CachedUser {
    fn new(record: &Record) -> Option<Self> {
        Some(Self {
            nickname: record.text("client_nickname")?.to_owned(),
            is_query: is_query(record),
        })
    }
}

/// When someone leaves, the server only sends the id. So the nicknames have to be known before.
type UserCache = HashMap<u32, CachedUser>;

struct Connection {
    config: TeamspeakConfig,
    requests: mpsc::Receiver<ChannelsRequest>,
    events: mpsc::Sender<Event>,
}

/// The handle was dropped
struct Stopped;

impl Connection {
    async fn run(mut self, initial_delay: Duration) {
        let mut delay = initial_delay;
        loop {
            match self.open().await {
                Ok((query, users)) => {
                    info!("connected to TeamSpeak");
                    let connected_at = Instant::now();
                    match self.serve(query, users).await {
                        Ok(Stopped) => return,
                        Err(error) => warn!(%error, "lost connection to TeamSpeak"),
                    }
                    if connected_at.elapsed() >= MAX_RECONNECT_DELAY {
                        delay = initial_delay;
                    }
                }
                Err(error) => warn!(%error, "could not connect to TeamSpeak"),
            }

            info!("reconnecting to TeamSpeak in {delay:?}");
            if let Some(Stopped) = self.wait(delay).await {
                return;
            }
            delay = (delay * 2).min(MAX_RECONNECT_DELAY);
        }
    }

    async fn open(&self) -> Result<(Query, UserCache), QueryError> {
        let config = &self.config;
        let mut query = Query::connect(&config.ip, config.port).await?;
        query
            .command("use", &[("sid", &config.sid.to_string())])
            .await?;
        query
            .command(
                "login",
                &[
                    ("client_login_name", &config.username),
                    ("client_login_password", &config.password),
                ],
            )
            .await?;
        query
            .command("servernotifyregister", &[("event", "server")])
            .await?;

        let mut users = UserCache::new();
        refresh(&mut query, &mut users).await?;
        Ok((query, users))
    }

    async fn serve(
        &mut self,
        mut query: Query,
        mut users: UserCache,
    ) -> Result<Stopped, QueryError> {
        let mut refresh_interval = interval(REFRESH_INTERVAL);
        refresh_interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
        refresh_interval.reset(); // the users have just been loaded

        loop {
            tokio::select! {
                notification = query.notification() => {
                    self.handle(notification?, &mut query, &mut users).await?;
                }
                request = self.requests.recv() => {
                    let Some(request) = request else { return Ok(Stopped) };
                    match load_channels(&mut query).await {
                        Err(error) if !matches!(error, QueryError::Command { .. }) => {
                            let _ = request.send(Err(ChannelsError::Disconnected));
                            return Err(error);
                        }
                        result => {
                            let _ = request.send(result.map_err(Into::into));
                        }
                    }
                }
                _ = refresh_interval.tick() => refresh(&mut query, &mut users).await?,
            }
        }
    }

    async fn handle(
        &self,
        notification: Notification,
        query: &mut Query,
        users: &mut UserCache,
    ) -> Result<(), QueryError> {
        for record in &notification.records {
            let Some(id) = record.number::<u32>("clid") else {
                continue;
            };
            let event = match notification.name.as_str() {
                "cliententerview" => {
                    let Some(user) = CachedUser::new(record) else {
                        continue;
                    };
                    let event = if user.is_query {
                        None
                    } else {
                        Some(Event::Joined {
                            nickname: user.nickname.clone(),
                            is_new: is_new_user(query, id).await?,
                        })
                    };
                    users.insert(id, user);
                    event
                }
                "clientleftview" => {
                    users
                        .remove(&id)
                        .filter(|user| !user.is_query)
                        .map(|user| Event::Left {
                            nickname: user.nickname,
                        })
                }
                _ => None,
            };
            if let Some(event) = event {
                debug!(?event);
                let _ = self.events.send(event).await;
            }
        }
        Ok(())
    }

    /// Answers requests while there is no connection
    async fn wait(&mut self, delay: Duration) -> Option<Stopped> {
        let end = Instant::now() + delay;
        loop {
            tokio::select! {
                () = sleep_until(end) => return None,
                request = self.requests.recv() => match request {
                    Some(request) => {
                        let _ = request.send(Err(ChannelsError::Disconnected));
                    }
                    None => return Some(Stopped),
                }
            }
        }
    }
}

fn is_query(record: &Record) -> bool {
    record.text("client_type") == Some("1")
}

/// The notification doesn't contain when the user was created
async fn is_new_user(query: &mut Query, id: u32) -> Result<bool, QueryError> {
    let response = match query
        .command("clientinfo", &[("clid", &id.to_string())])
        .await
    {
        Ok(response) => response,
        // the user could already be gone
        Err(error @ QueryError::Command { .. }) => {
            warn!(%error, "could not load TeamSpeak user");
            return Ok(false);
        }
        Err(error) => return Err(error),
    };

    let created: Option<u64> = response
        .first()
        .and_then(|record| record.number("client_created"));
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    Ok(created.is_some_and(|created| now < created + NEW_USER_SECONDS))
}

async fn refresh(query: &mut Query, users: &mut UserCache) -> Result<(), QueryError> {
    for record in query.command("clientlist", &[]).await? {
        if let (Some(id), Some(user)) = (record.number("clid"), CachedUser::new(&record)) {
            users.insert(id, user);
        }
    }
    Ok(())
}

async fn load_channels(query: &mut Query) -> Result<Vec<Channel>, QueryError> {
    let channels = query.command("channellist", &[]).await?;
    let clients = query.command("clientlist -times", &[]).await?;
    Ok(build_tree(&channels, &clients))
}

fn build_tree(channels: &[Record], clients: &[Record]) -> Vec<Channel> {
    let mut users: HashMap<u64, Vec<User>> = HashMap::new();
    for client in clients.iter().filter(|client| !is_query(client)) {
        let (Some(channel_id), Some(nickname)) =
            (client.number("cid"), client.text("client_nickname"))
        else {
            continue;
        };
        users.entry(channel_id).or_default().push(User {
            nickname: nickname.to_owned(),
            idle: Duration::from_millis(client.number("client_idle_time").unwrap_or_default()),
        });
    }

    let mut by_parent: HashMap<u64, Vec<&Record>> = HashMap::new();
    for channel in channels {
        if let Some(parent_id) = channel.number("pid") {
            by_parent.entry(parent_id).or_default().push(channel);
        }
    }

    build_children(0, &mut by_parent, &mut users)
}

fn build_children(
    parent_id: u64,
    by_parent: &mut HashMap<u64, Vec<&Record>>,
    users: &mut HashMap<u64, Vec<User>>,
) -> Vec<Channel> {
    by_parent
        .remove(&parent_id)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|record| {
            let id = record.number("cid")?;
            Some(Channel {
                name: record.text("channel_name")?.to_owned(),
                users: users.remove(&id).unwrap_or_default(),
                children: build_children(id, by_parent, users),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{protocol::parse_records, *};

    #[test]
    fn builds_channel_tree() {
        let channels = parse_records(
            "cid=1 pid=0 channel_name=Lobby|cid=2 pid=1 channel_name=Einsatz|cid=3 pid=0 channel_name=AFK",
        );
        let clients = parse_records(
            "clid=1 cid=2 client_nickname=A client_type=0 client_idle_time=5000|\
             clid=2 cid=1 client_nickname=Bot client_type=1 client_idle_time=0",
        );

        let tree = build_tree(&channels, &clients);

        assert_eq!(tree.len(), 2);
        assert_eq!(tree[0].name, "Lobby");
        assert!(tree[0].users.is_empty(), "query clients are not shown");
        assert_eq!(
            tree[0].children[0].users,
            [User {
                nickname: "A".into(),
                idle: Duration::from_secs(5)
            }]
        );
        assert_eq!(tree[1].name, "AFK");
    }
}
