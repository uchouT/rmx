//! An attached client's side: what it asks of the daemon, and what it makes
//! of the answers. What the user pressed to ask is the caller's business.

use rmx_proto::client::{self, Place, Size, Spawn, Target};
use rmx_proto::server::{self, Exit, SessionInfo};
use rmx_proto::{MAX_PAYLOAD, SessionAddr};

use crate::push;

/// One connection to the daemon, through any number of sessions.
pub struct Client {
    /// The size of the client's terminal.
    size: Size,
    /// What a session the client starts is started with: `KEY=VALUE`
    /// entries, each followed by a 0 byte.
    env: Vec<u8>,
    /// The session opened last.
    current: Option<(String, u32)>,
    /// Opens not answered yet. Output which comes before the last answer is
    /// from a session left behind.
    opening: usize,
    /// Lists not answered yet.
    listing: usize,
    /// The move which waits for the answer to a list.
    moving: Option<Move>,
    /// Typed while a move waits, for wherever it leads.
    held: Vec<u8>,
    /// What becomes of the client if the last open fails.
    on_failure: Failure,
}

enum Failure {
    /// It goes back to the current session.
    Return,
    /// It is done: there is nowhere to go back to.
    End,
    /// It is done: the current session ended, and the open was for another
    /// of its group.
    Exited(Exit),
}

/// A session to open, named by where it is from the current one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Move {
    NextSession,
    PreviousSession,
    /// The next group's session used last.
    NextGroup,
    PreviousGroup,
    /// A new session in the group.
    NewSession,
}

/// What a packet of the daemon comes to.
pub struct Outcome<'a> {
    /// Packets for the daemon, encoded.
    pub send: Vec<u8>,
    pub then: Step<'a>,
}

pub enum Step<'a> {
    /// Nothing for the caller to do.
    Next,
    /// Write these bytes to the terminal.
    Show(&'a [u8]),
    /// The session opened last is the current one, and its screen follows:
    /// reset the terminal.
    Opened,
    /// The current session has ended, and its group with it; there is no
    /// current session now.
    Exited(Exit),
    /// The daemon refused an open, and there is no session to go back to;
    /// there is no current session.
    Failed(server::Error),
    /// The packet makes no sense here: close the connection.
    Invalid,
}

impl Client {
    /// A client whose terminal has `size`, and which starts sessions with
    /// the environment entries `env`.
    pub fn new(size: Size, env: Vec<u8>) -> Self {
        Self {
            size,
            env,
            current: None,
            opening: 0,
            listing: 0,
            moving: None,
            held: Vec::new(),
            on_failure: Failure::End,
        }
    }

    /// The session opened last.
    pub fn current(&self) -> Option<SessionAddr<'_>> {
        let (group, id) = self.current.as_ref()?;
        Some(SessionAddr { group, id: *id })
    }

    /// Opens the session at `place` and has its output flow. A session this
    /// starts starts in `dir`, or where the session left is if `dir` is
    /// empty.
    pub fn open(&mut self, place: Place<'_>, dir: &str) -> Vec<u8> {
        let mut send = Vec::new();
        self.push_open(&mut send, place, dir);
        send
    }

    /// Opens a session near the current one. Ignored while another open or
    /// move is under way: it would start from a session which is not there
    /// yet.
    pub fn step(&mut self, to: Move) -> Vec<u8> {
        let mut send = Vec::new();
        if self.opening > 0 || self.moving.is_some() {
            return send;
        }
        let Some((group, _)) = &self.current else {
            return send;
        };
        if to == Move::NewSession {
            let group = group.clone();
            self.push_open(&mut send, Place::New(&group), "");
        } else {
            // Which session that is, only the daemon knows.
            push(&mut send, &client::Message::List);
            self.listing += 1;
            self.moving = Some(to);
        }
        send
    }

    /// How the current session ended, while the client looks for another of
    /// its group. The daemon exits with the last session, so it may hang up
    /// meanwhile.
    pub fn exited(&self) -> Option<Exit> {
        match self.on_failure {
            Failure::Exited(exit) => Some(exit),
            _ => None,
        }
    }

    /// What the user typed, for the session.
    pub fn input(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut send = Vec::new();
        match self.moving {
            Some(_) => self.held.extend_from_slice(bytes),
            None => push_input(&mut send, bytes),
        }
        send
    }

    /// The client's terminal has a new size.
    pub fn resize(&mut self, size: Size) -> Vec<u8> {
        self.size = size;
        let mut send = Vec::new();
        push(&mut send, &client::Message::Resize(size));
        send
    }

    /// Stops the session's output, while something else uses the terminal.
    pub fn pause(&mut self) -> Vec<u8> {
        let mut send = Vec::new();
        push(&mut send, &client::Message::Pause);
        send
    }

    /// Has the session's output flow again, starting with its screen.
    pub fn resume(&mut self, size: Size) -> Vec<u8> {
        self.size = size;
        let mut send = Vec::new();
        push(&mut send, &client::Message::Resume(size));
        send
    }

    /// Takes the next packet of the daemon.
    pub fn process<'a>(&mut self, packet: &'a [u8]) -> Outcome<'a> {
        let Ok(message) = rmx_proto::decode(packet) else {
            return Outcome::step(Step::Invalid);
        };
        let then = match message {
            server::Message::Opened { .. } if self.opening == 0 => Step::Invalid,
            server::Message::Opened { addr, .. } => {
                self.opening -= 1;
                self.on_failure = Failure::Return;
                self.current = Some((addr.group.to_owned(), addr.id));
                match self.opening {
                    0 => Step::Opened,
                    _ => Step::Next,
                }
            }
            server::Message::Error(error) if self.opening == 0 => Step::Failed(error),
            server::Message::Error(error) => {
                self.opening -= 1;
                return self.failed(error);
            }
            // From a session left behind.
            server::Message::Output(_) | server::Message::Exited(_) | server::Message::Go(_)
                if self.opening > 0 =>
            {
                Step::Next
            }
            server::Message::Output(bytes) => Step::Show(bytes),
            server::Message::Exited(exit) => return self.move_on(exit),
            server::Message::Go(place) => return self.go(place),
            server::Message::Sessions(sessions) => return self.listed(&sessions),
            server::Message::Ok | server::Message::Text(_) => Step::Invalid,
        };
        Outcome::step(then)
    }

    /// The current session ended: on to the one of its group used last, if
    /// there is one.
    fn move_on<'a>(&mut self, exit: Exit) -> Outcome<'a> {
        let Some((group, _)) = self.current.clone() else {
            return Outcome::step(Step::Exited(exit));
        };
        let mut send = Vec::new();
        self.push_open(&mut send, Place::Last(&group), "");
        self.on_failure = Failure::Exited(exit);
        let then = Step::Next;
        Outcome { send, then }
    }

    /// An open failed, which left the client without a current session.
    fn failed<'a>(&mut self, error: server::Error) -> Outcome<'a> {
        let mut send = Vec::new();
        // A later open decides where the client ends up.
        if self.opening > 0 {
            return Outcome::step(Step::Next);
        }
        let missing = matches!(
            error,
            server::Error::NoGroup | server::Error::NoSession | server::Error::Spawn { .. }
        );
        let then = match std::mem::replace(&mut self.on_failure, Failure::End) {
            Failure::Exited(exit) => Step::Exited(exit),
            // The session to go to is not there: back to the one left.
            Failure::Return if missing => match self.current.clone() {
                Some((group, id)) => {
                    let addr = SessionAddr { group: &group, id };
                    self.push_open(&mut send, Place::Session(addr), "");
                    Step::Next
                }
                None => Step::Failed(error),
            },
            Failure::Return | Failure::End => Step::Failed(error),
        };
        Outcome { send, then }
    }

    /// Someone switched the client to the session at `place`.
    fn go<'a>(&mut self, place: Place<'_>) -> Outcome<'a> {
        let mut send = Vec::new();
        if Some(place) != self.current().map(Place::Session) {
            self.push_open(&mut send, place, "");
        }
        let then = Step::Next;
        Outcome { send, then }
    }

    /// The answer to a list: the move which waited for it is made.
    fn listed<'a>(&mut self, sessions: &[SessionInfo<'_>]) -> Outcome<'a> {
        if self.listing == 0 {
            return Outcome::step(Step::Invalid);
        }
        self.listing -= 1;
        let mut send = Vec::new();
        if let Some(to) = self.moving.take() {
            if let Some(target) = self.neighbor(sessions, to) {
                self.push_open(&mut send, target, "");
            }
            self.push_held(&mut send);
        }
        let then = Step::Next;
        Outcome { send, then }
    }

    /// The session `to` leads to from the current one, going around at the
    /// ends; `None` if there is no other.
    fn neighbor<'s>(&self, sessions: &[SessionInfo<'s>], to: Move) -> Option<Place<'s>> {
        let (group, id) = self.current.as_ref()?;
        let forward = matches!(to, Move::NextSession | Move::NextGroup);
        match to {
            Move::NextSession | Move::PreviousSession => {
                let in_group = sessions.iter().filter(|s| s.addr.group == group);
                let addrs: Vec<SessionAddr<'s>> = in_group.map(|s| s.addr).collect();
                let at = addrs.iter().position(|addr| addr.id == *id)?;
                let next = addrs.get(around(addrs.len(), at, forward)?)?;
                Some(Place::Session(*next))
            }
            Move::NextGroup | Move::PreviousGroup => {
                // Sessions come ordered by group.
                let mut groups: Vec<&'s str> = sessions.iter().map(|s| s.addr.group).collect();
                groups.dedup();
                let at = groups.iter().position(|g| g == group)?;
                let next = groups.get(around(groups.len(), at, forward)?)?;
                Some(Place::Group(next))
            }
            Move::NewSession => None,
        }
    }

    fn push_open(&mut self, send: &mut Vec<u8>, place: Place<'_>, dir: &str) {
        let spawn = Spawn {
            size: self.size,
            dir,
            env: &self.env,
        };
        push(send, &client::Message::Open(Target::new(place, spawn)));
        push(send, &client::Message::Resume(self.size));
        self.opening += 1;
        // A move which waits is overtaken; what was held for it goes here.
        if self.moving.take().is_some() {
            self.push_held(send);
        }
    }

    fn push_held(&mut self, send: &mut Vec<u8>) {
        push_input(send, &self.held);
        self.held.clear();
    }
}

impl Outcome<'_> {
    fn step(then: Step<'_>) -> Outcome<'_> {
        let send = Vec::new();
        Outcome { send, then }
    }
}

fn push_input(send: &mut Vec<u8>, bytes: &[u8]) {
    for chunk in bytes.chunks(MAX_PAYLOAD) {
        push(send, &client::Message::Input(chunk));
    }
}

/// The index after or before `at` among `len`, going around at the ends;
/// `None` if `at` is alone.
fn around(len: usize, at: usize, forward: bool) -> Option<usize> {
    if len < 2 {
        return None;
    }
    let step = if forward { 1 } else { len - 1 };
    Some((at + step) % len)
}
