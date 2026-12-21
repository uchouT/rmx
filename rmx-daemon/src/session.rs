//! A session's thread. It owns the PTY, the terminal state and the session
//! connections, and shares none of them. What their packets come to is for
//! [`rmx_core::Session`] to decide.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use mio::net::UnixStream;
use mio::unix::SourceFd;
use mio::{Events, Interest, Poll, Registry, Token, Waker};
use rmx_core::session::{Answer, Outcome, Step};
use rmx_core::{Conn, ConnId};
use rmx_proto::SessionAddr;
use rmx_proto::client::Size;
use rmx_proto::daemon::{self, Exit};
use rmx_vt::Terminal;
use rustix::event::{PollFd, PollFlags};
use rustix::io::Errno;

use crate::pty::{self, Pty};

const WAKE: Token = Token(0);
const MASTER: Token = Token(1);
const CHILD: Token = Token(2);
const FIRST_CLIENT: usize = 3;

const READ_CHUNK: usize = 64 * 1024;
/// How much PTY output is handled before other event sources get a turn.
const READ_BUDGET: usize = 4 * READ_CHUNK;
/// How long a killed session's process gets to exit on the hangup.
const HANGUP_GRACE: Duration = Duration::from_secs(2);
/// How long connections get to take a session's last output.
const FAREWELL: Duration = Duration::from_secs(1);

pub(crate) type ClientConn = Conn<UnixStream>;
type State = rmx_core::Session<Terminal>;

/// What the control thread sends a session.
pub(crate) enum Command {
    /// A session connection of this session from now on, whose terminal has
    /// `size`. `name` is the session's display name.
    Attach {
        conn: ClientConn,
        name: String,
        size: Size,
    },
    /// A control connection whose next packet is a request about this
    /// session. It goes back once the request is answered.
    Visit { conn: ClientConn },
}

/// What a session sends the control thread.
pub(crate) enum Event {
    /// A control connection whose request is answered.
    Returned { conn: ClientConn },
    /// The session is gone. Its session connections are told after this,
    /// so that one which moves on does not find it.
    Exited { group: String, id: u32 },
}

/// How a session reaches the control thread.
pub(crate) type Control = Mailbox<Event>;

/// How the control thread reaches a session.
pub(crate) struct Handle {
    pub mailbox: Mailbox<Command>,
    /// The process of the session's shell.
    pub pid: u32,
    pub thread: JoinHandle<()>,
}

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

/// Starts a session's process, then the thread which runs the session. Once
/// the process runs, the session's end is reported however it comes.
pub(crate) fn spawn(
    addr: SessionAddr<'_>,
    size: Size,
    dir: Option<&Path>,
    env: &[u8],
    control: Control,
) -> io::Result<Handle> {
    let pty = Pty::spawn(addr, size, dir, env)?;
    let pid = pty.child.id();
    // From here on, whatever fails, the session's end is reported.
    let ended = Ended {
        group: addr.group.to_owned(),
        id: addr.id,
        control,
        reported: Cell::new(false),
    };
    let poll = Poll::new()?;
    let (mailbox, commands) = Mailbox::new(poll.registry(), WAKE)?;

    let thread = thread::Builder::new()
        .name(format!("{}:{}", addr.group, addr.id))
        .spawn(
            move || match Session::start(size, pty, poll, &commands, &ended) {
                Ok(mut session) => {
                    let exit = session.run();
                    session.farewell(exit);
                }
                Err(e) => eprintln!("rmx: {}:{}: {e}", ended.group, ended.id),
            },
        )?;
    Ok(Handle {
        mailbox,
        pid,
        thread,
    })
}

/// How a session reaches the control thread, which is told that the session
/// is gone when its thread ends, however it ends, if not before.
struct Ended {
    group: String,
    id: u32,
    control: Control,
    reported: Cell<bool>,
}

impl Ended {
    /// Tells the control thread that the session is gone, once.
    fn report(&self) {
        if !self.reported.replace(true) {
            let (group, id) = (self.group.clone(), self.id);
            let _ = self.control.post(Event::Exited { group, id });
        }
    }
}

impl Drop for Ended {
    fn drop(&mut self) {
        self.report();
    }
}

struct Session<'a> {
    addr: SessionAddr<'a>,
    poll: Poll,
    commands: &'a Receiver<Command>,
    ended: &'a Ended,

    /// `None` once the session was killed.
    master: Option<OwnedFd>,
    child: std::process::Child,
    exited: OwnedFd,
    /// The PTY had more output than one turn's budget.
    more_output: bool,
    /// What the PTY's output is read into.
    chunk: Box<[u8]>,

    state: State,
    conns: BTreeMap<ConnId, ClientConn>,
    /// A request asked for the session to be ended.
    killed: bool,
}

impl<'a> Session<'a> {
    fn start(
        size: Size,
        pty: Pty,
        poll: Poll,
        commands: &'a Receiver<Command>,
        ended: &'a Ended,
    ) -> io::Result<Self> {
        let addr = SessionAddr {
            group: &ended.group,
            id: ended.id,
        };
        let Pty {
            master,
            child,
            exited,
        } = pty;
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
            ended,
            master: Some(master),
            child,
            exited,
            more_output: false,
            chunk: vec![0; READ_CHUNK].into_boxed_slice(),
            state: State::new(addr, terminal, size),
            conns: BTreeMap::new(),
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
                                Command::Attach { conn, name, size } => {
                                    self.attach(conn, &name, size);
                                }
                                Command::Visit { conn } => self.visit(conn),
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

    /// Takes in a session connection.
    fn attach(&mut self, mut conn: ClientConn, name: &str, size: Size) {
        let (id, Outcome { send, resize, .. }) = self.state.join(name, size);
        self.resize(resize);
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
        conn.send_raw(&send);
        self.conns.insert(id, conn);
        // Packets which came behind the attach were read with it, and the
        // poll would not tell of them.
        self.read_client(id);
    }

    /// Answers the request a control connection was handed over for, and
    /// gives the connection back.
    fn visit(&mut self, mut conn: ClientConn) {
        if let Ok(Some(packet)) = conn.raw() {
            let Answer { send, then } = self.state.request(packet);
            self.write_input();
            match then {
                Step::Next => {}
                // Hung up before the answer goes out.
                Step::Kill => {
                    self.hang_up();
                    self.killed = true;
                }
                Step::Tell { conn, send } => self.tell(conn, &send),
            }
            conn.skip();
            conn.send_raw(&send);
        }
        let _ = self.ended.control.post(Event::Returned { conn });
    }

    fn read_client(&mut self, id: ConnId) {
        // Out of the map, so that its packets can be borrowed while the rest
        // of the session changes.
        let Some(mut conn) = self.conns.remove(&id) else {
            return;
        };
        if self.serve(id, &mut conn) && flush(&mut self.state, self.master.as_ref(), id, &mut conn)
        {
            self.conns.insert(id, conn);
        } else {
            self.gone(id);
        }
    }

    /// Carries out what a session connection has sent. Returns whether it is
    /// still there.
    fn serve(&mut self, id: ConnId, conn: &mut ClientConn) -> bool {
        loop {
            loop {
                let packet = match conn.raw() {
                    Ok(Some(packet)) => packet,
                    Ok(None) => break,
                    // Where the next packet starts cannot be relied on.
                    Err(e) => {
                        let _ = conn.send(&daemon::SessionMessage::Error(e.into()));
                        let _ = conn.flush();
                        return false;
                    }
                };
                let Outcome {
                    send,
                    resize,
                    close,
                } = self.state.process(id, packet);
                self.resize(resize);
                if close {
                    conn.send_raw(&send);
                    let _ = conn.flush();
                    return false;
                }
                self.write_input();
                conn.skip();
                conn.send_raw(&send);
            }
            match conn.fill() {
                Ok(0) => return false,
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => return true,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
    }

    /// Sends packets to a session connection.
    fn tell(&mut self, id: ConnId, send: &[u8]) {
        if let Some(conn) = self.conns.get_mut(&id) {
            conn.send_raw(send);
            self.flush_client(id);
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
        }
    }

    /// A session connection hung up, or was closed.
    fn gone(&mut self, id: ConnId) {
        self.conns.remove(&id);
        let resize = self.state.leave(id);
        self.resize(resize);
    }

    fn resize(&self, size: Option<Size>) {
        resize(self.master.as_ref(), size);
    }

    /// Reads up to `budget` bytes of the process's output. The PTY is read
    /// whether or not anyone is attached: the process must never block on it.
    fn read_output(&mut self, budget: usize) {
        // Out of `self` while it is read into, so that the rest of the
        // session can change.
        let mut chunk = std::mem::take(&mut self.chunk);
        // A read often gets no more than the line or two written since the
        // last one. What one turn reads goes out as one packet per chunk, not
        // one per read: each packet costs a wakeup and a write on both sides.
        let mut filled = 0;
        let mut read = 0;
        while read < budget {
            let Some(master) = &self.master else { break };
            match rustix::io::read(master, &mut chunk[filled..]) {
                Ok(n) if n > 0 => {
                    read += n;
                    filled += n;
                    if filled == chunk.len() {
                        self.output(&chunk);
                        filled = 0;
                    }
                }
                Err(Errno::INTR) => {}
                // No more for now, or for good: reading a PTY whose other
                // side is closed fails with EIO.
                _ => {
                    self.more_output = false;
                    break;
                }
            }
        }
        if filled > 0 {
            self.output(&chunk[..filled]);
        }
        self.chunk = chunk;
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
        gone.into_iter().for_each(|id| self.gone(id));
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

    /// Closes the PTY, as closing its terminal window would: the processes on
    /// it are hung up.
    fn hang_up(&mut self) {
        if let Some(master) = self.master.take() {
            let _ = self
                .poll
                .registry()
                .deregister(&mut SourceFd(&master.as_raw_fd()));
        }
    }

    /// Ends the session: hangs up, and waits a moment for the process to
    /// exit before it is killed.
    fn kill(&mut self) -> Exit {
        self.hang_up();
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

    /// Tells every session connection that the session is over, lets it take
    /// what is still queued for it, and closes it. Requests which came too
    /// late are answered as for a session which is gone.
    fn farewell(&mut self, exit: Exit) {
        // The control thread hears it first: a client which moves on once
        // told must not be handed back to this session.
        self.ended.report();
        let deadline = Instant::now() + FAREWELL;
        let exited = self.state.exited(exit);
        for mut conn in std::mem::take(&mut self.conns).into_values() {
            conn.send_raw(&exited);
            while let Ok(false) = conn.flush() {
                if !wait_for(conn.stream(), PollFlags::OUT, deadline) {
                    break;
                }
            }
        }
        // Until the control thread lets go of the mailbox, which it does once
        // it has heard.
        while let Ok(command) = self.commands.recv() {
            let mut conn = match command {
                Command::Attach { conn, .. } => conn,
                Command::Visit { mut conn } => {
                    conn.skip();
                    conn
                }
            };
            let gone = daemon::ControlMessage::Error(daemon::Error::NoSession);
            let _ = conn.send(&gone);
            let _ = self.ended.control.post(Event::Returned { conn });
        }
    }
}

/// Writes what is queued for a connection, and queues the screen for one
/// which has caught up. Returns whether the connection is still there.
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
