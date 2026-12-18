//! The control thread's side: which sessions there are, and the packets of
//! connections which have no current session.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use rmx_proto::SessionAddr;
use rmx_proto::client::{self, Size, Target};
use rmx_proto::server::{self, Error, SessionInfo};

use crate::push;

/// The sessions, by group. A group is nothing more than the sessions which
/// carry its name: it appears with the first and is gone with the last.
#[derive(Default)]
pub struct Control {
    groups: BTreeMap<String, BTreeMap<u32, Entry>>,
    /// Counts uses, to tell which session of a group was used last.
    clock: u64,
}

struct Entry {
    /// Shown to the user; says nothing about which session this is.
    name: String,
    clients: u16,
    /// When a connection last became a client, by `clock`; 0 if none did.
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
    /// The connection goes to this session from here on, which greets it
    /// with `Opened`; the packet is dealt with.
    ///
    /// With `start`, the session is a new one, to be started first. It is
    /// in the registry already, so that the next open finds it. One which
    /// cannot be started ends as any session does, see
    /// [`exited`](Control::exited).
    Open {
        addr: SessionAddr<'a>,
        name: &'a str,
        start: Option<Start<'a>>,
    },
    /// Close the connection once `send` is out: where its next packet starts
    /// cannot be relied on.
    Close,
}

/// How a new session is started.
pub struct Start<'a> {
    pub size: Size,
    pub dir: Dir<'a>,
    /// `KEY=VALUE` entries, each followed by a 0 byte.
    pub env: &'a [u8],
}

/// Where a session's shell starts.
pub enum Dir<'a> {
    Given(&'a str),
    /// Where the session is which the connection left; the caller knows.
    Left,
}

impl Control {
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// Takes a packet of a connection which has no current session.
    pub fn process<'a>(&'a mut self, packet: &'a [u8]) -> Outcome<'a> {
        let message = match rmx_proto::decode(packet) {
            Ok(message) => message,
            Err(e) => {
                let mut send = Vec::new();
                push(&mut send, &server::Message::Error(e.into()));
                let then = Step::Close;
                return Outcome { send, then };
            }
        };
        let reply = match message {
            client::Message::Open(target) => match self.open(target) {
                Ok(then) => {
                    let send = Vec::new();
                    return Outcome { send, then };
                }
                Err(error) => server::Message::Error(error),
            },
            // For a current session, and there is none.
            client::Message::History { .. } => server::Message::Error(Error::NoSession),
            client::Message::Resume(_)
            | client::Message::Pause
            | client::Message::Input(_)
            | client::Message::Resize(_)
            | client::Message::Kill => {
                let send = Vec::new();
                let then = Step::Next;
                return Outcome { send, then };
            }
            question => self.reply(question),
        };
        let mut send = Vec::new();
        push(&mut send, &reply);
        let then = Step::Next;
        Outcome { send, then }
    }

    /// Takes a question which a session passed on as it came, `List` or
    /// `Rename`, and returns the answer, encoded. Any other packet is no
    /// question, and is answered with `Error` `Invalid`.
    pub fn answer(&mut self, packet: &[u8]) -> Vec<u8> {
        let reply = match rmx_proto::decode(packet) {
            Ok(question) => self.reply(question),
            Err(e) => server::Message::Error(e.into()),
        };
        let mut send = Vec::new();
        push(&mut send, &reply);
        send
    }

    /// A session's number of clients changed.
    pub fn clients(&mut self, addr: SessionAddr<'_>, count: u16) {
        if let Ok(entry) = self.entry(addr) {
            entry.clients = count;
        }
    }

    /// A connection became a client of a session: it is the one of its
    /// group used last.
    pub fn used(&mut self, addr: SessionAddr<'_>) {
        self.clock += 1;
        let clock = self.clock;
        if let Ok(entry) = self.entry(addr) {
            entry.used = clock;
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

    /// The answer to a question, which is the same whoever asks it.
    fn reply(&mut self, question: client::Message<'_>) -> server::Message<'_> {
        match question {
            client::Message::List => server::Message::Sessions(self.list()),
            client::Message::Rename { addr, name } => match self.entry(addr) {
                Ok(entry) => {
                    entry.name = name.to_owned();
                    server::Message::Ok
                }
                Err(error) => server::Message::Error(error),
            },
            _ => server::Message::Error(Error::Invalid),
        }
    }

    /// Finds the session `target` asks for, or adds the one it starts.
    fn open<'a>(&'a mut self, target: Target<'a>) -> Result<Step<'a>, Error> {
        let (addr, spawn) = match target {
            Target::Session(addr) => (addr, None),
            Target::Group(group, spawn) => match self.last_used(group) {
                Some(id) => (SessionAddr { group, id }, None),
                None => (self.add(group), Some(spawn)),
            },
            Target::New(group, spawn) => (self.add(group), Some(spawn)),
        };
        let entry = self.entry(addr)?;
        let start = spawn.map(|spawn| Start {
            size: spawn.size,
            dir: match spawn.dir {
                "" => Dir::Left,
                dir => Dir::Given(dir),
            },
            env: spawn.env,
        });
        let name = &entry.name;
        Ok(Step::Open { addr, name, start })
    }

    /// Adds a session to `group`, with an id one past the highest there.
    fn add<'a>(&mut self, group: &'a str) -> SessionAddr<'a> {
        let sessions = self.groups.entry(group.to_owned()).or_default();
        let last = sessions.keys().next_back();
        let id = last.map_or(0, |last| last + 1);
        let entry = Entry {
            name: String::new(),
            clients: 0,
            used: 0,
        };
        sessions.insert(id, entry);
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
                clients: entry.clients,
            })
        });
        sessions.collect()
    }
}
