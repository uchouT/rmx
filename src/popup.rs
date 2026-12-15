//! Popups: programs which borrow the client's terminal for a moment, to let
//! the user pick a session. The session the client is attached to does not
//! take part and does not notice.
//!
//! A popup is any shell command. It asks the client to switch by writing
//! `switch <target>` and a newline to the file descriptor named by
//! `RMX_RESULT_FD`, which is all `rmx switch` does.

use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::process::Command;

use anyhow::{Context, Result};
use rustix::fs::OFlags;
use rustix::io::FdFlags;
use rustix::pipe::PipeFlags;

use crate::target::Target;
use crate::tty::Tty;

const RESULT_FD: &str = "RMX_RESULT_FD";

/// Used unless `RMX_POPUP` names another command.
const PICKER: &str = r#""$RMX" ls | fzf --reverse | cut -f1 | xargs -r "$RMX" switch"#;

/// Runs the popup on the terminal and returns the session it asked for.
pub fn run(tty: &mut Tty, current: &Target) -> Result<Option<Target>> {
    let (result, request) = rustix::pipe::pipe_with(PipeFlags::CLOEXEC)?;
    // The popup is to inherit its end.
    rustix::io::fcntl_setfd(&request, FdFlags::empty())?;
    let command = std::env::var("RMX_POPUP").unwrap_or_else(|_| PICKER.to_owned());

    // The popup runs in the client's process group, like a pager started by
    // another program: what the user types, ctrl-c included, goes to both,
    // and the client lets it pass.
    tty.reset()?;
    tty.suspend()?;
    let status = Command::new("sh")
        .args(["-c", &command])
        .env(RESULT_FD, request.as_raw_fd().to_string())
        .env("RMX", std::env::current_exe()?)
        .env("RMX_SESSION", current.to_string())
        .status();
    tty.resume()?;
    status.with_context(|| format!("running `{command}`"))?;
    drop(request);

    // A program the popup left behind may keep the pipe open for good, so
    // this takes what was written and does not wait for the end.
    rustix::fs::fcntl_setfl(&result, OFlags::NONBLOCK)?;
    let mut written = Vec::new();
    match File::from(result).read_to_end(&mut written) {
        Err(e) if e.kind() != ErrorKind::WouldBlock => return Err(e.into()),
        _ => {}
    }
    Ok(last_request(&written))
}

/// `rmx switch`: asks the client which runs this popup to switch.
pub fn request_switch(target: &Target) -> Result<()> {
    let fd = std::env::var(RESULT_FD)
        .ok()
        .context("`rmx switch` is for popups; use `rmx attach`")?;
    let mut request = File::options().write(true).open(format!("/dev/fd/{fd}"))?;
    // One write, so that requests of several writers do not interleave.
    Ok(request.write_all(format!("switch {target}\n").as_bytes())?)
}

/// The last complete request wins.
fn last_request(written: &[u8]) -> Option<Target> {
    let complete = &written[..written.iter().rposition(|&b| b == b'\n')?];
    let mut lines = complete.rsplit(|&b| b == b'\n');
    lines.find_map(|line| {
        str::from_utf8(line)
            .ok()?
            .strip_prefix("switch ")?
            .parse()
            .ok()
    })
}
