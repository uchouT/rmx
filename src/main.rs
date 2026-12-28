//! `rmx`: persistent terminal sessions, in groups.

mod attach;
mod daemon;
mod env;
mod popup;
mod prefix;
mod target;
mod tty;

use std::io::{self, ErrorKind, Read, Write};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use rmx_proto::client::{ControlMessage, Directory, Format, Size};
use rmx_proto::daemon::{ControlMessage as Reply, Error, SessionInfo};
use rmx_proto::{MAX_PACKET, SessionAddr};

use self::daemon::request;
use self::target::Target;

const USAGE: &str = include_str!("../usage.txt").trim_ascii_end();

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
    match args.as_slice() {
        ["a" | "attach", target] => attach::run(target.parse()?),
        ["c" | "create", target] => create(&target.parse()?),
        ["ls" | "list"] => list(false),
        ["ls" | "list", "--tree"] => list(true),
        ["k" | "kill", target] => {
            let target: Target = target.parse()?;
            request(&[ControlMessage::Kill(target.scope()?)])
        }
        ["r" | "rename", name] => rename(&Target::current()?, name),
        ["r" | "rename", target, name] => rename(&target.parse()?, name),
        ["send", target] => {
            let mut bytes = Vec::new();
            io::stdin().read_to_end(&mut bytes)?;
            input(&target.parse()?, &bytes)
        }
        ["send", target, text] => input(&target.parse()?, text.as_bytes()),
        ["history", args @ ..] => history(args),
        ["env"] => environment(&Target::current()?),
        ["env", target] => environment(&target.parse()?),
        ["daemon"] => Ok(rmx_daemon::run()?),
        ["daemon", "--detach"] => daemon::detach(),
        ["-h" | "--help"] => {
            println!("{USAGE}");
            Ok(())
        }
        ["-v" | "--version"] => {
            println!("rmx {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => bail!("{USAGE}"),
    }
}

/// Starts a session no terminal is attached to, and prints its address.
fn create(target: &Target) -> Result<()> {
    let group = target.group()?;
    let (dir, env) = (env::dir(), env::tracked()?);
    let mut conn = daemon::connect_or_start()?;
    conn.send(&ControlMessage::Create {
        group,
        // Until a terminal is attached, which has its own.
        size: Size {
            cols: 80,
            rows: 24,
            ..Size::default()
        },
        dir: dir.as_deref().map_or(Directory::Home, Directory::Path),
        env: &env,
    })?;
    match daemon::reply(&mut conn)? {
        Reply::Created(SessionAddr { group, id }) => println!("{group}:{id}"),
        Reply::Error(error) => return Err(error.into()),
        reply => bail!("unexpected reply {reply:?}"),
    }
    Ok(())
}

fn list(tree: bool) -> Result<()> {
    let Some(mut conn) = daemon::connect()? else {
        return Ok(());
    };
    conn.send(&ControlMessage::List)?;
    let Reply::Sessions(sessions) = daemon::reply(&mut conn)? else {
        bail!("unexpected reply");
    };

    let here = std::env::var("RMX_SESSION").unwrap_or_default();
    // The name, and a mark on the session this runs in.
    let about = |SessionInfo { addr, name }: &SessionInfo| {
        let mark = if here == format!("{}:{}", addr.group, addr.id) {
            "\t*"
        } else {
            ""
        };
        format!("{name}{mark}")
    };
    if !tree {
        for session in &sessions {
            let SessionAddr { group, id } = session.addr;
            println!("{group}:{id}\t{}", about(session));
        }
        return Ok(());
    }
    for group in sessions.chunk_by(|a, b| a.addr.group == b.addr.group) {
        let name = group[0].addr.group;
        println!("{name}");
        for (i, session) in group.iter().enumerate() {
            let last = i + 1 == group.len();
            let branch = if last { "└──" } else { "├──" };
            println!("{branch} {name}:{}\t{}", session.addr.id, about(session));
        }
    }
    Ok(())
}

fn rename(target: &Target, name: &str) -> Result<()> {
    let addr = target.addr()?;
    request(&[ControlMessage::Rename { addr, name }])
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
        None => Target::current()?,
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
            Reply::Text(text) => {
                if !print(text)? {
                    return Ok(());
                }
            }
            Reply::Ok => return Ok(()),
            Reply::Error(error) => return Err(error.into()),
            reply => bail!("unexpected reply {reply:?}"),
        }
    }
}

/// Prints the commands which bring a shell's environment up to that of the
/// terminal the user is at. Without one, there is nothing to bring it up to.
fn environment(target: &Target) -> Result<()> {
    let addr = target.addr()?;
    let Some(mut conn) = daemon::connect()? else {
        bail!("no sessions")
    };
    conn.send(&ControlMessage::Environment(addr))?;
    match daemon::reply(&mut conn)? {
        Reply::Environment(env) => {
            print(&env::shell_commands(env))?;
        }
        Reply::Error(Error::NoClient) => {}
        Reply::Error(error) => return Err(error.into()),
        reply => bail!("unexpected reply {reply:?}"),
    }
    Ok(())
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
