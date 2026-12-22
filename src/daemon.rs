//! Reaching the daemon, and starting it.

use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rmx_core::Conn;
use rmx_proto::client::ControlMessage;
use rmx_proto::daemon;

pub type DaemonConn = Conn<UnixStream>;

/// Connects to the daemon; `None` if none is running.
pub fn connect() -> Result<Option<DaemonConn>> {
    match UnixStream::connect(rmx_daemon::socket_path()?) {
        Ok(stream) => Ok(Some(Conn::new(stream))),
        // No socket, or one left behind by a daemon which was killed.
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
            Ok(None)
        }
        Err(e) => Err(e).context("connecting to the daemon"),
    }
}

/// Connects to the daemon, starting one if none is running.
pub fn connect_or_start() -> Result<DaemonConn> {
    if let Some(conn) = connect()? {
        return Ok(conn);
    }
    start().context("starting the daemon")?;
    // The daemon may be one which another client started at the same moment
    // and which is not listening quite yet.
    for _ in 0..50 {
        if let Some(conn) = connect()? {
            return Ok(conn);
        }
        thread::sleep(Duration::from_millis(20));
    }
    bail!("the daemon did not come up; see {}", log_path().display());
}

/// Sends what is queued and waits for the daemon's next answer.
pub fn reply(conn: &mut DaemonConn) -> Result<daemon::ControlMessage<'_>> {
    conn.flush()?;
    while conn.raw()?.is_none() {
        if conn.fill()? == 0 {
            bail!("the daemon closed the connection");
        }
    }
    conn.recv()?.context("the daemon sent nothing")
}

/// Sends the requests in one go, and fails with the first which did not
/// work.
pub fn request(requests: &[ControlMessage<'_>]) -> Result<()> {
    let Some(mut conn) = connect()? else {
        bail!("no sessions")
    };
    for request in requests {
        conn.send(request)?;
    }
    requests.iter().try_for_each(|_| check(&mut conn))
}

/// Waits for the answer to a packet which says no more than whether it
/// worked, and fails if it did not.
fn check(conn: &mut DaemonConn) -> Result<()> {
    match reply(conn)? {
        daemon::ControlMessage::Ok => Ok(()),
        daemon::ControlMessage::Error(error) => Err(error.into()),
        reply => bail!("unexpected reply {reply:?}"),
    }
}

/// Starts a daemon and waits until it accepts connections, or has given up
/// because there is one already.
fn start() -> Result<()> {
    let (mut ready, listening) = std::io::pipe()?;
    let log = File::options().append(true).create(true).open(log_path());

    // Dropped with the statement, and with it this process's copy of the
    // pipe's write end; reading below would never end otherwise.
    Command::new(std::env::current_exe()?)
        .args(["daemon", "--detach"])
        .stdin(Stdio::null())
        .stdout(listening)
        .stderr(log.map_or_else(|_| Stdio::null(), Stdio::from))
        .status()?;

    // The daemon closes its end once it listens, or by exiting.
    ready.read_to_end(&mut Vec::new())?;
    Ok(())
}

/// `rmx daemon --detach`: starts the daemon as a process of its own and
/// returns. With its parent gone, the daemon belongs to nobody who would
/// have to wait for it.
pub fn detach() -> Result<()> {
    Command::new(std::env::current_exe()?)
        .arg("daemon")
        .spawn()?;
    Ok(())
}

fn log_path() -> PathBuf {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute());
    let home = || PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state");
    let dir = state.unwrap_or_else(home).join("rmx");
    let _ = fs::create_dir_all(&dir);
    dir.join("daemon.log")
}
