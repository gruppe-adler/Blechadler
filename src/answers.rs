//! Remembers the answers to links, so that they can follow the changes of their message

use std::{
    collections::{BTreeMap, HashMap},
    sync::Mutex,
    time::{Duration, Instant},
};

use tokio::sync::watch;
use twilight_model::{
    channel::Message,
    id::{
        Id,
        marker::{MessageMarker, UserMarker},
    },
};

use crate::links::Links;

/// Older answers stay as they are, if their message changes
const MAX_REMEMBERED: usize = 1000;
/// Each author gets only this many answers in `LIMIT_PERIOD`
pub const MAX_ANSWERS: usize = 10;
const LIMIT_PERIOD: Duration = Duration::from_secs(60);

/// What happened to a message
#[derive(Clone, Debug)]
pub enum Change {
    /// It's new or has other links
    Posted(Box<Message>),
    Deleted,
    /// Nothing happened to it, but the bot is shutting down
    Stopped,
}

pub type Changes = watch::Receiver<Option<Change>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reply {
    pub id: Id<MessageMarker>,
    /// Whether the bot has hidden the embeds of the original message
    pub hides_embeds: bool,
}

/// Only one task at a time works on an answer. It's told about changes, and then cleans up itself.
struct Answer {
    links: Links,
    changes: watch::Sender<Option<Change>>,
    /// None, while a task works on it
    finished: Option<Reply>,
}

#[derive(Default)]
struct State {
    /// Ids are sorted by time, so the first one is the oldest
    known: BTreeMap<Id<MessageMarker>, Answer>,
    stopped: bool,
}

#[derive(Default)]
pub struct Answers(Mutex<State>);

impl Answers {
    /// The caller has to work on the answer until `finish` returns None. Returns None, if nobody should.
    pub fn start(&self, message: Id<MessageMarker>, links: Links) -> Option<Changes> {
        let mut state = self.0.lock().unwrap();
        if state.stopped || state.known.contains_key(&message) {
            return None;
        }
        if state.known.len() >= MAX_REMEMBERED {
            let mut answers = state.known.iter();
            let oldest = answers.find(|(_, answer)| answer.finished.is_some());
            if let Some(oldest) = oldest.map(|(id, _)| *id) {
                state.known.remove(&oldest);
            }
        }
        let (sender, changes) = watch::channel(None);
        let answer = Answer {
            links,
            changes: sender,
            finished: None,
        };
        state.known.insert(message, answer);
        Some(changes)
    }

    /// Returns the next change, if the reply is already outdated
    pub fn finish(&self, message: Id<MessageMarker>, reply: Option<Reply>) -> Option<Change> {
        let mut state = self.0.lock().unwrap();
        let stopped = state.stopped.then_some(Change::Stopped);
        let answer = state.known.get_mut(&message)?;
        match answer.changes.send_replace(stopped) {
            None | Some(Change::Stopped) => {
                answer.finished = reply;
                if reply.is_none() {
                    state.known.remove(&message);
                }
                None
            }
            change => change,
        }
    }

    /// See `change`. Discord also reports an edit when only the embeds have changed.
    pub fn edit(&self, message: Message, links: Links) -> Option<(Reply, Change, Changes)> {
        let id = message.id;
        self.change(id, Change::Posted(Box::new(message)), Some(links))
    }

    /// See `change`
    pub fn delete(&self, message: Id<MessageMarker>) -> Option<(Reply, Change, Changes)> {
        self.change(message, Change::Deleted, None)
    }

    /// Tells the task which works on the answer. If there is none, the caller has to do it like after
    /// `start`, and gets the outdated reply.
    fn change(
        &self,
        message: Id<MessageMarker>,
        change: Change,
        links: Option<Links>,
    ) -> Option<(Reply, Change, Changes)> {
        let mut state = self.0.lock().unwrap();
        let stopped = state.stopped.then_some(Change::Stopped);
        let answer = state.known.get_mut(&message)?;
        if let Some(links) = links {
            if answer.links == links {
                return None;
            }
            answer.links = links;
        }
        if let Some(reply) = answer.finished.take() {
            answer.changes.send_replace(stopped);
            return Some((reply, change, answer.changes.subscribe()));
        }
        answer.changes.send_if_modified(|waiting| {
            let is_deleted = matches!(waiting, Some(Change::Deleted));
            if !is_deleted {
                *waiting = Some(change);
            }
            !is_deleted
        });
        None
    }

    /// Unfinished answers are given up, because nobody would clean them up after a restart
    pub fn stop(&self) {
        let mut state = self.0.lock().unwrap();
        state.stopped = true;
        for answer in state.known.values() {
            answer.changes.send_if_modified(|waiting| {
                let is_unknown = answer.finished.is_none() && waiting.is_none();
                if is_unknown {
                    *waiting = Some(Change::Stopped);
                }
                is_unknown
            });
        }
    }
}

/// Limits how many answers a single author can cause
#[derive(Default)]
pub struct AuthorLimit(Mutex<HashMap<Id<UserMarker>, Vec<Instant>>>);

impl AuthorLimit {
    /// Returns false, if there were too many
    pub fn allow(&self, author: Id<UserMarker>) -> bool {
        let mut answers = self.0.lock().unwrap();
        answers.retain(|_, times| {
            times.retain(|time| time.elapsed() < LIMIT_PERIOD);
            !times.is_empty()
        });
        let times = answers.entry(author).or_default();
        let is_allowed = times.len() < MAX_ANSWERS;
        if is_allowed {
            times.push(Instant::now());
        }
        is_allowed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPLY: Reply = Reply {
        id: Id::new(5000),
        hides_embeds: false,
    };

    #[test]
    fn only_remembers_the_latest_answers() {
        let answers = Answers::default();
        let count = MAX_REMEMBERED as u64 + 2;
        for id in 1..=count {
            assert!(answers.start(Id::new(id), Links::default()).is_some());
            // somebody still works on the first one
            if id > 1 {
                assert!(answers.finish(Id::new(id), Some(REPLY)).is_none());
            }
        }

        assert!(answers.delete(Id::new(2)).is_none());
        assert!(answers.delete(Id::new(3)).is_none());
        assert!(answers.delete(Id::new(4)).is_some());
        assert!(answers.delete(Id::new(count)).is_some());
        assert!(matches!(
            {
                answers.delete(Id::new(1));
                answers.finish(Id::new(1), Some(REPLY))
            },
            Some(Change::Deleted)
        ));
    }

    #[test]
    fn finished_answers_stay_when_stopping() {
        let answers = Answers::default();
        let message = Id::new(1);
        let changes = answers.start(message, Links::default()).unwrap();
        answers.stop();

        assert!(matches!(*changes.borrow(), Some(Change::Stopped)));
        assert!(answers.finish(message, Some(REPLY)).is_none());
        assert_eq!(answers.delete(message).unwrap().0, REPLY);
        assert!(answers.start(Id::new(2), Links::default()).is_none());
    }

    #[test]
    fn limits_each_author() {
        let limit = AuthorLimit::default();
        for _ in 0..MAX_ANSWERS {
            assert!(limit.allow(Id::new(1)));
        }
        assert!(!limit.allow(Id::new(1)));
        assert!(limit.allow(Id::new(2)));
    }
}
