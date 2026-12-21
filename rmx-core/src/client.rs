//! A client's side, for a terminal attached to sessions: what it asks of the
//! daemon, and what it makes of the answers. What the user pressed to ask is
//! the caller's business.
//!
//! The terminal is attached through a session connection. To move it, the
//! client attaches a new connection first, and closes the old one only once
//! that worked: if it did not, the terminal stays where it is. What the user
//! types meanwhile waits, and goes where the terminal ends up.

use alloc::borrow::ToOwned as _;
use alloc::string::String;
use alloc::vec::Vec;

use rmx_proto::client::{ControlMessage, Directory, SessionMessage, Size};
use rmx_proto::daemon::{self, Exit, SessionInfo};
use rmx_proto::{MAX_PAYLOAD, Place, SessionAddr};

use crate::push;
use crate::terminal::Input;

/// One of the client's connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    /// The session connection the terminal is attached through.
    Session,
    /// The connection being attached in its place.
    Pending,
}

/// A terminal, through any number of sessions.
pub struct Client {
    /// The size of the client's terminal.
    size: Size,
    /// What a session the client starts is started with: `KEY=VALUE`
    /// entries, each followed by a 0 byte.
    env: Vec<u8>,
    /// The session the terminal is attached to, or was last.
    current: Option<(String, u32)>,
    /// How the current session ended. Its connection is closed.
    exit: Option<Exit>,
    /// The session's output is paused, while something else uses the
    /// terminal.
    paused: bool,
    pending: Option<Pending>,
}

/// The connection being attached.
struct Pending {
    /// The move which waits for the answer to a list; the attach goes out
    /// after it.
    moving: Option<Move>,
    /// The size of the terminal when the attach went out.
    size: Size,
    /// What the user typed since the move began.
    typed: Vec<u8>,
}

/// A session to attach to, named by where it is from the current one.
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
    /// Bytes for the terminal.
    pub show: &'a [u8],
    /// Packets for the connection the packet came from, encoded.
    pub send: Vec<u8>,
    pub then: Step,
}

/// What the caller does next, after `show` and `send`.
pub enum Step {
    Next,
    /// Make a new connection, the pending one, and send these packets on it.
    Connect(Vec<u8>),
    /// The pending connection is the session connection now, and the screen
    /// of its session follows: close the old one, and reset the terminal.
    Attached,
    /// The pending connection came to nothing: close it, and send these
    /// packets on the session connection. The terminal stays where it is.
    Abandon(Vec<u8>),
    /// Being attached is over.
    End(End),
}

/// Why being attached is over.
pub enum End {
    /// The current session ended, and there is no other to go to.
    Exited(Exit),
    /// The daemon refused to attach a terminal which is attached nowhere
    /// yet, or hung up on the client.
    Failed(daemon::Error),
    /// The daemon is gone.
    Lost,
    /// The daemon sent a packet which makes no sense here.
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
            exit: None,
            paused: false,
            pending: None,
        }
    }

    /// The session the terminal is attached to, or was last.
    pub fn current(&self) -> Option<SessionAddr<'_>> {
        let (group, id) = self.current.as_ref()?;
        Some(SessionAddr { group, id: *id })
    }

    /// Attaches the terminal to the session at `place`, through a new
    /// connection: returns what to send on it, or `None` while another move
    /// is under way. A session this starts starts in `dir`, or where the
    /// current session is if `dir` is `None`.
    pub fn attach(&mut self, place: Place<'_>, dir: Option<&str>) -> Option<Vec<u8>> {
        if self.pending.is_some() {
            return None;
        }
        Some(self.move_to(place, dir))
    }

    /// Attaches the terminal to a session near the current one, through a
    /// new connection: returns what to send on it, or `None` while another
    /// move is under way or there is no current session.
    pub fn step(&mut self, to: Move) -> Option<Vec<u8>> {
        if self.pending.is_some() || !self.attached() {
            return None;
        }
        let (group, _) = self.current.clone()?;
        if to == Move::NewSession {
            return Some(self.move_to(Place::New(&group), None));
        }
        // Which session that is, only the daemon knows.
        let mut send = Vec::new();
        push(&mut send, &ControlMessage::List);
        let (moving, size, typed) = (Some(to), self.size, Vec::new());
        self.pending = Some(Pending {
            moving,
            size,
            typed,
        });
        Some(send)
    }

    /// What the user typed, for the session. While the terminal moves, it
    /// waits for where the terminal ends up; what the terminal sent on its
    /// own answers the session it was asked by, and goes now.
    pub fn input(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut send = Vec::new();
        let attached = self.attached();
        match &mut self.pending {
            Some(pending) => runs(bytes, |run, report| match report {
                true if attached => push_run(&mut send, run, true),
                true => {}
                false => pending.typed.extend_from_slice(run),
            }),
            None if attached => push_typed(&mut send, bytes),
            None => {}
        }
        send
    }

    /// The client's terminal has a new size.
    pub fn resize(&mut self, size: Size) -> Vec<u8> {
        self.size = size;
        self.to_session(&SessionMessage::Resize(size))
    }

    /// Stops the session's output, while something else uses the terminal.
    /// Moving the terminal elsewhere, or failing to, has it flow again.
    pub fn pause(&mut self) -> Vec<u8> {
        self.paused = true;
        self.to_session(&SessionMessage::Pause)
    }

    /// Has the session's output flow again, starting with its screen.
    pub fn resume(&mut self, size: Size) -> Vec<u8> {
        self.size = size;
        self.paused = false;
        self.to_session(&SessionMessage::Resume(size))
    }

    /// Takes the next packet of the daemon, on connection `link`.
    pub fn process<'a>(&mut self, link: Link, packet: &'a [u8]) -> Outcome<'a> {
        let (mut show, mut send) = (&[][..], Vec::new());
        let then = match link {
            Link::Session => match rmx_proto::decode(packet) {
                Ok(daemon::SessionMessage::Output(bytes)) => {
                    show = bytes;
                    Step::Next
                }
                Ok(daemon::SessionMessage::Exited(exit)) => self.exited(exit),
                Ok(daemon::SessionMessage::Go(place)) => self.go(place),
                Ok(daemon::SessionMessage::Error(error)) => Step::End(End::Failed(error)),
                Err(_) => Step::End(End::Invalid),
            },
            Link::Pending => match rmx_proto::decode(packet) {
                Ok(message) => self.pending(&mut send, message),
                Err(_) => Step::End(End::Invalid),
            },
        };
        Outcome { show, send, then }
    }

    /// The daemon closed connection `link`, or a new connection could not be
    /// made.
    pub fn hung_up(&mut self, link: Link) -> Step {
        match link {
            // As it does after an exit.
            Link::Session if self.exit.is_some() => Step::Next,
            Link::Session => Step::End(End::Lost),
            Link::Pending => self.fell_through(None),
        }
    }

    /// The current session ended; its connection is closed next.
    fn exited(&mut self, exit: Exit) -> Step {
        self.exit = Some(exit);
        match (self.pending.is_some(), self.current.clone()) {
            // Where the move leads decides.
            (true, _) | (false, None) => Step::Next,
            // On to the one of the group used last, if there is one.
            (false, Some((group, _))) => Step::Connect(self.move_to(Place::Last(&group), None)),
        }
    }

    /// Someone switched the terminal to `place`.
    fn go(&mut self, place: Place<'_>) -> Step {
        let here = self.current().map(Place::Session);
        if self.pending.is_some() || here == Some(place) {
            Step::Next
        } else {
            Step::Connect(self.move_to(place, None))
        }
    }

    /// Takes a packet of the pending connection; packets for it go to `send`.
    fn pending(&mut self, send: &mut Vec<u8>, message: daemon::ControlMessage<'_>) -> Step {
        let Some(&Pending {
            moving, size: sent, ..
        }) = self.pending.as_ref()
        else {
            return Step::End(End::Invalid);
        };
        match message {
            daemon::ControlMessage::Sessions(sessions) => match moving {
                Some(to) => match self.neighbor(&sessions, to) {
                    Some(place) => {
                        self.push_attach(send, place, None);
                        Step::Next
                    }
                    None => self.fell_through(None),
                },
                None => Step::End(End::Invalid),
            },
            daemon::ControlMessage::Attached { addr, .. } if moving.is_none() => {
                let typed = self.pending.take().map(|p| p.typed).unwrap_or_default();
                self.current = Some((addr.group.to_owned(), addr.id));
                self.exit = None;
                self.paused = false;
                // The terminal was resized while the attach was on its way.
                if self.size != sent {
                    push(send, &SessionMessage::Resize(self.size));
                }
                push_typed(send, &typed);
                Step::Attached
            }
            daemon::ControlMessage::Error(error) => self.fell_through(Some(error)),
            daemon::ControlMessage::Attached { .. }
            | daemon::ControlMessage::Ok
            | daemon::ControlMessage::Text(_) => Step::End(End::Invalid),
        }
    }

    /// The pending connection came to nothing: the terminal stays where it
    /// is, if anywhere.
    fn fell_through(&mut self, error: Option<daemon::Error>) -> Step {
        let typed = self.pending.take().map(|p| p.typed).unwrap_or_default();
        match (self.exit, &self.current, error) {
            (Some(exit), _, _) => Step::End(End::Exited(exit)),
            (None, Some(_), _) => {
                let mut send = Vec::new();
                if self.paused {
                    send = self.resume(self.size);
                }
                push_typed(&mut send, &typed);
                Step::Abandon(send)
            }
            (None, None, Some(error)) => Step::End(End::Failed(error)),
            (None, None, None) => Step::End(End::Lost),
        }
    }

    /// Whether the terminal is attached through a session connection.
    fn attached(&self) -> bool {
        self.current.is_some() && self.exit.is_none()
    }

    fn to_session(&self, message: &SessionMessage<'_>) -> Vec<u8> {
        let mut send = Vec::new();
        if self.attached() {
            push(&mut send, message);
        }
        send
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
                Some(Place::Last(next))
            }
            Move::NewSession => None,
        }
    }

    /// Begins a move to `place`: returns what to send on the new connection.
    fn move_to(&mut self, place: Place<'_>, dir: Option<&str>) -> Vec<u8> {
        let mut send = Vec::new();
        self.push_attach(&mut send, place, dir);
        send
    }

    /// Queues the attach of the pending connection. A session it starts
    /// starts in `dir`, or where the current session is.
    fn push_attach(&mut self, send: &mut Vec<u8>, place: Place<'_>, dir: Option<&str>) {
        let current = self.current.clone();
        let dir = match (dir, &current) {
            (Some(path), _) => Directory::Path(path),
            (None, Some((group, id))) => Directory::Of(SessionAddr { group, id: *id }),
            (None, None) => Directory::Home,
        };
        let (size, env) = (self.size, &self.env);
        push(
            send,
            &ControlMessage::Attach {
                place,
                size,
                dir,
                env,
            },
        );
        // A move which waited for a list keeps what was typed.
        let typed = self.pending.take().map(|p| p.typed).unwrap_or_default();
        let moving = None;
        self.pending = Some(Pending {
            moving,
            size,
            typed,
        });
    }
}

/// Queues what the user typed: runs of what the user did as `Input`, and of
/// what the terminal sent on its own as `Report`.
fn push_typed(send: &mut Vec<u8>, bytes: &[u8]) {
    runs(bytes, |run, report| push_run(send, run, report));
}

/// Splits what came from the terminal into runs of what the user did, and of
/// what the terminal sent on its own, `report`.
fn runs(bytes: &[u8], mut f: impl FnMut(&[u8], bool)) {
    let (mut rest, mut start, mut report) = (bytes, 0, false);
    while !rest.is_empty() {
        let at = bytes.len() - rest.len();
        let this = Input::take(&mut rest).0 == Input::Report;
        if this != report {
            f(&bytes[start..at], report);
            (start, report) = (at, this);
        }
    }
    f(&bytes[start..], report);
}

fn push_run(send: &mut Vec<u8>, bytes: &[u8], report: bool) {
    for chunk in bytes.chunks(MAX_PAYLOAD) {
        let message = match report {
            true => SessionMessage::Report(chunk),
            false => SessionMessage::Input(chunk),
        };
        push(send, &message);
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
