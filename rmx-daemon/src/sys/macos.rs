//! macOS.

use std::ffi::{OsString, c_int};
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::process::Child;
use std::ptr;
use std::time::Duration;

use rustix::event::kqueue::{Event, EventFilter, EventFlags, ProcessEvents};
use rustix::event::kqueue::{UserDefinedFlags, UserFlags};
use rustix::io::{Errno, FdFlags};
use rustix::process::{Pid, Resource};
use rustix::pty::OpenptFlags;

/// More descriptors than macOS lets a process have, for a limit of
/// "unlimited".
const MAX_FDS: u64 = 1 << 20;

/// A new PTY's master.
///
/// `posix_openpt` cannot make it close-on-exec at once; a child which
/// another thread forks in between does not keep it, see [`before_exec`].
pub(crate) fn open_master() -> io::Result<OwnedFd> {
    let master = rustix::pty::openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
    rustix::io::fcntl_setfd(&master, FdFlags::CLOEXEC)?;
    Ok(master)
}

/// A descriptor which becomes readable when `child` has exited: a kqueue
/// which watches for that.
pub(crate) fn watch_exit(child: &Child) -> io::Result<OwnedFd> {
    let queue = rustix::event::kqueue::kqueue()?;
    let pid = Pid::from_child(child);
    let exit = EventFilter::Proc {
        pid,
        flags: ProcessEvents::EXIT,
    };
    match kevent(&queue, Event::new(exit, EventFlags::ADD, ptr::null_mut())) {
        Ok(()) => Ok(queue),
        // It has exited already, before it could be watched. An event which
        // has happened stands for the exit.
        Err(Errno::SRCH) => {
            let happened = EventFilter::User {
                ident: 0,
                flags: UserFlags::TRIGGER,
                user_flags: UserDefinedFlags::new(0),
            };
            kevent(
                &queue,
                Event::new(happened, EventFlags::ADD, ptr::null_mut()),
            )?;
            Ok(queue)
        }
        Err(e) => Err(e.into()),
    }
}

/// Adds `event` to `queue`.
fn kevent(queue: &OwnedFd, event: Event) -> rustix::io::Result<()> {
    let none: &mut [Event] = &mut [];
    // SAFETY: the events this module adds refer to a process or to nothing,
    // never to a descriptor which could be closed before the queue is.
    unsafe { rustix::event::kqueue::kevent(queue, &[event], none, Some(Duration::ZERO)) }?;
    Ok(())
}

/// The working directory of process `pid`.
pub(crate) fn cwd(pid: u32) -> Option<PathBuf> {
    let pid = c_int::try_from(pid).ok()?;
    let mut info = MaybeUninit::<libc::proc_vnodepathinfo>::uninit();
    let size = c_int::try_from(size_of::<libc::proc_vnodepathinfo>()).ok()?;
    // SAFETY: `proc_pidinfo` writes at most `size` bytes to `info`, which
    // has room for them.
    let written = unsafe {
        let flavor = libc::PROC_PIDVNODEPATHINFO;
        libc::proc_pidinfo(pid, flavor, 0, info.as_mut_ptr().cast(), size)
    };
    if written != size {
        return None;
    }
    // SAFETY: `proc_pidinfo` wrote all of it.
    let info = unsafe { info.assume_init() };
    let path = info.pvi_cdir.vip_path.as_flattened().iter();
    let path = path.map(|c| c.cast_unsigned()).take_while(|&b| b != 0);
    Some(OsString::from_vec(path.collect()).into())
}

/// What a child does before it execs, besides taking its terminal.
///
/// macOS has no way to create a socket, a pipe or a PTY close-on-exec at
/// once: std, mio and `posix_openpt` all create the descriptor and then mark
/// it. One which another of the daemon's threads was creating at the moment
/// of the fork comes along into the child unmarked, and would stay open in
/// the session's process: a client's socket, or another session's PTY. So
/// the child marks every descriptor past stderr itself. std's own, by which
/// it learns of a failed exec, is close-on-exec already.
pub(super) fn before_exec() -> impl FnMut() -> io::Result<()> + Send + Sync + 'static {
    // Taken before the fork; a descriptor's number is below the limit.
    let limit = rustix::process::getrlimit(Resource::Nofile).current;
    let limit = limit.map_or(MAX_FDS, |limit| limit.min(MAX_FDS));
    let limit = c_int::try_from(limit).unwrap_or(c_int::MAX);
    move || {
        for fd in 3..limit {
            // SAFETY: `fcntl` is async-signal-safe, and fails harmlessly
            // with EBADF for a number which is not an open descriptor.
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
        Ok(())
    }
}
