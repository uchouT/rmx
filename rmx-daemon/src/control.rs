//! The control thread. It starts the sessions' threads, and has every
//! connection which has no current session. What those connections' packets
//! come to is for [`rmx_core::Control`] to decide.

use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use mio::net::UnixListener;
use mio::{Events, Interest, Poll, Registry, Token, Waker};
use rmx_core::Conn;
use rmx_core::control::{Dir, Outcome, Start, Step};
use rmx_proto::SessionAddr;
use rmx_proto::server;
use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook_mio::v1_0::Signals;

use crate::session::{self, ClientConn, Command, Control, Event, Handle};

const LISTENER: Token = Token(0);
const WAKE: Token = Token(1);
const SIGNALS: Token = Token(2);
const FIRST_CONN: usize = 3;
const BOTH: Interest = Interest::READABLE.add(Interest::WRITABLE);

/// How long a daemon without sessions waits for the client which started it.
const IDLE: Duration = Duration::from_secs(5);

/// The sessions' threads, by address.
type Sessions = HashMap<(String, u32), Handle>;

/// Runs until the last session has ended.
pub(crate) fn run(mut listener: UnixListener) -> io::Result<()> {
    let poll = Poll::new()?;
    let waker = Arc::new(Waker::new(poll.registry(), WAKE)?);
    let mut signals = Signals::new([SIGTERM, SIGINT])?;
    poll.registry()
        .register(&mut listener, LISTENER, Interest::READABLE)?;
    poll.registry()
        .register(&mut signals, SIGNALS, Interest::READABLE)?;

    let (events, session_events) = mpsc::channel();
    let mut daemon = Daemon {
        poll,
        listener,
        session_events,
        control: Control { events, waker },
        state: rmx_core::Control::default(),
        sessions: Sessions::new(),
        conns: HashMap::new(),
        next_conn: FIRST_CONN,
    };

    let mut events = Events::with_capacity(64);
    loop {
        let idle = daemon.state.is_empty() && daemon.conns.is_empty();
        match daemon.poll.poll(&mut events, idle.then_some(IDLE)) {
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
            Ok(()) if idle && events.is_empty() => return Ok(()),
            Ok(()) => {}
        }
        for event in &events {
            match event.token() {
                LISTENER => daemon.accept(),
                // Ending the process closes every PTY, which ends every
                // session as closing its terminal would.
                SIGNALS => return Ok(()),
                WAKE => {
                    if daemon.session_events() {
                        return Ok(());
                    }
                }
                token => daemon.serve(token),
            }
        }
    }
}

struct Daemon {
    poll: Poll,
    listener: UnixListener,
    session_events: Receiver<Event>,
    control: Control,
    state: rmx_core::Control,
    sessions: Sessions,
    /// The connections without a current session.
    conns: HashMap<Token, Pending>,
    next_conn: usize,
}

struct Pending {
    conn: ClientConn,
    /// Where the session it left is, for a session it starts to be there
    /// too.
    dir: Option<PathBuf>,
    /// Its last reply is on its way and nothing more is read from it.
    closing: bool,
}

impl Daemon {
    fn accept(&mut self) {
        while let Ok((stream, _)) = self.listener.accept() {
            self.adopt(Conn::new(stream), None);
        }
    }

    /// Takes in a connection: a new one, or one a session gave back.
    fn adopt(&mut self, mut conn: ClientConn, dir: Option<PathBuf>) {
        let token = Token(self.next_conn);
        self.next_conn += 1;
        if self
            .poll
            .registry()
            .register(conn.stream_mut(), token, BOTH)
            .is_ok()
        {
            let closing = false;
            let pending = Pending { conn, dir, closing };
            self.conns.insert(token, pending);
            // A connection which a session gave back may have come with
            // packets.
            self.serve(token);
        }
    }

    /// Returns whether the last session has ended.
    fn session_events(&mut self) -> bool {
        let mut ended = false;
        while let Ok(event) = self.session_events.try_recv() {
            match event {
                Event::Clients { group, id, count } => {
                    self.state.clients(SessionAddr { group: &group, id }, count);
                }
                Event::Returned { conn, dir } => self.adopt(conn, dir),
                Event::Ask {
                    group,
                    id,
                    conn,
                    packet,
                } => {
                    // Only questions come this way.
                    let Outcome { send, .. } = self.state.process(&packet);
                    if let Some(handle) = self.sessions.get(&(group, id)) {
                        let packet = send;
                        let _ = handle.send(Command::Answer { conn, packet });
                    }
                }
                Event::Exited { group, id } => {
                    self.state.exited(SessionAddr { group: &group, id });
                    self.sessions.remove(&(group, id));
                    ended = true;
                }
            }
        }
        ended && self.state.is_empty()
    }

    /// Carries out what a connection has sent. It is taken out of `conns`
    /// and only put back if it stays with this thread.
    fn serve(&mut self, token: Token) {
        let Some(mut pending) = self.conns.remove(&token) else {
            return;
        };
        while !pending.closing {
            match pending.conn.fill() {
                Ok(0) => return,
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return,
            }
        }
        while !pending.closing {
            let packet = match pending.conn.raw() {
                Ok(Some(packet)) => packet,
                Ok(None) => break,
                // Where the next packet starts cannot be relied on.
                Err(e) => {
                    let _ = pending.conn.send(&server::Message::Error(e.into()));
                    pending.closing = true;
                    break;
                }
            };
            let Self {
                poll,
                state,
                sessions,
                control,
                ..
            } = &mut *self;
            let Outcome { send, then } = state.process(packet);
            match then {
                Step::Next => {}
                Step::Open { addr, name, start } => {
                    let started = match start {
                        Some(start) => {
                            let left = pending.dir.as_deref();
                            start_session(sessions, control, addr, start, left)
                        }
                        None => Ok(()),
                    };
                    let session = sessions.get(&(addr.group.to_owned(), addr.id));
                    let name = name.to_owned();
                    pending.conn.skip();
                    let error = match started {
                        Err(errno) => server::Error::Spawn { errno },
                        Ok(()) => {
                            let registry = poll.registry();
                            match hand_over(registry, session, token, pending.conn, name) {
                                Ok(()) => return,
                                Err(conn) => {
                                    pending.conn = conn;
                                    server::Error::NoSession
                                }
                            }
                        }
                    };
                    let _ = pending.conn.send(&server::Message::Error(error));
                    continue;
                }
                Step::Close => pending.closing = true,
            }
            pending.conn.skip();
            pending.conn.send_raw(&send);
        }
        match pending.conn.flush() {
            // Dropping the connection closes it.
            Ok(true) if pending.closing => {}
            Ok(_) => {
                self.conns.insert(token, pending);
            }
            Err(_) => {}
        }
    }
}

/// Starts the thread of the session at `addr`. `left` is where the session
/// is which the connection that asks for it left. Returns the errno if the
/// thread could not be started; the session's end is reported all the same.
fn start_session(
    sessions: &mut Sessions,
    control: &Control,
    addr: SessionAddr<'_>,
    start: Start<'_>,
    left: Option<&Path>,
) -> Result<(), i32> {
    let dir = match start.dir {
        Dir::Given(dir) => Some(Path::new(dir)),
        Dir::Left => left,
    };
    match session::spawn(addr, start.size, dir, start.env, control.clone()) {
        Ok(handle) => {
            sessions.insert((addr.group.to_owned(), addr.id), handle);
            Ok(())
        }
        Err(e) => {
            eprintln!("rmx: {}:{}: {e}", addr.group, addr.id);
            Err(e.raw_os_error().unwrap_or(0))
        }
    }
}

/// Gives a connection to a session, with what the client sent behind its
/// open, for the session to read. Gives the connection back if the session
/// ended a moment ago; its exit is still on its way here.
fn hand_over(
    registry: &Registry,
    session: Option<&Handle>,
    token: Token,
    mut conn: ClientConn,
    name: String,
) -> Result<(), ClientConn> {
    let _ = registry.deregister(conn.stream_mut());
    let command = Command::Open { conn, name };
    let handed = match session {
        Some(handle) => handle.send(command),
        None => Err(command),
    };
    let Err(Command::Open { mut conn, .. }) = handed else {
        return Ok(());
    };
    let _ = registry.register(conn.stream_mut(), token, BOTH);
    Err(conn)
}
