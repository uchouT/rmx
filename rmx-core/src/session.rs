//! A session's side: its terminal, its session connections, and the requests
//! about it.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::vec::Vec;

use rmx_proto::client::{ControlMessage, Format, SessionMessage, Size};
use rmx_proto::daemon::{self, Error, Exit};
use rmx_proto::{MAX_PAYLOAD, SessionAddr};

use crate::{Addr, push, push_output};

/// A connection with more than this queued stops receiving output until it
/// has caught up.
const MAX_BACKLOG: usize = 4 << 20;
/// Input beyond this is dropped while the session's process does not read.
const MAX_INPUT: usize = 1 << 20;

/// The terminal a session's process draws on, as far as a session needs it.
pub trait Vt {
    /// Takes output of the session's process.
    fn feed(&mut self, bytes: &[u8]);
    fn resize(&mut self, size: Size);
    /// Whether the process asked to have its terminal's size reported in its
    /// input: mode 2048. It may not listen for SIGWINCH then.
    fn reports_size(&self) -> bool;
    /// Bytes which recreate the terminal on a freshly reset one.
    fn snapshot(&mut self) -> Vec<u8>;
    /// The screen in use, below at most `scrollback` lines of scrollback, as
    /// text in `format`.
    fn history(&self, format: Format, scrollback: u32) -> Vec<u8>;
}

/// A session connection. Ids grow in the order connections attach.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConnId(pub usize);

/// The terminal of a session and its session connections: which of them
/// receive output, and whose terminal size the PTY follows.
pub struct Session<V> {
    addr: Addr,
    vt: V,
    /// The size of the PTY, and of `vt`.
    size: Size,
    conns: BTreeMap<ConnId, ConnState>,
    leader: Option<ConnId>,
    next_id: usize,
    /// Input the PTY has not taken yet.
    input: Vec<u8>,
}

/// A session connection, as the session sees it.
struct ConnState {
    /// The size of its terminal.
    size: Size,
    /// The environment its client runs in, encoded.
    env: Vec<u8>,
    flow: Flow,
}

#[derive(PartialEq, Eq)]
enum Flow {
    /// Receives output as it is produced.
    Live,
    /// Asked for no output.
    Paused,
    /// Could not keep up; receives nothing until it has, then the screen.
    Lagging,
}

/// What a session connection's packet, or an event of the session's own,
/// comes to.
#[derive(Default)]
pub struct Outcome {
    /// Packets for the connection, encoded.
    pub send: Vec<u8>,
    /// The size to give the PTY first, if it changed.
    pub resize: Option<Size>,
    /// Close the connection once `send` is out: where its next packet starts
    /// cannot be relied on.
    pub close: bool,
}

/// What a request comes to.
pub struct Answer {
    /// The answer, encoded.
    pub send: Vec<u8>,
    /// Packets for a session connection, encoded.
    pub tell: Option<(ConnId, Vec<u8>)>,
}

impl<V: Vt> Session<V> {
    /// A session without connections. `vt` and the PTY have `size`.
    pub fn new(addr: SessionAddr<'_>, vt: V, size: Size) -> Self {
        Self {
            addr: addr.into(),
            vt,
            size,
            conns: BTreeMap::new(),
            leader: None,
            next_id: 0,
            input: Vec::new(),
        }
    }

    /// Takes in a session connection whose terminal has `size`, and whose
    /// client runs in `env`: the user is at that terminal now, so it leads.
    /// Returns its id, and its greeting: `Attached`, with the session's display
    /// name `name`, then the screen.
    pub fn join(&mut self, name: &str, size: Size, env: Vec<u8>) -> (ConnId, Outcome) {
        let id = ConnId(self.next_id);
        self.next_id += 1;
        self.conns.insert(
            id,
            ConnState {
                size,
                env,
                flow: Flow::Live,
            },
        );
        self.leader = Some(id);

        let addr = self.addr.borrow();
        let mut send = Vec::new();
        push(&mut send, &daemon::ControlMessage::Attached { addr, name });
        (id, self.restore(send))
    }

    /// Takes the next packet of session connection `id`.
    pub fn process(&mut self, id: ConnId, packet: &[u8]) -> Outcome {
        if !self.conns.contains_key(&id) {
            return Outcome::default();
        }
        let message = match rmx_proto::decode(packet) {
            Ok(message) => message,
            Err(e) => {
                let mut send = Vec::new();
                push(&mut send, &daemon::SessionMessage::Error(e.into()));
                return Outcome {
                    send,
                    close: true,
                    ..Outcome::default()
                };
            }
        };
        match message {
            SessionMessage::Input(bytes) => {
                // The user does something in this terminal: it leads.
                self.leader = Some(id);
                let resize = self.follow_leader();
                self.write(bytes);
                Outcome {
                    resize,
                    ..Outcome::default()
                }
            }
            SessionMessage::Report(bytes) => {
                // Every terminal answers the queries of the session's
                // process; only the leader's answers are passed on.
                if self.leader != Some(id) {
                    return Outcome::default();
                }
                self.write(bytes);
                Outcome::default()
            }
            SessionMessage::Resize(size) => {
                if let Some(conn) = self.conns.get_mut(&id) {
                    conn.size = size;
                }
                Outcome {
                    resize: self.follow_leader(),
                    ..Outcome::default()
                }
            }
            SessionMessage::Pause => {
                if let Some(conn) = self.conns.get_mut(&id) {
                    conn.flow = Flow::Paused;
                }
                Outcome::default()
            }
            SessionMessage::Resume(size) => {
                // The user is back from whatever else used this terminal.
                self.leader = Some(id);
                if let Some(conn) = self.conns.get_mut(&id) {
                    conn.size = size;
                    conn.flow = Flow::Live;
                }
                self.restore(Vec::new())
            }
        }
    }

    /// Takes a request about this session, of a control connection which is
    /// handed over for it and given back after.
    pub fn request(&mut self, packet: &[u8]) -> Answer {
        let (mut send, mut tell) = (Vec::new(), None);
        let answer = match rmx_proto::decode(packet) {
            Ok(ControlMessage::Send { bytes, .. }) => {
                if self.write(bytes) {
                    daemon::ControlMessage::Ok
                } else {
                    daemon::ControlMessage::Error(Error::Full)
                }
            }
            Ok(ControlMessage::History {
                format, scrollback, ..
            }) => {
                let text = self.vt.history(format, scrollback);
                for chunk in text.chunks(MAX_PAYLOAD) {
                    push(&mut send, &daemon::ControlMessage::Text(chunk));
                }
                daemon::ControlMessage::Ok
            }
            Ok(ControlMessage::Switch { place, .. }) => match self.leader {
                Some(leader) => {
                    let mut go = Vec::new();
                    push(&mut go, &daemon::SessionMessage::Go(place));
                    tell = Some((leader, go));
                    daemon::ControlMessage::Ok
                }
                None => daemon::ControlMessage::Error(Error::NoClient),
            },
            Ok(ControlMessage::Environment(_)) => match self.leader() {
                Some(leader) => daemon::ControlMessage::Environment(&leader.env),
                None => daemon::ControlMessage::Error(Error::NoClient),
            },
            // The control thread answers the others itself.
            Ok(_) | Err(_) => daemon::ControlMessage::Error(Error::Invalid),
        };
        push(&mut send, &answer);
        Answer { send, tell }
    }

    /// The connection is gone. The oldest remaining one takes over from a
    /// leader which leaves; returns the size the PTY then has to be given.
    pub fn leave(&mut self, id: ConnId) -> Option<Size> {
        self.conns.remove(&id);
        if self.leader == Some(id) {
            self.leader = self.conns.keys().next().copied();
        }
        self.follow_leader()
    }

    /// Takes output of the session's process; returns it as packets for
    /// every connection which [`is_live`](Self::is_live).
    pub fn output(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.vt.feed(bytes);
        let mut send = Vec::new();
        if self.conns.keys().any(|&id| self.is_live(id)) {
            push_output(&mut send, bytes);
        }
        send
    }

    /// Whether the connection is sent output as it is produced.
    pub fn is_live(&self, id: ConnId) -> bool {
        self.conns
            .get(&id)
            .is_some_and(|conn| conn.flow == Flow::Live)
    }

    /// Bytes are still queued for connection `id` after a write. A
    /// connection with too many stops receiving output; one which got
    /// everything after that is sent the screen it missed.
    pub fn flushed(&mut self, id: ConnId, backlog: usize) -> Outcome {
        let Some(conn) = self.conns.get_mut(&id) else {
            return Outcome::default();
        };
        match conn.flow {
            Flow::Live if backlog > MAX_BACKLOG => conn.flow = Flow::Lagging,
            Flow::Lagging if backlog == 0 => {
                conn.flow = Flow::Live;
                return self.restore(Vec::new());
            }
            _ => {}
        }
        Outcome::default()
    }

    /// Input for the PTY, oldest first. Any packet or request may add to it,
    /// and so may a new size.
    pub fn input(&self) -> &[u8] {
        &self.input
    }

    /// The PTY took the first `n` bytes of [`input`](Self::input), or its
    /// process is gone and they are dropped.
    pub fn wrote(&mut self, n: usize) {
        self.input.drain(..n.min(self.input.len()));
    }

    /// The session's process has exited: what every connection is told
    /// before it is closed.
    pub fn exited(exit: Exit) -> Vec<u8> {
        let mut send = Vec::new();
        push(&mut send, &daemon::SessionMessage::Exited(exit));
        send
    }

    /// Queues bytes for the PTY, all of them or none; returns whether there
    /// was room.
    fn write(&mut self, bytes: &[u8]) -> bool {
        let room = self.input.len() + bytes.len() <= MAX_INPUT;
        if room {
            self.input.extend_from_slice(bytes);
        }
        room
    }

    /// The screen, behind `send`, after giving the PTY the size the screen is
    /// taken at.
    fn restore(&mut self, mut send: Vec<u8>) -> Outcome {
        let resize = self.follow_leader();
        push_output(&mut send, &self.vt.snapshot());
        Outcome {
            send,
            resize,
            ..Outcome::default()
        }
    }

    fn leader(&self) -> Option<&ConnState> {
        self.conns.get(&self.leader?)
    }

    fn follow_leader(&mut self) -> Option<Size> {
        let size = self.leader()?.size;
        if size == self.size {
            return None;
        }
        self.size = size;
        self.vt.resize(size);
        if self.vt.reports_size() {
            // A terminal reports when its own size changes, which it did not
            // if another one leads now.
            let report = format!(
                "\x1b[48;{};{};{};{}t",
                size.rows, size.cols, size.ypixel, size.xpixel
            );
            self.write(report.as_bytes());
        }
        Some(size)
    }
}
