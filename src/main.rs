//! `rmx`: persistent terminal sessions, in groups.

mod attach;
mod daemon;
mod popup;
mod prefix;
mod target;
mod tty;

use std::process::ExitCode;

use anyhow::{Context, Result, bail};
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
