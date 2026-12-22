//! The control thread's side: which sessions there are, and the requests of
//! control connections.

use alloc::borrow::ToOwned as _;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::cmp::Reverse;

use rmx_proto::client::{ControlMessage, Directory, Size};
use rmx_proto::daemon::{self, Error, SessionInfo};
use rmx_proto::{Place, SessionAddr};

use crate::push;

/// The sessions, by group. A group is nothing more than the sessions which
/// carry its name: it appears with the first and is gone with the last.
#[derive(Default)]
pub struct Control {
    groups: BTreeMap<String, BTreeMap<u32, Entry>>,
    /// Counts attaches, to tell which session of a group was used last.
    clock: u64,
}

struct Entry {
    /// Shown to the user; says nothing about which session this is.
    name: String,
    /// When a connection last attached to it, by `clock`; 0 if none did.
    used: u64,
}

/// What a packet comes to.
pub struct Outcome<'a> {
    /// Packets for the connection, encoded.
    pub send: Vec<u8>,
    pub then: Step<'a>,
}

pub enum Step<'a> {
    /// The packet is dealt with; on to the next one.
    Next,
    /// The packet is a request about this session: give it the connection
    /// with the packet still unread, for [`Session::request`]. The session
    /// gives the connection back.
    ///
    /// [`Session::request`]: crate::Session::request
    Visit { addr: SessionAddr<'a> },
    /// The connection is a session connection of this session from here on:
    /// give it to the session for good, for [`Session::join`] with `name`
    /// and `size`. The packet is dealt with.
    ///
    /// With `start`, the session is a new one, to be started first with a
    /// PTY of `size`. It is in the registry already, so that the next attach
    /// finds it. One which cannot be started ends as any session does, see
    /// [`exited`](Control::exited).
    ///
    /// [`Session::join`]: crate::Session::join
    Attach {
        addr: SessionAddr<'a>,
        name: &'a str,
        size: Size,
        start: Option<Start<'a>>,
    },
    /// Close the connection once `send` is out: where its next packet starts
    /// cannot be relied on.
    Close,
}

/// How a new session is started.
pub struct Start<'a> {
    pub dir: Directory<'a>,
    /// `KEY=VALUE` entries, each followed by a 0 byte.
    pub env: &'a [u8],
}

impl Control {
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// Takes a packet of a control connection.
    pub fn process<'a>(&'a mut self, packet: &'a [u8]) -> Outcome<'a> {
        let mut send = Vec::new();
        let message = match rmx_proto::decode(packet) {
            Ok(message) => message,
            Err(e) => {
                push(&mut send, &daemon::ControlMessage::Error(e.into()));
                return Outcome {
                    send,
                    then: Step::Close,
                };
            }
        };
        let answer = match message {
            ControlMessage::List => daemon::ControlMessage::Sessions(self.list()),
            ControlMessage::Rename { addr, name } => match self.entry(addr) {
                Ok(entry) => {
                    entry.name = name.to_owned();
                    daemon::ControlMessage::Ok
                }
                Err(error) => daemon::ControlMessage::Error(error),
            },
            ControlMessage::Kill(addr)
            | ControlMessage::Send { addr, .. }
            | ControlMessage::History { addr, .. }
            | ControlMessage::Switch { addr, .. } => match self.entry(addr) {
                Ok(_) => {
                    return Outcome {
                        send,
                        then: Step::Visit { addr },
                    };
                }
                Err(error) => daemon::ControlMessage::Error(error),
            },
            ControlMessage::Attach {
                place,
                size,
                dir,
                env,
            } => match self.attach(place, size, Start { dir, env }) {
                Ok(then) => return Outcome { send, then },
                Err(error) => daemon::ControlMessage::Error(error),
            },
        };
        push(&mut send, &answer);
        Outcome {
            send,
            then: Step::Next,
        }
    }

    /// A session ended, or could not be started. A group goes with its last
    /// session.
    pub fn exited(&mut self, addr: SessionAddr<'_>) {
        if let Some(sessions) = self.groups.get_mut(addr.group) {
            sessions.remove(&addr.id);
            if sessions.is_empty() {
                self.groups.remove(addr.group);
            }
        }
    }

    /// Finds the session at `place`, or adds the one it starts, and counts
    /// it as used.
    fn attach<'a>(
        &'a mut self,
        place: Place<'a>,
        size: Size,
        start: Start<'a>,
    ) -> Result<Step<'a>, Error> {
        let (addr, start) = match place {
            Place::Session(addr) => (addr, None),
            Place::Last(group) => {
                let id = self.last_used(group).ok_or(Error::NoGroup)?;
                (SessionAddr { group, id }, None)
            }
            Place::Group(group) => match self.last_used(group) {
                Some(id) => (SessionAddr { group, id }, None),
                None => (self.add(group), Some(start)),
            },
            Place::New(group) => (self.add(group), Some(start)),
        };
        self.clock += 1;
        let clock = self.clock;
        let entry = self.entry(addr)?;
        entry.used = clock;
        Ok(Step::Attach {
            addr,
            name: &entry.name,
            size,
            start,
        })
    }

    /// Adds a session to `group`, with an id one past the highest there.
    fn add<'a>(&mut self, group: &'a str) -> SessionAddr<'a> {
        let sessions = self.groups.entry(group.to_owned()).or_default();
        let last = sessions.keys().next_back();
        let id = last.map_or(0, |last| last + 1);
        sessions.insert(
            id,
            Entry {
                name: String::new(),
                used: 0,
            },
        );
        SessionAddr { group, id }
    }

    fn entry(&mut self, addr: SessionAddr<'_>) -> Result<&mut Entry, Error> {
        let sessions = self.groups.get_mut(addr.group).ok_or(Error::NoGroup)?;
        sessions.get_mut(&addr.id).ok_or(Error::NoSession)
    }

    /// The session of `group` used last, or its first if none was used yet.
    fn last_used(&self, group: &str) -> Option<u32> {
        let sessions = self.groups.get(group)?;
        let last = sessions
            .iter()
            .max_by_key(|&(&id, entry)| (entry.used, Reverse(id)));
        last.map(|(&id, _)| id)
    }

    /// All sessions, by group name, then id.
    fn list(&self) -> Vec<SessionInfo<'_>> {
        let sessions = self.groups.iter().flat_map(|(group, sessions)| {
            sessions.iter().map(move |(&id, entry)| SessionInfo {
                addr: SessionAddr { group, id },
                name: &entry.name,
            })
        });
        sessions.collect()
    }
}
