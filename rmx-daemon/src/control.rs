//! The control thread. It starts the sessions, and has every control
//! connection. What their requests come to is for [`rmx_core::Control`] to
//! decide.

use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::thread::JoinHandle;
use std::time::Duration;

use mio::net::UnixListener;
use mio::{Events, Interest, Poll, Token};
use rmx_core::control::{Outcome, Step};
use rmx_core::{Addr, Conn};
use rmx_proto::SessionAddr;
use rmx_proto::client::{Directory, Size};
use rmx_proto::daemon::{self, Error};
use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook_mio::v1_0::Signals;

use crate::session::{self, ClientConn, Command, Event, Handle, Mailbox};
use crate::sys;

const LISTENER: Token = Token(0);
const WAKE: Token = Token(1);
const SIGNALS: Token = Token(2);
const FIRST_CONN: usize = 3;
const BOTH: Interest = Interest::READABLE.add(Interest::WRITABLE);

/// How long a daemon without sessions waits for the client which started it.
const IDLE: Duration = Duration::from_secs(5);

/// The sessions' threads, by address.
type Sessions = HashMap<Addr, Handle>;

/// Runs until the last session has ended.
pub fn run(mut listener: UnixListener) -> io::Result<()> {
    let poll = Poll::new()?;
    let (mailbox, session_events) = Mailbox::new(poll.registry(), WAKE)?;
    let mut signals = Signals::new([SIGTERM, SIGINT])?;
    poll.registry()
        .register(&mut listener, LISTENER, Interest::READABLE)?;
    poll.registry()
        .register(&mut signals, SIGNALS, Interest::READABLE)?;

    let mut daemon = Daemon {
        poll,
        listener,
        session_events,
        mailbox,
        state: rmx_core::Control::default(),
        sessions: Sessions::new(),
        ending: Vec::new(),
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
        // Before any connection: a session reports its end before it tells
        // its clients, and one which moves on must not be sent back there.
        if daemon.session_events() {
            // The last clients are still being told.
            for thread in daemon.ending.drain(..) {
                let _ = thread.join();
            }
            return Ok(());
        }
        for event in &events {
            match event.token() {
                LISTENER => daemon.accept(),
                // Ending the process closes every PTY, which ends every
                // session as closing its terminal would.
                SIGNALS => return Ok(()),
                WAKE => {}
                token => daemon.serve(token),
            }
        }
    }
}

struct Daemon {
    poll: Poll,
    listener: UnixListener,
    session_events: Receiver<Event>,
    /// How the sessions reach this thread; each gets a copy.
    mailbox: Mailbox<Event>,
    state: rmx_core::Control,
    sessions: Sessions,
    /// The threads of sessions which ended, while they see their clients
    /// off.
    ending: Vec<JoinHandle<()>>,
    conns: HashMap<Token, ControlConn>,
    next_conn: usize,
}

/// A control connection.
struct ControlConn {
    conn: ClientConn,
    /// Its last answer is on its way and nothing more is read from it.
    closing: bool,
}

/// A session a connection goes to, and what for.
enum Away {
    /// For the request at the head of the connection.
    Visit(Addr),
    /// For good, as a session connection whose terminal has `size` and whose
    /// client runs in `env`.
    Attach {
        addr: Addr,
        name: String,
        size: Size,
        env: Vec<u8>,
    },
}

impl Daemon {
    fn accept(&mut self) {
        while let Ok((stream, _)) = self.listener.accept() {
            self.adopt(Conn::new(stream));
        }
    }

    /// Takes in a control connection: a new one, or one a session gave back.
    fn adopt(&mut self, mut conn: ClientConn) {
        let token = Token(self.next_conn);
        self.next_conn += 1;
        if self
            .poll
            .registry()
            .register(conn.stream_mut(), token, BOTH)
            .is_ok()
        {
            self.conns.insert(
                token,
                ControlConn {
                    conn,
                    closing: false,
                },
            );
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
                Event::Returned { conn } => self.adopt(conn),
                Event::Exited(addr) => {
                    self.state.exited(addr.borrow());
                    if let Some(handle) = self.sessions.remove(&addr) {
                        self.ending.retain(|thread| !thread.is_finished());
                        self.ending.push(handle.thread);
                    }
                    ended = true;
                }
            }
        }
        ended && self.state.is_empty()
    }

    /// Carries out what a control connection has sent. It is taken out of
    /// `conns` and only put back if it stays with this thread.
    fn serve(&mut self, token: Token) {
        let Some(mut client) = self.conns.remove(&token) else {
            return;
        };
        while !client.closing {
            match client.conn.fill() {
                Ok(0) => return,
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return,
            }
        }
        while !client.closing {
            let packet = match client.conn.raw() {
                Ok(Some(packet)) => packet,
                Ok(None) => break,
                // Where the next packet starts cannot be relied on.
                Err(e) => {
                    let _ = client.conn.send(&daemon::ControlMessage::Error(e.into()));
                    client.closing = true;
                    break;
                }
            };
            let Self {
                state,
                sessions,
                mailbox,
                ..
            } = &mut *self;
            let Outcome { send, then } = state.process(packet);
            let started = match then {
                Step::Next => Ok(None),
                Step::Close => {
                    client.closing = true;
                    Ok(None)
                }
                Step::Visit { addr } => Ok(Some(Away::Visit(addr.into()))),
                Step::Kill { addrs } => {
                    for addr in addrs {
                        if let Some(handle) = sessions.get(&addr.into()) {
                            // One which cannot take it is ending already.
                            let _ = handle.mailbox.post(Command::Kill);
                        }
                    }
                    Ok(None)
                }
                Step::Create {
                    addr,
                    size,
                    dir,
                    env,
                } => {
                    let started = start_session(sessions, mailbox, addr, size, dir, env);
                    started
                        .map(|()| None)
                        .map_err(|errno| (Addr::from(addr), errno))
                }
                Step::Attach {
                    addr,
                    name,
                    size,
                    env,
                    start,
                } => {
                    let started = match start {
                        Some(dir) => start_session(sessions, mailbox, addr, size, dir, env),
                        None => Ok(()),
                    };
                    let away = Away::Attach {
                        addr: addr.into(),
                        name: name.to_owned(),
                        size,
                        env: env.to_owned(),
                    };
                    started
                        .map(|()| Some(away))
                        .map_err(|errno| (Addr::from(addr), errno))
                }
            };
            let away = match started {
                Ok(Some(away)) => away,
                Ok(None) => {
                    client.conn.skip();
                    client.conn.send_raw(&send);
                    continue;
                }
                Err((addr, errno)) => {
                    state.exited(addr.borrow());
                    client.conn.skip();
                    let error = daemon::ControlMessage::Error(Error::Spawn { errno });
                    let _ = client.conn.send(&error);
                    continue;
                }
            };
            // A visit leaves its request for the session to read; an attach
            // is dealt with, and the session reads on from what follows it.
            let visit = matches!(away, Away::Visit(_));
            if !visit {
                client.conn.skip();
            }
            match self.hand_over(token, client.conn, away) {
                Ok(()) => return,
                // The session ended a moment ago; its exit is on its way here.
                Err(conn) => {
                    client.conn = conn;
                    if visit {
                        client.conn.skip();
                    }
                    let error = daemon::ControlMessage::Error(Error::NoSession);
                    let _ = client.conn.send(&error);
                }
            }
        }
        match client.conn.flush() {
            // Dropping the connection closes it.
            Ok(true) if client.closing => {}
            Ok(_) => {
                self.conns.insert(token, client);
            }
            Err(_) => {}
        }
    }

    /// Gives a connection to a session. Gives it back if the session has
    /// ended.
    fn hand_over(&self, token: Token, mut conn: ClientConn, away: Away) -> Result<(), ClientConn> {
        let registry = self.poll.registry();
        let _ = registry.deregister(conn.stream_mut());
        let (addr, command) = match away {
            Away::Visit(addr) => (addr, Command::Visit { conn }),
            Away::Attach {
                addr,
                name,
                size,
                env,
            } => (
                addr,
                Command::Attach {
                    conn,
                    name,
                    size,
                    env,
                },
            ),
        };
        let handed = match self.sessions.get(&addr) {
            Some(handle) => handle.mailbox.post(command),
            None => Err(command),
        };
        let Err(Command::Visit { mut conn } | Command::Attach { mut conn, .. }) = handed else {
            return Ok(());
        };
        let _ = registry.register(conn.stream_mut(), token, BOTH);
        Err(conn)
    }
}

/// Starts the session at `addr` in `dir`, with a PTY of `size` and with `env`.
/// Returns the errno if it could not be started.
fn start_session(
    sessions: &mut Sessions,
    mailbox: &Mailbox<Event>,
    addr: SessionAddr<'_>,
    size: Size,
    dir: Directory<'_>,
    env: &[u8],
) -> Result<(), i32> {
    let dir = match dir {
        Directory::Home => None,
        Directory::Path(path) => Some(PathBuf::from(path)),
        // Where that session's shell is.
        Directory::Of(of) => sessions
            .get(&of.into())
            .and_then(|handle| sys::cwd(handle.pid)),
    };
    match session::spawn(addr, size, dir.as_deref(), env, mailbox.clone()) {
        Ok(handle) => {
            sessions.insert(addr.into(), handle);
            Ok(())
        }
        Err(e) => {
            eprintln!("rmx: {}:{}: {e}", addr.group, addr.id);
            Err(e.raw_os_error().unwrap_or(0))
        }
    }
}
