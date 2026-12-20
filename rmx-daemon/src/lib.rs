//! The rmx daemon: a control thread which owns the registry and accepts
//! control connections, and one thread per session which owns that session's
//! PTY, terminal state and session connections.
//!
//! Linked into the `rmx` binary and entered through `rmx daemon`, so a client
//! always starts a daemon of its own version.

#![deny(unsafe_code)]

mod control;
mod pty;
mod session;
#[allow(unsafe_code)]
mod sys;

use std::fs::{self, DirBuilder, File};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::PathBuf;

use mio::net::UnixListener;
use rustix::fs::FlockOperation;

/// Where clients reach the daemon.
pub fn socket_path() -> io::Result<PathBuf> {
    Ok(runtime_dir()?.join("rmx.sock"))
}

/// Runs the daemon until its last session ends. Returns at once if another
/// daemon is already running.
///
/// Once clients can connect, stdout is closed and replaced by `/dev/null`:
/// whoever started the daemon waits on a pipe for exactly that.
pub fn run() -> io::Result<()> {
    let dir = runtime_dir()?;
    // Leaves the terminal the daemon was started from; fails if it was
    // started as a process group leader, by hand, which is fine.
    let _ = rustix::process::setsid();
    std::env::set_current_dir("/")?;

    // Held for as long as the daemon lives, it makes the daemon the only one
    // and the socket file its own.
    let lock = File::options()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(dir.join("rmx.lock"))?;
    if rustix::fs::flock(&lock, FlockOperation::NonBlockingLockExclusive).is_err() {
        return Ok(());
    }
    let socket = dir.join("rmx.sock");
    let _ = fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket)?;

    rustix::stdio::dup2_stdout(File::options().write(true).open("/dev/null")?)?;

    let result = control::run(listener);
    let _ = fs::remove_file(&socket);
    result
}

/// A directory only the user can enter.
fn runtime_dir() -> io::Result<PathBuf> {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|dir| !dir.is_empty()) {
        return Ok(dir.into());
    }
    // Anyone can create files in /tmp, so the directory has to be checked to
    // be ours and ours alone.
    let uid = rustix::process::getuid().as_raw();
    let dir = PathBuf::from(format!("/tmp/rmx-{uid}"));
    match DirBuilder::new().mode(0o700).create(&dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    let meta = fs::symlink_metadata(&dir)?;
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Err(io::Error::other(format!(
            "{} is not a private directory",
            dir.display()
        )));
    }
    Ok(dir)
}
