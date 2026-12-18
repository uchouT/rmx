//! A session's thread. It owns the PTY, the terminal state and the
//! connections whose current session it is, and shares none of them. What
//! their packets come to is for [`rmx_core::Session`] to decide.

use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use mio::net::UnixStream;
use mio::unix::SourceFd;
use mio::{Events, Interest, Poll, Registry, Token, Waker};
use rmx_core::session::{Outcome, Step};
use rmx_core::{Conn, ConnId};
use rmx_proto::SessionAddr;
use rmx_proto::client::Size;
use rmx_proto::server::{self, Exit};
use rmx_vt::Terminal;
use rustix::event::{PollFd, PollFlags};
use rustix::io::Errno;

use crate::pty::{self, Pty};
use crate::sys;

const WAKE: Token = Token(0);
const MASTER: Token = Token(1);
const CHILD: Token = Token(2);
const FIRST_CLIENT: usize = 3;

const READ_CHUNK: usize = 64 * 1024;
/// How much PTY output is handled before other event sources get a turn.
const READ_BUDGET: usize = 4 * READ_CHUNK;
/// How long a killed session's process gets to exit on the hangup.
const HANGUP_GRACE: Duration = Duration::from_secs(2);
/// How long clients get to take a session's last output.
const FAREWELL: Duration = Duration::from_secs(1);

pub(crate) type ClientConn = Conn<UnixStream>;
type State = rmx_core::Session<Terminal>;

/// What the control thread sends a session.
pub(crate) enum Command {
    /// A connection whose current session this is from now on. `name` is
    /// the session's display name.
    Open { conn: ClientConn, name: String },
    /// The answer to a packet the session passed on, for the connection the
    /// packet came from.
    Answer { conn: ConnId, packet: Vec<u8> },
}

/// What a session sends the control thread.
pub(crate) enum Event {
    Clients {
        group: String,
        id: u32,
        count: u16,
    },
    /// A connection which has no current session any more.
    Returned {
        conn: ClientConn,
        /// Where the session it left is.
        dir: Option<PathBuf>,
    },
    /// A packet which is the control thread's to answer. The connection it
    /// came from stays with the session, which sends on the answer.
    Ask {
        group: String,
        id: u32,
        conn: ConnId,
        packet: Vec<u8>,
    },
    /// A connection became a client of the session.
    Used {
        group: String,
        id: u32,
    },
    Exited {
        group: String,
        id: u32,
    },
}

/// How a session reaches the control thread.
pub(crate) type Control = Mailbox<Event>;
/// How the control thread reaches a session.
pub(crate) type Handle = Mailbox<Command>;

/// The way into a thread: a channel, and a waker for the poll the thread
/// waits on, so that it looks into the channel.
pub(crate) struct Mailbox<T> {
    sender: Sender<T>,
    waker: Arc<Waker>,
}

impl<T> Mailbox<T> {
    /// A mailbox for the thread which polls `registry`, and that thread's
    /// end of it. The thread is woken with `token`.
    pub fn new(registry: &Registry, token: Token) -> io::Result<(Self, Receiver<T>)> {
        let waker = Arc::new(Waker::new(registry, token)?);
        let (sender, receiver) = mpsc::channel();
        Ok((Self { sender, waker }, receiver))
    }

    /// Gives the message back if the thread has ended.
    pub fn post(&self, message: T) -> Result<(), T> {
        self.sender.send(message).map_err(|e| e.0)?;
        // If waking fails, the thread has no poll left to wake, and the
        // message is dropped with the channel.
        let _ = self.waker.wake();
        Ok(())
    }
}

impl<T> Clone for Mailbox<T> {
    fn clone(&self) -> Self {
        let (sender, waker) = (self.sender.clone(), self.waker.clone());
        Self { sender, waker }
    }
}

/// Starts a session's thread. The session's process is started by that
/// thread; if that fails, the client whose open started the session is told.
/// However the session fails to start, its end is reported as any end is.
pub(crate) fn spawn(
    addr: SessionAddr<'_>,
    size: Size,
    dir: Option<&Path>,
    env: &[u8],
    control: Control,
) -> io::Result<Handle> {
    // First: whatever fails from here on, the session's end is reported.
    let ended = Ended {
        group: addr.group.to_owned(),
        id: addr.id,
        control,
    };
    let poll = Poll::new()?;
    let (handle, receiver) = Mailbox::new(poll.registry(), WAKE)?;

    let (dir, env) = (dir.map(Path::to_owned), env.to_owned());
    thread::Builder::new()
        .name(format!("{}:{}", addr.group, addr.id))
        .spawn(move || {
            let addr = SessionAddr {
                group: &ended.group,
                id: ended.id,
            };
            let dir = dir.as_deref();
            match Session::start(addr, size, dir, &env, poll, &receiver, &ended.control) {
                Ok(mut session) => {
                    let exit = session.run();
                    session.farewell(exit);
                }
                Err(e) => {
                    eprintln!("rmx: {}:{}: {e}", addr.group, addr.id);
                    refuse(&receiver, &ended.control, e);
                }
            }
        })?;
    Ok(handle)
}

/// Tells the control thread that the session is gone when its thread ends,
/// however it ends.
struct Ended {
    group: String,
    id: u32,
    control: Control,
}

impl Drop for Ended {
    fn drop(&mut self) {
        let (group, id) = (std::mem::take(&mut self.group), self.id);
        let _ = self.control.post(Event::Exited { group, id });
    }
}

/// Tells the client whose open started a session that it could not be
/// started.
fn refuse(commands: &Receiver<Command>, control: &Control, error: io::Error) {
    if let Ok(Command::Open { mut conn, .. }) = commands.recv() {
        let errno = error.raw_os_error().unwrap_or(0);
        let _ = conn.send(&server::Message::Error(server::Error::Spawn { errno }));
        let _ = control.post(Event::Returned { conn, dir: None });
    }
}

/// What reading a connection came to.
enum Read {
    /// It stays: everything it has sent so far is dealt with, or waits for
    /// the control thread's answer.
    Stays,
    /// It has left for another session.
    Leaving,
    /// It hung up, or does not speak the protocol.
    Gone,
}

struct Session<'a> {
    addr: SessionAddr<'a>,
    poll: Poll,
    commands: &'a Receiver<Command>,
    control: &'a Control,

    /// `None` once the session was killed.
    master: Option<OwnedFd>,
    child: std::process::Child,
    exited: OwnedFd,
    /// The PTY had more output than one turn's budget.
    more_output: bool,

    state: State,
    conns: BTreeMap<ConnId, ClientConn>,
    /// The number of clients the control thread was told last.
    reported: usize,
    /// A connection asked for the session to be ended.
    killed: bool,
}

impl<'a> Session<'a> {
    fn start(
        addr: SessionAddr<'a>,
        size: Size,
        dir: Option<&Path>,
        env: &[u8],
        poll: Poll,
        commands: &'a Receiver<Command>,
        control: &'a Control,
    ) -> io::Result<Self> {
        let Pty {
            master,
            child,
            exited,
        } = Pty::spawn(addr, size, dir, env)?;
        let terminal = Terminal::new(size).map_err(io::Error::other)?;

        let both = Interest::READABLE | Interest::WRITABLE;
        poll.registry()
            .register(&mut SourceFd(&master.as_raw_fd()), MASTER, both)?;
        poll.registry().register(
            &mut SourceFd(&exited.as_raw_fd()),
            CHILD,
            Interest::READABLE,
        )?;

        Ok(Self {
            addr,
            poll,
            commands,
            control,
            master: Some(master),
            child,
            exited,
            more_output: false,
            state: State::new(addr, terminal, size),
            conns: BTreeMap::new(),
            reported: 0,
            killed: false,
        })
    }

    /// Runs until the session's process has exited.
    fn run(&mut self) -> Exit {
        let mut events = Events::with_capacity(64);
        loop {
            // Leftover output must not wait for the next event.
            let timeout = self.more_output.then_some(Duration::ZERO);
            if let Err(e) = self.poll.poll(&mut events, timeout)
                && e.kind() != ErrorKind::Interrupted
            {
                eprintln!("rmx: {}:{}: poll: {e}", self.addr.group, self.addr.id);
                return self.kill();
            }

            for event in &events {
                match event.token() {
                    WAKE => {
                        while let Ok(command) = self.commands.try_recv() {
                            match command {
                                Command::Open { conn, name } => self.open(conn, &name),
                                Command::Answer { conn, packet } => self.answer(conn, &packet),
                            }
                        }
                    }
                    MASTER => {
                        if event.is_writable() {
                            self.write_input();
                        }
                        if event.is_readable() {
                            self.more_output = true;
                        }
                    }
                    CHILD => return self.reap(),
                    Token(token) => {
                        let id = ConnId(token - FIRST_CLIENT);
                        if event.is_readable() {
                            self.read_client(id);
                        }
                        if event.is_writable() {
                            self.flush_client(id);
                        }
                    }
                }
            }
            if self.killed {
                return self.kill();
            }
            if self.more_output {
                self.read_output(READ_BUDGET);
            }
        }
    }

    /// Takes in a connection.
    fn open(&mut self, mut conn: ClientConn, name: &str) {
        let (id, opened) = self.state.join(name);
        let token = Token(id.0 + FIRST_CLIENT);
        let both = Interest::READABLE | Interest::WRITABLE;
        if self
            .poll
            .registry()
            .register(conn.stream_mut(), token, both)
            .is_err()
        {
            return self.gone(id);
        }
        conn.send_raw(&opened);
        // Not left for later: what the client sent behind its open may be
        // what keeps this thread busy, as a kill does.
        let _ = conn.flush();
        self.conns.insert(id, conn);
        // That is in the connection already, and no event will tell.
        self.read_client(id);
    }

    /// Passes on the control thread's answer, and reads on.
    fn answer(&mut self, id: ConnId, packet: &[u8]) {
        let Some(conn) = self.conns.get_mut(&id) else {
            return;
        };
        conn.send_raw(packet);
        self.state.answered(id);
        self.read_client(id);
    }

    fn read_client(&mut self, id: ConnId) {
        // Out of the map, so that its packets can be borrowed while the rest
        // of the session changes.
        let Some(mut conn) = self.conns.remove(&id) else {
            return;
        };
        match self.serve(id, &mut conn) {
            Read::Stays => {
                if flush(&mut self.state, self.master.as_ref(), id, &mut conn) {
                    self.conns.insert(id, conn);
                } else {
                    self.gone(id);
                }
            }
            Read::Leaving => {
                let _ = self.poll.registry().deregister(conn.stream_mut());
                let dir = self.dir();
                self.tell(Event::Returned { conn, dir });
            }
            Read::Gone => self.gone(id),
        }
        self.report_clients();
    }

    /// Carries out what a connection has sent.
    fn serve(&mut self, id: ConnId, conn: &mut ClientConn) -> Read {
        loop {
            loop {
                let packet = match conn.raw() {
                    Ok(Some(packet)) => packet,
                    Ok(None) => break,
                    // Where the next packet starts cannot be relied on.
                    Err(e) => {
                        let _ = conn.send(&server::Message::Error(e.into()));
                        let _ = conn.flush();
                        return Read::Gone;
                    }
                };
                let Outcome { send, resize, then } = self.state.process(id, packet);
                self.resize(resize);
                match then {
                    Step::Next => {}
                    Step::Input => self.write_input(),
                    Step::Joined => {
                        let (group, id) = (self.addr.group.to_owned(), self.addr.id);
                        self.tell(Event::Used { group, id });
                    }
                    Step::Kill => self.killed = true,
                    Step::Ask => self.ask(id, packet),
                    Step::Wait => return Read::Stays,
                    Step::Leave => return Read::Leaving,
                    Step::Close => {
                        conn.send_raw(&send);
                        let _ = conn.flush();
                        return Read::Gone;
                    }
                }
                conn.skip();
                conn.send_raw(&send);
            }
            match conn.fill() {
                Ok(0) => return Read::Gone,
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => return Read::Stays,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return Read::Gone,
            }
        }
    }

    fn flush_client(&mut self, id: ConnId) {
        let Some(mut conn) = self.conns.remove(&id) else {
            return;
        };
        if flush(&mut self.state, self.master.as_ref(), id, &mut conn) {
            self.conns.insert(id, conn);
        } else {
            self.gone(id);
            self.report_clients();
        }
    }

    /// A connection hung up, or was closed.
    fn gone(&mut self, id: ConnId) {
        self.conns.remove(&id);
        let resize = self.state.leave(id);
        self.resize(resize);
    }

    /// Where the session is: the working directory of its shell.
    fn dir(&self) -> Option<PathBuf> {
        sys::cwd(self.child.id())
    }

    /// Passes a packet on to the control thread, which answers it.
    fn ask(&mut self, conn: ConnId, packet: &[u8]) {
        let (group, id) = (self.addr.group.to_owned(), self.addr.id);
        let packet = packet.to_owned();
        self.tell(Event::Ask {
            group,
            id,
            conn,
            packet,
        });
    }

    /// Tells the control thread `event`, and before that the number of
    /// clients if it changed: what the control thread makes of the event, a
    /// list it answers for one, has to count them as they are now.
    fn tell(&mut self, event: Event) {
        self.report_clients();
        let _ = self.control.post(event);
    }

    fn resize(&self, size: Option<Size>) {
        resize(self.master.as_ref(), size);
    }

    /// Tells the control thread how many clients there are, if that changed.
    fn report_clients(&mut self) {
        let clients = self.state.clients();
        if clients == self.reported {
            return;
        }
        self.reported = clients;
        let count = clients.try_into().unwrap_or(u16::MAX);
        let (group, id) = (self.addr.group.to_owned(), self.addr.id);
        let _ = self.control.post(Event::Clients { group, id, count });
    }

    /// Reads up to `budget` bytes of the process's output. The PTY is read
    /// whether or not anyone is attached: the process must never block on it.
    fn read_output(&mut self, budget: usize) {
        let mut chunk = vec![0; READ_CHUNK];
        let mut read = 0;
        while read < budget {
            let Some(master) = &self.master else { break };
            match rustix::io::read(master, &mut chunk) {
                Ok(n) if n > 0 => {
                    read += n;
                    self.output(&chunk[..n]);
                }
                Err(Errno::INTR) => {}
                // No more for now, or for good: reading a PTY whose other
                // side is closed fails with EIO.
                _ => {
                    self.more_output = false;
                    return;
                }
            }
        }
    }

    fn output(&mut self, bytes: &[u8]) {
        let send = self.state.output(bytes);
        if send.is_empty() {
            return;
        }
        let mut gone = Vec::new();
        for (&id, conn) in &mut self.conns {
            if !self.state.is_live(id) {
                continue;
            }
            conn.send_raw(&send);
            if !flush(&mut self.state, self.master.as_ref(), id, conn) {
                gone.push(id);
            }
        }
        if !gone.is_empty() {
            gone.into_iter().for_each(|id| self.gone(id));
            self.report_clients();
        }
    }

    fn write_input(&mut self) {
        let Some(master) = &self.master else { return };
        loop {
            let input = self.state.input();
            let len = input.len();
            if len == 0 {
                break;
            }
            match rustix::io::write(master, input) {
                Ok(n) => self.state.wrote(n),
                Err(Errno::INTR) => {}
                Err(Errno::AGAIN) => break,
                // The process is gone; so is the need for its input.
                Err(_) => self.state.wrote(len),
            }
        }
    }

    /// Ends the session as closing its terminal window would: the PTY goes
    /// away, which hangs up the processes on it.
    fn kill(&mut self) -> Exit {
        if let Some(master) = self.master.take() {
            let _ = self
                .poll
                .registry()
                .deregister(&mut SourceFd(&master.as_raw_fd()));
        }
        if !wait_for(&self.exited, PollFlags::IN, Instant::now() + HANGUP_GRACE) {
            let _ = self.child.kill();
        }
        self.reap()
    }

    /// Collects the exited process and the output it left behind.
    fn reap(&mut self) -> Exit {
        self.read_output(usize::MAX);
        match self.child.wait() {
            Ok(status) => match status.signal() {
                Some(signal) => Exit::Signal(signal),
                None => Exit::Code(status.code().unwrap_or(0)),
            },
            Err(_) => Exit::Code(0),
        }
    }

    /// Tells every connection that the session is over, lets it take what is
    /// still queued for it, and gives it back to the control thread.
    fn farewell(&mut self, exit: Exit) {
        let deadline = Instant::now() + FAREWELL;
        let exited = self.state.exited(exit);
        for mut conn in std::mem::take(&mut self.conns).into_values() {
            conn.send_raw(&exited);
            while let Ok(false) = conn.flush() {
                if !wait_for(conn.stream(), PollFlags::OUT, deadline) {
                    break;
                }
            }
            let _ = self.poll.registry().deregister(conn.stream_mut());
            let dir = self.dir();
            self.tell(Event::Returned { conn, dir });
        }
    }
}

/// Writes what is queued for a connection, and queues the screen for a
/// client which has caught up. Returns whether the connection is still there.
fn flush(state: &mut State, master: Option<&OwnedFd>, id: ConnId, conn: &mut ClientConn) -> bool {
    loop {
        if conn.flush().is_err() {
            return false;
        }
        let Outcome { send, resize, .. } = state.flushed(id, conn.backlog());
        self::resize(master, resize);
        if send.is_empty() {
            return true;
        }
        conn.send_raw(&send);
    }
}

/// Gives the PTY the size of the leader's terminal.
fn resize(master: Option<&OwnedFd>, size: Option<Size>) {
    if let (Some(master), Some(size)) = (master, size) {
        let _ = pty::resize(master, size);
    }
}

/// Blocks until `fd` is ready or the deadline has passed; returns whether it
/// is ready.
fn wait_for(fd: &impl AsFd, flags: PollFlags, deadline: Instant) -> bool {
    loop {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        let Ok(timeout) = left.try_into() else {
            return false;
        };
        match rustix::event::poll(&mut [PollFd::new(fd, flags)], Some(&timeout)) {
            Ok(ready) => return ready > 0,
            Err(Errno::INTR) => {}
            Err(_) => return false,
        }
    }
}
