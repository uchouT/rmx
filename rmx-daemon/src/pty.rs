//! Starting a session's process on a new PTY.

use std::ffi::OsStr;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use rmx_proto::SessionAddr;
use rmx_proto::client::Size;
use rustix::fs::{Mode, OFlags};
use rustix::process::{Pid, PidfdFlags};
use rustix::pty::OpenptFlags;
use rustix::termios::Winsize;

pub(crate) struct Pty {
    pub master: OwnedFd,
    pub child: Child,
    /// Becomes readable when `child` has exited.
    pub exited: OwnedFd,
}

impl Pty {
    /// Starts the user's login shell on a new PTY of the given size, in `dir`
    /// if that is a directory and in the user's home otherwise. `env` is
    /// `KEY=VALUE` entries, each followed by a NUL, added to the daemon's
    /// environment.
    pub fn spawn(
        addr: SessionAddr<'_>,
        size: Size,
        dir: Option<&Path>,
        env: &[u8],
    ) -> io::Result<Self> {
        let flags = OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC;
        let master = rustix::pty::openpt(flags)?;
        rustix::pty::grantpt(&master)?;
        rustix::pty::unlockpt(&master)?;
        let name = rustix::pty::ptsname(&master, Vec::new())?;
        let slave = rustix::fs::open(
            name,
            OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;

        resize(&master, size)?;
        rustix::fs::fcntl_setfl(&master, OFlags::RDWR | OFlags::NONBLOCK)?;

        let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into());
        let mut login_name = OsStr::new("-").to_owned();
        login_name.push(Path::new(&shell).file_name().unwrap_or(shell.as_os_str()));

        let mut command = Command::new(&shell);
        command
            // The leading dash is how a shell is told to be a login shell.
            .arg0(login_name)
            .env("RMX_SESSION", format!("{}:{}", addr.group, addr.id))
            .env_remove("RMX_RESULT_FD")
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave));
        let home = || std::env::var_os("HOME").map(PathBuf::from);
        if let Some(dir) = dir
            .filter(|dir| dir.is_dir())
            .map(Path::to_owned)
            .or_else(home)
        {
            command.current_dir(dir);
        }
        let mut term = std::env::var_os("TERM");
        for entry in env.split(|&b| b == 0) {
            if let Some(eq) = entry.iter().position(|&b| b == b'=') {
                let (key, value) = (&entry[..eq], OsStr::from_bytes(&entry[eq + 1..]));
                if key == b"TERM" {
                    term = Some(value.to_owned());
                }
                command.env(OsStr::from_bytes(key), value);
            }
        }
        // What is on the other end is a terminal which knows colors and
        // cursor movement, whatever the daemon was started from.
        if term.is_none_or(|term| term.is_empty() || term == "dumb") {
            command.env("TERM", "xterm-256color");
        }
        // `command` holds the daemon's last copies of the slave. They have to
        // go once the child runs, or the master would never see a hangup.
        let child = sys::spawn_on_terminal(command)?;

        let pid = Pid::from_child(&child);
        let exited = rustix::process::pidfd_open(pid, PidfdFlags::empty())?;
        Ok(Self {
            master,
            child,
            exited,
        })
    }
}

pub(crate) fn resize(master: &OwnedFd, size: Size) -> io::Result<()> {
    let winsize = Winsize {
        ws_col: size.cols,
        ws_row: size.rows,
        ws_xpixel: size.xpixel,
        ws_ypixel: size.ypixel,
    };
    Ok(rustix::termios::tcsetwinsize(master, winsize)?)
}

/// The one thing which cannot be done without `unsafe`: running code in the
/// child between `fork` and `exec`.
#[allow(unsafe_code)]
mod sys {
    use std::io;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};

    /// Spawns `command` as the leader of a new kernel session whose
    /// controlling terminal is the command's stdin.
    pub(super) fn spawn_on_terminal(mut command: Command) -> io::Result<Child> {
        // SAFETY: the closure runs in the forked child of a multithreaded
        // process, where only async-signal-safe functions may be called. It
        // makes two system calls, `setsid` and `ioctl`, and nothing else: no
        // allocation, no locks.
        unsafe {
            command.pre_exec(|| {
                rustix::process::setsid()?;
                rustix::process::ioctl_tiocsctty(rustix::stdio::stdin())?;
                Ok(())
            });
        }
        command.spawn()
    }
}
