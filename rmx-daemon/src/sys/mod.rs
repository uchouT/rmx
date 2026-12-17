//! What differs between the systems rmx runs on, and the code which cannot
//! do without `unsafe`. rmx runs on Linux and macOS.

use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod os;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod os;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
compile_error!("rmx runs on Linux and macOS");

pub(crate) use os::{cwd, open_master, watch_exit};

/// Spawns `command` as the leader of a new kernel session whose controlling
/// terminal is the command's stdin.
pub(crate) fn spawn_on_terminal(mut command: Command) -> io::Result<Child> {
    let mut before_exec = os::before_exec();
    // SAFETY: the closure runs in the forked child of a multithreaded
    // process, where only async-signal-safe functions may be called. It
    // makes system calls and nothing else: no allocation, no locks.
    unsafe {
        command.pre_exec(move || {
            rustix::process::setsid()?;
            rustix::process::ioctl_tiocsctty(rustix::stdio::stdin())?;
            before_exec()
        });
    }
    command.spawn()
}
