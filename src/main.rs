//! `rmx`: persistent terminal sessions, in groups.

mod attach;
mod daemon;
mod popup;
mod prefix;
mod target;
mod tty;

use std::io::{self, ErrorKind, Read, Write};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use rmx_proto::MAX_PACKET;
use rmx_proto::client::{ControlMessage, Format};
use rmx_proto::daemon::ControlMessage as Answer;

use self::target::{Session, Target};

const USAGE: &str = "\
usage: rmx <command>

  a, attach <group>              attach to the group's last used session; the
                                 group is created if it does not exist
  a, attach <group> -s <id>      attach to that session of the group
  a, attach <group> -n           attach to a new session of the group
                                 (in a session, its terminal switches there)
  ls, list                       list sessions as <group>:<id> and name; a *
                                 marks $RMX_SESSION
  kill <group>:<id>              end a session
  rename <group>:<id> <name>     set a session's display name
  send <group>:<id> [<text>]     write the text, or stdin, to a session as if
                                 typed; nothing is added, not even a newline
  history [<group>:<id>]         print a session's scrollback and screen, or
          [--vt] [--screen | --scrollback <lines>]
                                 those of $RMX_SESSION; --vt keeps the styles

while attached, press ctrl-b and then:

  d       detach
  c       new session in the group
  h, l    previous, next session of the group
  j, k    next, previous group, at the session used last
  s       run $RMX_POPUP, if set, to pick a session
  ctrl-b  send ctrl-b";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("rmx: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["a" | "attach", target] => attach::run(target.parse()?),
        ["a" | "attach", group, "-n"] => attach::run(Target::new(group, Session::New)),
        ["a" | "attach", group, "-s", id] => {
            let id = id.parse().context("a session's id is a number")?;
            attach::run(Target::new(group, Session::Id(id)))
        }
        ["ls" | "list"] => list(),
        ["kill", target] => {
            let target: Target = target.parse()?;
            request(&[ControlMessage::Kill(target.addr()?)])
        }
        ["rename", target, name] => {
            let target: Target = target.parse()?;
            let addr = target.addr()?;
            request(&[ControlMessage::Rename { addr, name }])
        }
        ["send", target] => {
            let mut bytes = Vec::new();
            io::stdin().read_to_end(&mut bytes)?;
            input(&target.parse()?, &bytes)
        }
        ["send", target, text] => input(&target.parse()?, text.as_bytes()),
        ["history", ref args @ ..] => history(args),
        ["daemon"] => Ok(rmx_daemon::run()?),
        ["daemon", "--detach"] => daemon::detach(),
        _ => bail!("{USAGE}"),
    }
}

fn list() -> Result<()> {
    let Some(mut conn) = daemon::connect()? else {
        return Ok(());
    };
    conn.send(&ControlMessage::List)?;
    match daemon::reply(&mut conn)? {
        Answer::Sessions(sessions) => {
            // A third field marks the session this runs in.
            let here = std::env::var("RMX_SESSION").ok();
            for session in sessions {
                let (addr, name) = (session.addr, session.name);
                let addr = format!("{}:{}", addr.group, addr.id);
                if here.as_ref() == Some(&addr) {
                    println!("{addr}\t{name}\t*");
                } else {
                    println!("{addr}\t{name}");
                }
            }
            Ok(())
        }
        reply => bail!("unexpected reply {reply:?}"),
    }
}

/// Writes bytes to a session's PTY, as the user's typing is.
fn input(target: &Target, bytes: &[u8]) -> Result<()> {
    let addr = target.addr()?;
    // What a packet holds besides the bytes: the address. One whose address
    // alone is too large fails to encode.
    let empty = ControlMessage::Send { addr, bytes: &[] };
    let room = MAX_PACKET.saturating_sub(rmx_proto::size(&empty));
    let chunks = bytes.chunks(room.max(1));
    let packets: Vec<_> = chunks
        .map(|bytes| ControlMessage::Send { addr, bytes })
        .collect();
    request(&packets)
}

/// Prints what a session shows, as text.
fn history(args: &[&str]) -> Result<()> {
    let (mut target, mut format, mut scrollback) = (None, Format::Plain, u32::MAX);
    let mut args = args.iter();
    while let Some(&arg) = args.next() {
        match arg {
            "--vt" => format = Format::Vt,
            "--screen" => scrollback = 0,
            "--scrollback" => {
                let lines = args.next().and_then(|lines| lines.parse().ok());
                scrollback = lines.context("--scrollback takes a number of lines")?;
            }
            _ if target.is_none() && !arg.starts_with('-') => target = Some(arg.parse()?),
            _ => bail!("{USAGE}"),
        }
    }
    let target: Target = match target {
        Some(target) => target,
        None => std::env::var("RMX_SESSION")
            .context("which session? name it as <group>:<id>")?
            .parse()?,
    };

    let addr = target.addr()?;
    let history = ControlMessage::History {
        addr,
        format,
        scrollback,
    };
    let Some(mut conn) = daemon::connect()? else {
        bail!("no sessions")
    };
    conn.send(&history)?;
    loop {
        match daemon::reply(&mut conn)? {
            Answer::Text(text) => {
                if !print(text)? {
                    return Ok(());
                }
            }
            Answer::Ok => return Ok(()),
            Answer::Error(error) => return Err(error.into()),
            reply => bail!("unexpected reply {reply:?}"),
        }
    }
}

/// Writes to stdout. Returns `false` once nobody reads it any more, as when
/// `head` has had enough.
fn print(bytes: &[u8]) -> Result<bool> {
    let mut stdout = io::stdout().lock();
    match stdout.write_all(bytes).and_then(|()| stdout.flush()) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == ErrorKind::BrokenPipe => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Sends the requests in one go, and fails with the first which did not
/// work.
fn request(requests: &[ControlMessage<'_>]) -> Result<()> {
    let Some(mut conn) = daemon::connect()? else {
        bail!("no sessions")
    };
    for request in requests {
        conn.send(request)?;
    }
    requests.iter().try_for_each(|_| daemon::check(&mut conn))
}
