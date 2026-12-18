//! Naming a session on the command line.

use std::fmt;
use std::str::FromStr;

use anyhow::{Result, bail};
use rmx_proto::SessionAddr;
use rmx_proto::client::{self, Place};

/// A session of a group. Written `group`, `group:<id>` or `group:+`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub group: String,
    pub session: Session,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Session {
    /// The one used last.
    LastUsed,
    Id(u32),
    /// One which does not exist yet.
    New,
}

impl Target {
    pub fn new(group: &str, session: Session) -> Self {
        Self {
            group: group.to_owned(),
            session,
        }
    }

    /// Where the session is to be found.
    pub fn place(&self) -> Place<'_> {
        let group = &self.group;
        match self.session {
            Session::LastUsed => Place::Group(group),
            Session::Id(id) => Place::Session(SessionAddr { group, id }),
            Session::New => Place::New(group),
        }
    }

    /// For commands which act on one existing session.
    pub fn addr(&self) -> Result<SessionAddr<'_>> {
        match self.session {
            Session::Id(id) => Ok(SessionAddr {
                group: &self.group,
                id,
            }),
            _ => bail!("which session? name it as {}:<id>", self.group),
        }
    }

    /// Opens the one existing session this names.
    pub fn open(&self) -> Result<client::Message<'_>> {
        Ok(client::Message::Open(client::Target::Session(self.addr()?)))
    }
}

impl From<SessionAddr<'_>> for Target {
    fn from(addr: SessionAddr<'_>) -> Self {
        Self::new(addr.group, Session::Id(addr.id))
    }
}

impl FromStr for Target {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        // A group's name may contain colons itself; only what follows the
        // last one can name a session.
        let target = match s.rsplit_once(':') {
            Some((group, "+")) => Self::new(group, Session::New),
            Some((group, id)) if id.parse::<u32>().is_ok() => {
                Self::new(group, Session::Id(id.parse()?))
            }
            _ => Self::new(s, Session::LastUsed),
        };
        if target.group.is_empty() {
            bail!("a group needs a name");
        }
        Ok(target)
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.group)?;
        match self.session {
            Session::LastUsed => Ok(()),
            Session::Id(id) => write!(f, ":{id}"),
            Session::New => f.write_str(":+"),
        }
    }
}
