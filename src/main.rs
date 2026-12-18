//! `rmx`: persistent terminal sessions, in groups.

mod attach;
mod daemon;
mod popup;
mod prefix;
mod target;
mod tty;

use std::io::{self, ErrorKind, Write};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use rmx_proto::client::Format;
use rmx_proto::{client, server};

use self::target::{Session, Target};

const USAGE: &str = "\
usage: rmx <command>

  a, attach <group>              attach to the group's last used session; the
                                 group is created if it does not exist
  a, attach <group> -s <id>      attach to that session of the group
  a, attach <group> -n           attach to a new session of the group
  ls, list                       list sessions as <group>:<id>, name, clients
  kill <group>:<id>              end a session
  rename <group>:<id> <name>     set a session's display name
  history [<group>:<id>]         print a session's scrollback and screen, or
          [--vt] [--screen | --scrollback <lines>]
                                 those of $RMX_SESSION; --vt keeps the styles
  switch <group>[:<id>|:+]       in a popup: have the client switch sessions

while attached, press ctrl-b and then:

  d       detach
  c       new session in the group
  h, l    previous, next session of the group
  j, k    next, previous group, at the session used last
  s       open a popup to pick a session ($RMX_POPUP, or fzf)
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
            let open = client::Message::Open(client::Target::Session(target.addr()?));
            send(&[open, client::Message::Kill])
        }
        ["rename", target, name] => {
            let target: Target = target.parse()?;
            let addr = target.addr()?;
            send(&[client::Message::Rename { addr, name }])
        }
        ["history", ref args @ ..] => history(args),
        ["switch", target] => popup::request_switch(&target.parse()?),
        ["daemon"] => Ok(rmx_daemon::run()?),
        ["daemon", "--detach"] => daemon::detach(),
        _ => bail!("{USAGE}"),
    }
}

fn list() -> Result<()> {
    let Some(mut conn) = daemon::connect()? else {
        return Ok(());
    };
    conn.send(&client::Message::List)?;
    match daemon::reply(&mut conn)? {
        server::Message::Sessions(sessions) => {
            for session in sessions {
                let (addr, name, clients) = (session.addr, session.name, session.clients);
                println!("{}:{}\t{name}\t{clients}", addr.group, addr.id);
            }
            Ok(())
        }
        reply => bail!("unexpected reply {reply:?}"),
    }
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

    let open = client::Message::Open(client::Target::Session(target.addr()?));
    let history = client::Message::History { format, scrollback };
    let Some(mut conn) = daemon::connect()? else {
        bail!("no sessions")
    };
    conn.send(&open)?;
    conn.send(&history)?;
    match daemon::reply(&mut conn)? {
        server::Message::Opened { .. } => {}
        server::Message::Error(error) => return Err(error.into()),
        reply => bail!("unexpected reply {reply:?}"),
    }
    loop {
        match daemon::reply(&mut conn)? {
            server::Message::Text(text) => {
                if !print(text)? {
                    return Ok(());
                }
            }
            server::Message::Ok => return Ok(()),
            server::Message::Error(error) => return Err(error.into()),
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

/// Sends the packets in one go; the daemon's answer to the first tells
/// whether it worked.
fn send(packets: &[client::Message<'_>]) -> Result<()> {
    let Some(mut conn) = daemon::connect()? else {
        bail!("no sessions")
    };
    for packet in packets {
        conn.send(packet)?;
    }
    match daemon::reply(&mut conn)? {
        server::Message::Ok | server::Message::Opened { .. } => Ok(()),
        server::Message::Error(error) => Err(error.into()),
        reply => bail!("unexpected reply {reply:?}"),
    }
}
