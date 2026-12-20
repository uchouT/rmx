//! The attached client: the terminal on one side, a session on the other,
//! bytes passed through unchanged in both directions. What the daemon's
//! packets come to is for [`rmx_core::Client`] to decide; which keys ask for
//! what is decided here.

use std::io::ErrorKind;
use std::os::fd::AsRawFd;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use mio::unix::SourceFd;
use mio::{Events, Interest, Poll, Token};
use rmx_core::client::{Link, Move, Outcome, Step};
use rmx_proto::client::ControlMessage;
use rmx_proto::daemon::{self, Exit};
use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGWINCH};
use signal_hook_mio::v1_0::Signals;

use crate::daemon::DaemonConn;
use crate::popup;
use crate::prefix::{Event, Prefix};
use crate::target::{Session, Target};
use crate::tty::Tty;

const STDIN: Token = Token(0);
const SESSION: Token = Token(1);
const PENDING: Token = Token(2);
const SIGNALS: Token = Token(3);
const BOTH: Interest = Interest::READABLE.add(Interest::WRITABLE);

/// The variables which describe where the client runs rather than where the
/// daemon does: a new session gets the client's.
const CLIENT_ENV: [&str; 10] = [
    "TERM",
    "DISPLAY",
    "XAUTHORITY",
    "WINDOWID",
    "SSH_AUTH_SOCK",
    "SSH_AGENT_PID",
    "SSH_CONNECTION",
    "KITTY_LISTEN_ON",
    "KITTY_PID",
    "KITTY_WINDOW_ID",
];

/// How many reads of session output are handled before the keyboard gets a
/// turn.
const OUTPUT_BUDGET: usize = 16;

/// `rmx attach`: attaches the terminal to `target` and stays attached, through
/// any number of switches, until the user detaches or the sessions end.
///
/// The terminal of a popup or a session is a client's already: that client
/// switches instead.
pub fn run(target: Target) -> Result<()> {
    if popup::inside() {
        return popup::request_switch(&target);
    }
    if let Ok(current) = std::env::var("RMX_SESSION") {
        return switch(&current.parse()?, &target);
    }
    let mut attached = Attached::new(&target)?;
    let end = attached.run();
    let current = attached.client.current().map(Target::from);
    // Gives the terminal back before anything is printed on it.
    drop(attached);

    let shown = current.clone().unwrap_or_else(|| target.clone());
    match end? {
        End::Detached => println!("[detached from {shown}]"),
        End::Exited(Exit::Code(0)) => println!("[{shown} exited]"),
        End::Exited(Exit::Code(code)) => println!("[{shown} exited with status {code}]"),
        End::Exited(Exit::Signal(signal)) => println!("[{shown} was killed by signal {signal}]"),
        End::Failed(error) => {
            let context = match current {
                Some(current) => format!("attached to {current}"),
                None => format!("attaching to {target}"),
            };
            return Err(error).context(context);
        }
    }
    Ok(())
}

/// Has the terminal which leads `current` switch to `target`.
fn switch(current: &Target, target: &Target) -> Result<()> {
    let addr = current.addr()?;
    let place = target.place();
    crate::request(&[ControlMessage::Switch { addr, place }])
}

/// How being attached ends.
enum End {
    Detached,
    /// The current session ended, and there was no other to go to.
    Exited(Exit),
    /// The daemon refused to attach the terminal, or hung up on it.
    Failed(daemon::Error),
}

/// What is left to do after a packet, once its bytes are dropped.
enum Then {
    Next,
    Connect,
    Attached,
    Abandon,
    End(End),
}

/// A terminal attached through one session connection at a time. Moving it
/// to another session takes a second connection, which replaces the first
/// once it is attached.
struct Attached {
    tty: Tty,
    poll: Poll,
    signals: Signals,
    prefix: Prefix,
    session: Option<DaemonConn>,
    pending: Option<DaemonConn>,
    client: rmx_core::Client,
}

impl Attached {
    /// Connects to the daemon and attaches to `target`.
    fn new(target: &Target) -> Result<Self> {
        // First, because it is what tells a terminal from anything else.
        let tty = Tty::raw()?;
        let poll = Poll::new()?;
        // INT and QUIT are listed to be survived: a popup shares the
        // terminal, and ctrl-c typed into it is not meant for the client.
        let mut signals = Signals::new([SIGWINCH, SIGTERM, SIGHUP, SIGINT, SIGQUIT])?;
        poll.registry()
            .register(&mut signals, SIGNALS, Interest::READABLE)?;
        poll.registry()
            .register(&mut SourceFd(&0), STDIN, Interest::READABLE)?;

        // An existing session implies a running daemon; anything else may be
        // what starts one.
        let conn = match target.session {
            Session::Id(_) => crate::daemon::connect()?.context("no sessions")?,
            _ => crate::daemon::connect_or_start()?,
        };
        let mut client = rmx_core::Client::new(tty.size()?, client_env());
        // A session the first attach starts is where the client was started;
        // one started later is where the session left for it is.
        let dir = std::env::current_dir()
            .ok()
            .and_then(|dir| dir.into_os_string().into_string().ok());
        let send = client
            .attach(target.place(), dir.as_deref())
            .unwrap_or_default();

        let mut attached = Self {
            tty,
            poll,
            signals,
            prefix: Prefix::default(),
            session: None,
            pending: None,
            client,
        };
        attached.add_pending(conn, &send)?;
        Ok(attached)
    }

    fn run(&mut self) -> Result<End> {
        let end = self.pass();
        self.tty.reset()?;
        end
    }

    /// Passes bytes between the terminal and the daemon until being attached
    /// ends.
    fn pass(&mut self) -> Result<End> {
        let mut events = Events::with_capacity(8);
        let mut typed = vec![0; 64 * 1024];
        let (mut more_session, mut more_pending) = (false, false);
        loop {
            if more_pending {
                if let Received::End(end) = self.receive(Link::Pending)? {
                    return Ok(end);
                }
                more_pending = false;
                // It may be the session connection now, with output behind
                // its answer.
                more_session = true;
            }
            if more_session {
                match self.receive(Link::Session)? {
                    Received::End(end) => return Ok(end),
                    Received::All => more_session = false,
                    Received::Some => {}
                }
            }
            if let Some(end) = self.flush()? {
                return Ok(end);
            }

            match self
                .poll
                .poll(&mut events, more_session.then_some(Duration::ZERO))
            {
                Err(e) if e.kind() != ErrorKind::Interrupted => return Err(e.into()),
                _ => {}
            }
            for event in &events {
                match event.token() {
                    SESSION => more_session |= event.is_readable(),
                    PENDING => more_pending |= event.is_readable(),
                    STDIN => {
                        // A terminal hands over all it has in one read of
                        // this size, so there is nothing left to wait for an
                        // event which would not come.
                        let read = self.tty.read(&mut typed)?;
                        if read == 0 {
                            return Ok(End::Detached);
                        }
                        if let Some(end) = self.typed(&typed[..read])? {
                            return Ok(end);
                        }
                    }
                    SIGNALS => {
                        for signal in self.signals.pending() {
                            match signal {
                                SIGWINCH => self.resized()?,
                                SIGINT | SIGQUIT => {}
                                _ => return Ok(End::Detached),
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// Takes what the daemon sent on connection `link`.
    fn receive(&mut self, link: Link) -> Result<Received> {
        let budget = match link {
            Link::Session => OUTPUT_BUDGET,
            Link::Pending => usize::MAX,
        };
        for _ in 0..budget {
            loop {
                // Not through `conn`: the client is borrowed alongside.
                let conn = match link {
                    Link::Session => self.session.as_mut(),
                    Link::Pending => self.pending.as_mut(),
                };
                let Some(conn) = conn else {
                    return Ok(Received::All);
                };
                let packet = match conn.raw() {
                    Ok(Some(packet)) => packet,
                    Ok(None) => break,
                    Err(e) => return Err(e).context("reading from the daemon"),
                };
                let Outcome { send, then } = self.client.process(link, packet);
                let then = match then {
                    Step::Show(bytes) => {
                        self.tty.write(bytes)?;
                        Then::Next
                    }
                    step => then_of(step)?,
                };
                conn.skip();
                if let Some(end) = self.act(link, &send, then)? {
                    return Ok(Received::End(end));
                }
            }
            let Some(conn) = self.conn(link) else {
                return Ok(Received::All);
            };
            match conn.fill() {
                Ok(0) => {}
                Ok(_) => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(Received::All),
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => {}
            }
            return match self.hung_up(link)? {
                Some(end) => Ok(Received::End(end)),
                None => Ok(Received::All),
            };
        }
        Ok(Received::Some)
    }

    /// Carries out what a packet on `link`, or a hang-up, came to.
    fn act(&mut self, link: Link, send: &[u8], then: Then) -> Result<Option<End>> {
        match then {
            Then::Next => {
                if let Some(conn) = self.conn(link) {
                    conn.send_raw(send);
                }
            }
            Then::Connect => return self.connect(send),
            Then::Attached => {
                let Some(mut conn) = self.pending.take() else {
                    return Ok(None);
                };
                conn.send_raw(send);
                let fd = conn.stream().as_raw_fd();
                self.poll
                    .registry()
                    .reregister(&mut SourceFd(&fd), SESSION, BOTH)?;
                // Dropping the old one closes it.
                self.session = Some(conn);
                self.tty.reset()?;
            }
            Then::Abandon => {
                self.pending = None;
                if let Some(session) = &mut self.session {
                    session.send_raw(send);
                }
            }
            Then::End(end) => return Ok(Some(end)),
        }
        Ok(None)
    }

    /// Makes the pending connection, and sends `send` on it.
    fn connect(&mut self, send: &[u8]) -> Result<Option<End>> {
        match crate::daemon::connect()? {
            Some(conn) => {
                self.add_pending(conn, send)?;
                Ok(None)
            }
            None => self.hung_up(Link::Pending),
        }
    }

    fn add_pending(&mut self, mut conn: DaemonConn, send: &[u8]) -> Result<()> {
        conn.stream().set_nonblocking(true)?;
        let fd = conn.stream().as_raw_fd();
        self.poll
            .registry()
            .register(&mut SourceFd(&fd), PENDING, BOTH)?;
        conn.send_raw(send);
        self.pending = Some(conn);
        Ok(())
    }

    /// The daemon closed connection `link`, or it could not be made.
    fn hung_up(&mut self, link: Link) -> Result<Option<End>> {
        match link {
            Link::Session => self.session = None,
            Link::Pending => self.pending = None,
        }
        let Outcome { send, then } = self.client.hung_up(link);
        let then = then_of(then)?;
        self.act(link, &send, then)
    }

    /// Writes what is queued on both connections.
    fn flush(&mut self) -> Result<Option<End>> {
        for link in [Link::Session, Link::Pending] {
            let failed = self.conn(link).is_some_and(|conn| conn.flush().is_err());
            if failed && let Some(end) = self.hung_up(link)? {
                return Ok(Some(end));
            }
        }
        Ok(None)
    }

    fn conn(&mut self, link: Link) -> Option<&mut DaemonConn> {
        match link {
            Link::Session => self.session.as_mut(),
            Link::Pending => self.pending.as_mut(),
        }
    }

    /// Takes what the user typed: input for the session, and commands.
    fn typed(&mut self, mut typed: &[u8]) -> Result<Option<End>> {
        while let Some(event) = self.prefix.next(&mut typed) {
            match event {
                Event::Forward(bytes) => {
                    let send = self.client.input(bytes);
                    self.queue(&send);
                }
                Event::Command(key) => {
                    if let Some(end) = self.command(key)? {
                        return Ok(Some(end));
                    }
                }
            }
        }
        Ok(None)
    }

    /// The key pressed after the prefix.
    fn command(&mut self, key: u8) -> Result<Option<End>> {
        let to = match key {
            b'd' => return Ok(Some(End::Detached)),
            b's' => return self.popup(),
            b'c' => Move::NewSession,
            b'h' => Move::PreviousSession,
            b'l' => Move::NextSession,
            b'j' => Move::NextGroup,
            b'k' => Move::PreviousGroup,
            _ => return Ok(None),
        };
        match self.client.step(to) {
            Some(send) => self.connect(&send),
            None => Ok(None),
        }
    }

    /// Lends the terminal to `$RMX_POPUP`, and attaches to the session it
    /// picks. Without one, the key does nothing.
    fn popup(&mut self) -> Result<Option<End>> {
        let Ok(command) = std::env::var("RMX_POPUP") else {
            return Ok(None);
        };
        let Some(current) = self.client.current().map(Target::from) else {
            return Ok(None);
        };
        let send = self.client.pause();
        self.queue(&send);
        if let Some(end) = self.flush()? {
            return Ok(Some(end));
        }
        let picked = popup::run(&mut self.tty, &command, &current)?;
        // Signals the popup was sent arrived here as well. Only a resize is
        // the client's business.
        for signal in self.signals.pending() {
            if signal == SIGWINCH {
                self.resized()?;
            }
        }
        let picked = picked.filter(|target| *target != current);
        match picked.and_then(|target| self.client.attach(target.place(), None)) {
            // The session's output flows again once that is settled.
            Some(send) => self.connect(&send),
            None => {
                let send = self.client.resume(self.tty.size()?);
                self.queue(&send);
                Ok(None)
            }
        }
    }

    fn resized(&mut self) -> Result<()> {
        let send = self.client.resize(self.tty.size()?);
        self.queue(&send);
        Ok(())
    }

    /// Queues packets on the session connection, if there is one.
    fn queue(&mut self, send: &[u8]) {
        if let Some(session) = &mut self.session {
            session.send_raw(send);
        }
    }
}

/// What is left of a step once the packet it came from is dropped.
fn then_of(step: Step<'_>) -> Result<Then> {
    Ok(match step {
        // Written before.
        Step::Next | Step::Show(_) => Then::Next,
        Step::Connect => Then::Connect,
        Step::Attached => Then::Attached,
        Step::Abandon => Then::Abandon,
        Step::Exited(exit) => Then::End(End::Exited(exit)),
        Step::Failed(error) => Then::End(End::Failed(error)),
        Step::Lost => bail!("the daemon closed the connection"),
        Step::Invalid => bail!("the daemon sent a packet which makes no sense here"),
    })
}

enum Received {
    End(End),
    /// Everything the daemon has sent so far.
    All,
    /// Not everything yet.
    Some,
}

/// The client's values of [`CLIENT_ENV`], as `KEY=VALUE` entries each
/// followed by a 0 byte.
fn client_env() -> Vec<u8> {
    let mut env = Vec::new();
    for key in CLIENT_ENV {
        if let Some(value) = std::env::var_os(key) {
            env.extend_from_slice(format!("{key}=").as_bytes());
            env.extend_from_slice(value.as_encoded_bytes());
            env.push(0);
        }
    }
    env
}
