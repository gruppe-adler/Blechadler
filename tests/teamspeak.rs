//! Tests the connection to `TeamSpeak` against a fake server

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use blechadler::{
    config::TeamspeakConfig,
    teamspeak::{ChannelsError, Event, Teamspeak},
};
use tokio::{
    io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    time::timeout,
};

const OK: &str = "error id=0 msg=ok\n\r";

struct Server {
    listener: TcpListener,
}

struct Session {
    stream: BufReader<TcpStream>,
}

impl Server {
    async fn start() -> (Self, TeamspeakConfig) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = TeamspeakConfig {
            ip: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            sid: 2,
            username: "Blechadler".into(),
            password: "a b/c".into(),
            discord_channel_ids: vec![],
            join_emoji: String::new(),
            leave_emoji: String::new(),
        };
        (Self { listener }, config)
    }

    /// Accepts a connection and answers everything up to the first list of clients
    async fn accept(&self, clients: &str) -> Session {
        let (stream, _) = self.listener.accept().await.unwrap();
        let mut session = Session {
            stream: BufReader::new(stream),
        };
        session
            .send("TS3\n\rWelcome to the TeamSpeak 3 ServerQuery interface.\n\r")
            .await;
        session.expect("use sid=2", "").await;
        session
            .expect(
                r"login client_login_name=Blechadler client_login_password=a\sb\/c",
                "",
            )
            .await;
        session
            .expect("servernotifyregister event=server", "")
            .await;
        session.expect("clientlist", clients).await;
        session
    }
}

impl Session {
    async fn send(&mut self, text: &str) {
        self.stream
            .get_mut()
            .write_all(text.as_bytes())
            .await
            .unwrap();
    }

    async fn expect(&mut self, command: &str, response: &str) {
        let mut line = String::new();
        self.stream.read_line(&mut line).await.unwrap();
        assert_eq!(line.trim_end(), command);
        if !response.is_empty() {
            self.send(&format!("{response}\n\r")).await;
        }
        self.send(OK).await;
    }
}

fn connect(config: TeamspeakConfig) -> (Teamspeak, mpsc::Receiver<Event>) {
    let (sender, events) = mpsc::channel(16);
    let teamspeak = Teamspeak::connect(config, Duration::from_millis(5), sender);
    (teamspeak, events)
}

async fn next(events: &mut mpsc::Receiver<Event>) -> Event {
    timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("no event")
        .unwrap()
}

#[tokio::test]
async fn reports_who_joins_and_leaves() {
    let (server, config) = Server::start().await;
    let (_teamspeak, mut events) = connect(config);
    let mut session = server
        .accept(r"clid=1 client_nickname=Alter\sHase client_type=0|clid=2 client_nickname=Bot client_type=1")
        .await;

    session
        .send("notifycliententerview ctid=1 clid=3 client_nickname=Neu\\p1 client_type=0\n\r")
        .await;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    session
        .expect("clientinfo clid=3", &format!("cid=1 client_created={now}"))
        .await;
    // query clients are ignored
    session
        .send(
            "notifycliententerview ctid=1 clid=4 client_nickname=Bot2 client_type=1\n\r\
            notifyclientleftview cfid=1 clid=4\n\r\
            notifyclientleftview cfid=1 clid=2\n\r\
            notifyclientleftview cfid=1 clid=1\n\r\
            notifyclientleftview cfid=1 clid=3\n\r",
        )
        .await;

    assert_eq!(
        next(&mut events).await,
        Event::Joined {
            nickname: "Neu|1".into(),
            is_new: true
        }
    );
    for nickname in ["Alter Hase", "Neu|1"] {
        assert_eq!(
            next(&mut events).await,
            Event::Left {
                nickname: nickname.into()
            }
        );
    }
}

#[tokio::test]
async fn join_is_reported_even_if_user_is_already_gone() {
    let (server, config) = Server::start().await;
    let (_teamspeak, mut events) = connect(config);
    let mut session = server.accept("").await;

    session
        .send("notifycliententerview clid=3 client_nickname=Kurz client_type=0\n\r")
        .await;
    let mut line = String::new();
    session.stream.read_line(&mut line).await.unwrap();
    // the leaving is reported before the response of the command
    session
        .send("notifyclientleftview clid=3\n\rerror id=512 msg=invalid\\sclientID\n\r")
        .await;

    assert_eq!(
        next(&mut events).await,
        Event::Joined {
            nickname: "Kurz".into(),
            is_new: false
        }
    );
    assert_eq!(
        next(&mut events).await,
        Event::Left {
            nickname: "Kurz".into()
        }
    );
}

#[tokio::test]
async fn loads_channels_with_users() {
    let (server, config) = Server::start().await;
    let (teamspeak, _events) = connect(config);
    let mut session = server.accept("").await;

    let (channels, ()) = tokio::join!(teamspeak.channels(), async {
        session
            .expect(
                "channellist",
                r"cid=1 pid=0 channel_name=Lobby|cid=2 pid=1 channel_name=Raum\s1",
            )
            .await;
        session
            .expect(
                "clientlist -times",
                "clid=1 cid=2 client_nickname=A client_type=0 client_idle_time=7200000",
            )
            .await;
    });

    let channels = channels.unwrap();
    assert_eq!(channels[0].name, "Lobby");
    assert_eq!(channels[0].children[0].name, "Raum 1");
    let user = &channels[0].children[0].users[0];
    assert_eq!(user.nickname, "A");
    assert_eq!(user.idle, Duration::from_secs(2 * 60 * 60));
}

#[tokio::test]
async fn reconnects_after_lost_connection() {
    let (server, config) = Server::start().await;
    let (teamspeak, mut events) = connect(config);

    let mut session = server.accept("").await;
    let (channels, ()) = tokio::join!(teamspeak.channels(), async {
        let mut line = String::new();
        session.stream.read_line(&mut line).await.unwrap();
        drop(session);
    });
    assert!(matches!(channels, Err(ChannelsError::Disconnected)));

    let mut session = server
        .accept("clid=1 client_nickname=A client_type=0")
        .await;
    session.send("notifyclientleftview clid=1\n\r").await;
    assert_eq!(
        next(&mut events).await,
        Event::Left {
            nickname: "A".into()
        }
    );
}
