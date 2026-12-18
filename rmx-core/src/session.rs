//! A session's side: its terminal, and the connections whose current session
//! it is.

use std::collections::BTreeMap;

use rmx_proto::client::{self, Format, Size};
use rmx_proto::server::{self, Error, Exit};
use rmx_proto::{MAX_PAYLOAD, SessionAddr};

use crate::terminal;
use crate::{push, push_output};

/// A client with more than this queued stops receiving output until it has
/// caught up.
const MAX_BACKLOG: usize = 4 << 20;
/// Input beyond this is dropped while the session's process does not read.
const MAX_INPUT: usize = 1 << 20;

/// The terminal a session's process draws on, as far as a session needs it.
pub trait Vt {
    /// Takes output of the session's process.
    fn feed(&mut self, bytes: &[u8]);
    fn resize(&mut self, size: Size);
    /// Bytes which recreate the terminal on a freshly reset one.
    fn snapshot(&mut self) -> Vec<u8>;
    /// The screen in use, below at most `scrollback` lines of scrollback, as
    /// text in `format`.
    fn history(&self, format: Format, scrollback: u32) -> Vec<u8>;
}

/// A connection a session was handed. Ids grow in the order connections
/// arrive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConnId(pub usize);

/// The terminal of a session and the connections to it: which of them are
/// clients, which clients receive output, and whose terminal size the PTY
/// follows.
///
/// A connection becomes a client by its first resume. Until then it may send
/// input but is shown nothing and has no say in the size.
pub struct Session<V> {
    group: String,
    id: u32,
    vt: V,
    /// The size of the PTY, and of `vt`.
    size: Size,
    conns: BTreeMap<ConnId, Peer>,
    leader: Option<ConnId>,
    next_id: usize,
    /// Input the PTY has not taken yet.
    input: Vec<u8>,
}

/// What a connection is to the session.
#[derive(Default)]
struct Peer {
    /// `None` until its first resume.
    client: Option<Client>,
    /// It waits for the control thread's answer to its last packet, and is
    /// not read meanwhile: answers come in the order of the questions.
    asked: bool,
}

struct Client {
    size: Size,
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

/// What a packet, or an event of the session's own, comes to.
#[derive(Default)]
pub struct Outcome {
    /// Packets for the connection, encoded.
    pub send: Vec<u8>,
    /// The size to give the PTY first, if it changed.
    pub resize: Option<Size>,
    pub then: Step,
}

#[derive(Default)]
pub enum Step {
    /// The packet is dealt with; on to the next one.
    #[default]
    Next,
    /// The packet is dealt with, and [`input`](Session::input) has more for
    /// the PTY.
    Input,
    /// The packet is dealt with, and made the connection a client: the
    /// session counts as used from now.
    Joined,
    /// The packet asks for the session to end.
    Kill,
    /// The packet is dealt with, and `send` is for connection `conn`, which
    /// may be the one which sent it: packets encoded, to go out before those
    /// of the outcome.
    Tell { conn: ConnId, send: Vec<u8> },
    /// The packet is the control thread's to answer: pass it on as it is, to
    /// [`Control::answer`](crate::Control::answer), then on to the next one.
    /// The answer goes to the connection unchanged.
    Ask,
    /// Not now: leave the packet where it is, until the answer to the last
    /// one is [`answered`](Session::answered).
    Wait,
    /// The packet opens another session: leave it where it is, and give the
    /// connection back to the control thread. It has left this session.
    Leave,
    /// Close the connection once `send` is out: where its next packet starts
    /// cannot be relied on.
    Close,
}

impl<V: Vt> Session<V> {
    /// A session without connections. `vt` and the PTY have `size`.
    pub fn new(addr: SessionAddr<'_>, vt: V, size: Size) -> Self {
        Self {
            group: addr.group.to_owned(),
            id: addr.id,
            vt,
            size,
            conns: BTreeMap::new(),
            leader: None,
            next_id: 0,
            input: Vec::new(),
        }
    }

    /// Takes in a connection, which is not a client yet. Returns its id and
    /// its greeting: `Opened`, with the session's display name `name`.
    pub fn join(&mut self, name: &str) -> (ConnId, Vec<u8>) {
        let id = ConnId(self.next_id);
        self.next_id += 1;
        self.conns.insert(id, Peer::default());

        let addr = SessionAddr {
            group: &self.group,
            id: self.id,
        };
        let mut send = Vec::new();
        push(&mut send, &server::Message::Opened { addr, name });
        (id, send)
    }

    /// Takes the next packet of connection `id`.
    pub fn process(&mut self, id: ConnId, packet: &[u8]) -> Outcome {
        let Some(peer) = self.conns.get_mut(&id) else {
            return Outcome::default();
        };
        if peer.asked {
            return Outcome::step(Step::Wait);
        }
        let message = match rmx_proto::decode(packet) {
            Ok(message) => message,
            Err(e) => {
                let mut send = Vec::new();
                push(&mut send, &server::Message::Error(e.into()));
                let (resize, then) = (None, Step::Close);
                return Outcome { send, resize, then };
            }
        };
        match message {
            // The control thread knows the other sessions.
            client::Message::Open(_) => {
                let resize = self.leave(id);
                let (send, then) = (Vec::new(), Step::Leave);
                Outcome { send, resize, then }
            }
            client::Message::List | client::Message::Rename { .. } => {
                peer.asked = true;
                Outcome::step(Step::Ask)
            }
            client::Message::Resume(size) => {
                let joined = peer.client.is_none();
                let flow = Flow::Live;
                peer.client = Some(Client { size, flow });
                // The first client leads.
                self.leader.get_or_insert(id);
                let mut outcome = self.restore();
                if joined {
                    outcome.then = Step::Joined;
                }
                outcome
            }
            client::Message::Pause => {
                if let Some(client) = self.client(id) {
                    client.flow = Flow::Paused;
                }
                Outcome::default()
            }
            client::Message::Input(bytes) => {
                // Every client's terminal answers the queries of the session's
                // process; only the leader's answers are passed on. A client
                // the user does something in takes the lead.
                let mut resize = None;
                if self.client(id).is_some() && self.leader != Some(id) {
                    if !terminal::by_user(bytes) {
                        return Outcome::default();
                    }
                    self.leader = Some(id);
                    resize = self.follow_leader();
                }
                if self.input.len() + bytes.len() <= MAX_INPUT {
                    self.input.extend_from_slice(bytes);
                }
                let (send, then) = (Vec::new(), Step::Input);
                Outcome { send, resize, then }
            }
            client::Message::Resize(size) => {
                let resize = match self.client(id) {
                    Some(client) => {
                        client.size = size;
                        self.follow_leader()
                    }
                    None => None,
                };
                let (send, then) = (Vec::new(), Step::Next);
                Outcome { send, resize, then }
            }
            client::Message::Kill => Outcome::step(Step::Kill),
            client::Message::History { format, scrollback } => {
                let text = self.vt.history(format, scrollback);
                let mut send = Vec::new();
                for chunk in text.chunks(MAX_PAYLOAD) {
                    push(&mut send, &server::Message::Text(chunk));
                }
                push(&mut send, &server::Message::Ok);
                let (resize, then) = (None, Step::Next);
                Outcome { send, resize, then }
            }
            client::Message::Switch(place) => {
                let mut send = Vec::new();
                let then = match self.leader {
                    Some(leader) => {
                        let mut go = Vec::new();
                        push(&mut go, &server::Message::Go(place));
                        push(&mut send, &server::Message::Ok);
                        Step::Tell {
                            conn: leader,
                            send: go,
                        }
                    }
                    None => {
                        push(&mut send, &server::Message::Error(Error::NoClient));
                        Step::Next
                    }
                };
                let resize = None;
                Outcome { send, resize, then }
            }
        }
    }

    /// The control thread's answer to the last packet of `id` is in, and its
    /// next packets are taken again.
    pub fn answered(&mut self, id: ConnId) {
        if let Some(peer) = self.conns.get_mut(&id) {
            peer.asked = false;
        }
    }

    /// The connection is gone. The oldest remaining client takes over from a
    /// leader which leaves; returns the size the PTY then has to be given.
    pub fn leave(&mut self, id: ConnId) -> Option<Size> {
        self.conns.remove(&id);
        if self.leader == Some(id) {
            let mut clients = self.conns.iter().filter(|(_, peer)| peer.client.is_some());
            self.leader = clients.next().map(|(&id, _)| id);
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
        let client = self.conns.get(&id).and_then(|peer| peer.client.as_ref());
        client.is_some_and(|client| client.flow == Flow::Live)
    }

    /// Bytes are still queued for connection `id` after a write. A client
    /// with too many stops receiving output; one which got everything after
    /// that is sent the screen it missed.
    pub fn flushed(&mut self, id: ConnId, backlog: usize) -> Outcome {
        let Some(client) = self.client(id) else {
            return Outcome::default();
        };
        match client.flow {
            Flow::Live if backlog > MAX_BACKLOG => client.flow = Flow::Lagging,
            Flow::Lagging if backlog == 0 => {
                client.flow = Flow::Live;
                return self.restore();
            }
            _ => {}
        }
        Outcome::default()
    }

    /// Input for the PTY, oldest first.
    pub fn input(&self) -> &[u8] {
        &self.input
    }

    /// The PTY took the first `n` bytes of [`input`](Self::input), or its
    /// process is gone and they are dropped.
    pub fn wrote(&mut self, n: usize) {
        self.input.drain(..n.min(self.input.len()));
    }

    /// The session's process has exited: what every connection is told.
    pub fn exited(&self, exit: Exit) -> Vec<u8> {
        let mut send = Vec::new();
        push(&mut send, &server::Message::Exited(exit));
        send
    }

    fn client(&mut self, id: ConnId) -> Option<&mut Client> {
        self.conns.get_mut(&id)?.client.as_mut()
    }

    /// The screen, after giving the PTY the size the screen is taken at.
    fn restore(&mut self) -> Outcome {
        let resize = self.follow_leader();
        let mut send = Vec::new();
        push_output(&mut send, &self.vt.snapshot());
        let then = Step::Next;
        Outcome { send, resize, then }
    }

    fn follow_leader(&mut self) -> Option<Size> {
        let size = self.client(self.leader?)?.size;
        (size != self.size).then(|| {
            self.size = size;
            self.vt.resize(size);
            size
        })
    }
}

impl Outcome {
    fn step(then: Step) -> Self {
        Self {
            then,
            ..Self::default()
        }
    }
}
