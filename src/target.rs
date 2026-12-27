//! Naming a session on the command line.

use std::fmt;
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use rmx_proto::{Place, Scope, SessionAddr};

/// A session of a group. Written `group`, `group:<id>` or `group:+`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub group: String,
    pub session: Which,
}

/// Which session of the group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    /// The one used last.
    LastUsed,
    Id(u32),
    /// One which does not exist yet.
    New,
}

impl Target {
    pub fn new(group: &str, session: Which) -> Self {
        Self {
            group: group.to_owned(),
            session,
        }
    }

    /// The session this runs in, for commands which were not given one.
    pub fn current() -> Result<Self> {
        std::env::var("RMX_SESSION")
            .ok()
            .context("which session? name it as <group>:<id>")?
            .parse()
    }

    /// Where the session is to be found.
    pub fn place(&self) -> Place<'_> {
        let group = &self.group;
        match self.session {
            Which::LastUsed => Place::At(Scope::Group(group)),
            Which::Id(id) => Place::At(Scope::Session(SessionAddr { group, id })),
            Which::New => Place::New(group),
        }
    }

    /// For commands which act on a group and none of its sessions.
    pub fn group(&self) -> Result<&str> {
        match self.session {
            Which::LastUsed => Ok(&self.group),
            _ => bail!("name only the group: {}", self.group),
        }
    }

    /// For commands which act on a session or a whole group.
    pub fn scope(&self) -> Result<Scope<'_>> {
        match self.session {
            Which::LastUsed => Ok(Scope::Group(&self.group)),
            _ => Ok(Scope::Session(self.addr()?)),
        }
    }

    /// For commands which act on one existing session.
    pub fn addr(&self) -> Result<SessionAddr<'_>> {
        match self.session {
            Which::Id(id) => Ok(SessionAddr {
                group: &self.group,
                id,
            }),
            _ => bail!("which session? name it as {}:<id>", self.group),
        }
    }
}

impl From<SessionAddr<'_>> for Target {
    fn from(addr: SessionAddr<'_>) -> Self {
        Self::new(addr.group, Which::Id(addr.id))
    }
}

impl FromStr for Target {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        // A group's name may contain colons itself; only what follows the
        // last one can name a session.
        let named = s.rsplit_once(':').and_then(|(group, session)| {
            let session = match session {
                "+" => Which::New,
                id => Which::Id(id.parse().ok()?),
            };
            Some((group, session))
        });
        let (group, session) = named.unwrap_or((s, Which::LastUsed));
        if group.is_empty() {
            bail!("a group needs a name");
        }
        Ok(Self::new(group, session))
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.group)?;
        match self.session {
            Which::LastUsed => Ok(()),
            Which::Id(id) => write!(f, ":{id}"),
            Which::New => f.write_str(":+"),
        }
    }
}
