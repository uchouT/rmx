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
use rmx_core::client::{Move, Outcome, Step};
use rmx_proto::client;
use rmx_proto::server::{self, Exit};
use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGWINCH};
use signal_hook_mio::v1_0::Signals;

use crate::daemon::{self, DaemonConn};
use crate::popup;
use crate::prefix::{Event, Prefix};
use crate::target::{Session, Target};
use crate::tty::Tty;

const STDIN: Token = Token(0);
const DAEMON: Token = Token(1);
const SIGNALS: Token = Token(2);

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
                Some(current) => format!("switching from {current}"),
                None => format!("attaching to {target}"),
            };
            return Err(error).context(context);
        }
    }
    Ok(())
}

/// Has the client which leads `current` switch to `target`.
fn switch(current: &Target, target: &Target) -> Result<()> {
    let mut conn = daemon::connect()?.context("no sessions")?;
    conn.send(&current.open()?)?;
    conn.send(&client::Message::Switch(target.place()))?;
    daemon::check(&mut conn)?;
    daemon::check(&mut conn)
}

/// How being attached ends.
enum End {
    Detached,
    /// The current session ended.
    Exited(Exit),
    /// The daemon refused an open, which left the client without a session.
    Failed(server::Error),
}

/// One connection to the daemon, whichever sessions it moves through.
struct Attached {
    tty: Tty,
    poll: Poll,
    signals: Signals,
    prefix: Prefix,
    conn: DaemonConn,
    client: rmx_core::Client,
}

impl Attached {
    /// Connects to the daemon and opens `target`.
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
        let mut conn = match target.session {
            Session::Id(_) => daemon::connect()?.context("no sessions")?,
            _ => daemon::connect_or_start()?,
        };
        conn.stream().set_nonblocking(true)?;
        let both = Interest::READABLE | Interest::WRITABLE;
        let fd = conn.stream().as_raw_fd();
        poll.registry().register(&mut SourceFd(&fd), DAEMON, both)?;

        let mut client = rmx_core::Client::new(tty.size()?, client_env());
        // A session the first open starts is where the client was started;
        // one started later is where the session left for it is.
        let dir = std::env::current_dir()
            .ok()
            .and_then(|dir| dir.into_os_string().into_string().ok())
            .unwrap_or_default();
        conn.send_raw(&client.open(target.place(), &dir));

        Ok(Self {
            tty,
            poll,
            signals,
            prefix: Prefix::default(),
            conn,
            client,
        })
    }

    fn run(&mut self) -> Result<End> {
        // A daemon which hangs up after the session ended went with it.
        let end = self.pass();
        let end = end.or_else(|e| self.client.exited().map(End::Exited).ok_or(e));
        self.tty.reset()?;
        end
    }

    /// Passes bytes between the terminal and the daemon until being attached
    /// ends.
    fn pass(&mut self) -> Result<End> {
        let mut events = Events::with_capacity(8);
        let mut typed = vec![0; 64 * 1024];
        let mut more_output = false;
        loop {
            if more_output {
                match self.receive()? {
                    Received::End(end) => return Ok(end),
                    Received::All => more_output = false,
                    Received::Some => {}
                }
            }
            self.conn.flush()?;

            match self
                .poll
                .poll(&mut events, more_output.then_some(Duration::ZERO))
            {
                Err(e) if e.kind() != ErrorKind::Interrupted => return Err(e.into()),
                _ => {}
            }
            for event in &events {
                match event.token() {
                    DAEMON => more_output |= event.is_readable(),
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
                                SIGWINCH => {
                                    let send = self.client.resize(self.tty.size()?);
                                    self.conn.send_raw(&send);
                                }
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

    /// Takes what the daemon sent.
    fn receive(&mut self) -> Result<Received> {
        for _ in 0..OUTPUT_BUDGET {
            loop {
                let packet = match self.conn.raw() {
                    Ok(Some(packet)) => packet,
                    Ok(None) => break,
                    Err(e) => return Err(e).context("reading from the daemon"),
                };
                let Outcome { send, then } = self.client.process(packet);
                match then {
                    Step::Next => {}
                    Step::Show(bytes) => self.tty.write(bytes)?,
                    Step::Opened => self.tty.reset()?,
                    Step::Exited(exit) => return Ok(Received::End(End::Exited(exit))),
                    Step::Failed(error) => return Ok(Received::End(End::Failed(error))),
                    Step::Invalid => bail!("the daemon sent a packet which makes no sense here"),
                }
                self.conn.skip();
                self.conn.send_raw(&send);
            }
            match self.conn.fill() {
                Ok(0) => bail!("the daemon closed the connection"),
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(Received::All),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e).context("reading from the daemon"),
            }
        }
        Ok(Received::Some)
    }

    /// Takes what the user typed: input for the session, and commands.
    fn typed(&mut self, mut typed: &[u8]) -> Result<Option<End>> {
        while let Some(event) = self.prefix.next(&mut typed) {
            match event {
                Event::Forward(bytes) => {
                    let send = self.client.input(bytes);
                    self.conn.send_raw(&send);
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
            b's' => return self.popup().map(|()| None),
            b'c' => Move::NewSession,
            b'h' => Move::PreviousSession,
            b'l' => Move::NextSession,
            b'j' => Move::NextGroup,
            b'k' => Move::PreviousGroup,
            _ => return Ok(None),
        };
        let send = self.client.step(to);
        self.conn.send_raw(&send);
        Ok(None)
    }

    /// Lends the terminal to a popup, and opens the session it picks.
    fn popup(&mut self) -> Result<()> {
        let Some(current) = self.client.current().map(Target::from) else {
            return Ok(());
        };
        let send = self.client.pause();
        self.conn.send_raw(&send);
        self.conn.flush()?;
        let picked = popup::run(&mut self.tty, &current)?;
        // Signals the popup was sent arrived here as well. Only a resize is
        // the client's business.
        for signal in self.signals.pending() {
            if signal == SIGWINCH {
                let send = self.client.resize(self.tty.size()?);
                self.conn.send_raw(&send);
            }
        }
        let send = match picked {
            Some(target) if target != current => self.client.open(target.place(), ""),
            _ => self.client.resume(self.tty.size()?),
        };
        self.conn.send_raw(&send);
        Ok(())
    }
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
