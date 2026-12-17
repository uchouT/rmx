//! Linux.

use std::io;
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::process::Child;

use rustix::process::{Pid, PidfdFlags};
use rustix::pty::OpenptFlags;

/// A new PTY's master.
pub(crate) fn open_master() -> io::Result<OwnedFd> {
    let flags = OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC;
    Ok(rustix::pty::openpt(flags)?)
}

/// A descriptor which becomes readable when `child` has exited: its pidfd.
pub(crate) fn watch_exit(child: &Child) -> io::Result<OwnedFd> {
    let pid = Pid::from_child(child);
    Ok(rustix::process::pidfd_open(pid, PidfdFlags::empty())?)
}

/// The working directory of process `pid`.
pub(crate) fn cwd(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

/// What a child does before it execs, besides taking its terminal. Nothing:
/// every descriptor is close-on-exec from the moment it is created.
pub(super) fn before_exec() -> impl FnMut() -> io::Result<()> + Send + Sync + 'static {
    || Ok(())
}
