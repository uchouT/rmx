//! What a client sends.

use crate::cursor::str_size;
use crate::{Codec, DecodeError, Packet, Place, Reader, Scope, SessionAddr, Writer};

const LIST: u8 = 0x01;
const RENAME: u8 = 0x02;
const KILL: u8 = 0x03;
const SEND: u8 = 0x04;
const HISTORY: u8 = 0x05;
const SWITCH: u8 = 0x06;
const ATTACH: u8 = 0x07;
const CREATE: u8 = 0x08;
const ENVIRONMENT: u8 = 0x09;

const INPUT: u8 = 0x10;
const REPORT: u8 = 0x11;
const RESIZE: u8 = 0x12;
const PAUSE: u8 = 0x13;
const RESUME: u8 = 0x14;

/// A request, on a control connection. Each is answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlMessage<'a> {
    List,
    /// Sets a session's display name; an empty one clears it.
    Rename {
        addr: SessionAddr<'a>,
        name: &'a str,
    },
    /// Ends a session, or every session of a group.
    Kill(Scope<'a>),
    /// Writes bytes to a session's PTY, as typed.
    Send {
        addr: SessionAddr<'a>,
        bytes: &'a [u8],
    },
    /// Asks for a session's screen, with at most `scrollback` lines of
    /// scrollback above it, as text.
    History {
        addr: SessionAddr<'a>,
        format: Format,
        scrollback: u32,
    },
    /// Asks a session's leader to attach to the place.
    Switch {
        addr: SessionAddr<'a>,
        place: Place<'a>,
    },
    /// Makes the connection a session connection of the session at the place.
    /// `size` is that of the client's terminal; `dir` is used only if a session
    /// is started.
    Attach {
        place: Place<'a>,
        size: Size,
        dir: Directory<'a>,
        /// What the client says of its environment, for [`variables`]. A
        /// session which is started gets it on top of the daemon's.
        env: &'a [u8],
    },
    /// Starts a session in the group, with a PTY of `size` and no terminal
    /// attached. `dir` and `env` are as for an attach.
    Create {
        group: &'a str,
        size: Size,
        dir: Directory<'a>,
        env: &'a [u8],
    },
    /// Asks for the environment a session's leader attached with.
    Environment(SessionAddr<'a>),
}

/// A terminal's packet, on a session connection. None is answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionMessage<'a> {
    /// Bytes from what the user does: keys, mouse buttons, pastes.
    Input(&'a [u8]),
    /// Bytes the terminal sends on its own: answers to queries, focus, mouse
    /// motion, key releases.
    Report(&'a [u8]),
    Resize(Size),
    /// Stops the flow of output; what is produced meanwhile is dropped.
    Pause,
    /// Starts the flow of output again: the screen as it is, then what
    /// follows. The size is that of the client's terminal.
    Resume(Size),
}

/// How the text of a history comes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Text alone.
    Plain,
    /// Text with its styles, as escape sequences.
    Vt,
}

/// Where a session's process starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Directory<'a> {
    /// The user's home.
    Home,
    Path(&'a str),
    /// Where the shell of the session at this address is.
    Of(SessionAddr<'a>),
}

/// The size of a terminal, as in `struct winsize`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
    pub xpixel: u16,
    pub ypixel: u16,
}

impl<'a> Packet<'a> for ControlMessage<'a> {}

impl<'a> Codec<'a> for ControlMessage<'a> {
    fn packet_type(&self) -> u8 {
        match self {
            Self::List => LIST,
            Self::Rename { .. } => RENAME,
            Self::Kill(_) => KILL,
            Self::Send { .. } => SEND,
            Self::History { .. } => HISTORY,
            Self::Switch { .. } => SWITCH,
            Self::Attach { .. } => ATTACH,
            Self::Create { .. } => CREATE,
            Self::Environment(_) => ENVIRONMENT,
        }
    }

    fn payload_size(&self) -> usize {
        match self {
            Self::List => 0,
            Self::Rename { addr, name } => addr.size() + str_size(name),
            Self::Kill(scope) => scope.size(),
            Self::Send { addr, bytes } => addr.size() + bytes.len(),
            Self::History { addr, .. } => addr.size() + 1 + 4,
            Self::Switch { addr, place } => addr.size() + place.size(),
            Self::Attach {
                place, dir, env, ..
            } => place.size() + Size::SIZE + dir.size() + env.len(),
            Self::Create {
                group, dir, env, ..
            } => str_size(group) + Size::SIZE + dir.size() + env.len(),
            Self::Environment(addr) => addr.size(),
        }
    }

    fn write(&self, w: &mut Writer<'_>) {
        match *self {
            Self::List => {}
            Self::Rename { addr, name } => {
                addr.write(w);
                w.str(name);
            }
            Self::Kill(scope) => scope.write(w),
            Self::Send { addr, bytes } => {
                addr.write(w);
                w.bytes(bytes);
            }
            Self::History {
                addr,
                format,
                scrollback,
            } => {
                addr.write(w);
                format.write(w);
                w.u32(scrollback);
            }
            Self::Switch { addr, place } => {
                addr.write(w);
                place.write(w);
            }
            Self::Attach {
                place,
                size,
                dir,
                env,
            } => {
                place.write(w);
                size.write(w);
                dir.write(w);
                w.bytes(env);
            }
            Self::Create {
                group,
                size,
                dir,
                env,
            } => {
                w.str(group);
                size.write(w);
                dir.write(w);
                w.bytes(env);
            }
            Self::Environment(addr) => addr.write(w),
        }
    }

    fn read(packet_type: u8, r: &mut Reader<'a>) -> Result<Self, DecodeError> {
        Ok(match packet_type {
            LIST => Self::List,
            RENAME => Self::Rename {
                addr: SessionAddr::read(r)?,
                name: r.str()?,
            },
            KILL => Self::Kill(Scope::read(r)?),
            SEND => Self::Send {
                addr: SessionAddr::read(r)?,
                bytes: r.rest(),
            },
            HISTORY => Self::History {
                addr: SessionAddr::read(r)?,
                format: Format::read(r)?,
                scrollback: r.u32()?,
            },
            SWITCH => Self::Switch {
                addr: SessionAddr::read(r)?,
                place: Place::read(r)?,
            },
            ATTACH => Self::Attach {
                place: Place::read(r)?,
                size: Size::read(r)?,
                dir: Directory::read(r)?,
                env: environment(r)?,
            },
            CREATE => Self::Create {
                group: r.str()?,
                size: Size::read(r)?,
                dir: Directory::read(r)?,
                env: environment(r)?,
            },
            ENVIRONMENT => Self::Environment(SessionAddr::read(r)?),
            other => return Err(DecodeError::UnknownType(other)),
        })
    }
}

/// The variables in an encoded environment: `NAME=VALUE` entries, and `NAME`
/// for one which is not set, each followed by a NUL.
pub fn variables(env: &[u8]) -> impl Iterator<Item = (&[u8], Option<&[u8]>)> {
    env.split_inclusive(|&b| b == 0).map(|entry| {
        let entry = entry.strip_suffix(b"\0").unwrap_or(entry);
        let mut parts = entry.splitn(2, |&b| b == b'=');
        (parts.next().unwrap_or_default(), parts.next())
    })
}

fn environment<'a>(r: &mut Reader<'a>) -> Result<&'a [u8], DecodeError> {
    let env = r.rest();
    if !env.is_empty() && !env.ends_with(&[0]) {
        return Err(DecodeError::Malformed("environment does not end with NUL"));
    }
    Ok(env)
}

impl<'a> Packet<'a> for SessionMessage<'a> {}

impl<'a> Codec<'a> for SessionMessage<'a> {
    fn packet_type(&self) -> u8 {
        match self {
            Self::Input(_) => INPUT,
            Self::Report(_) => REPORT,
            Self::Resize(_) => RESIZE,
            Self::Pause => PAUSE,
            Self::Resume(_) => RESUME,
        }
    }

    fn payload_size(&self) -> usize {
        match self {
            Self::Input(bytes) | Self::Report(bytes) => bytes.len(),
            Self::Resize(_) | Self::Resume(_) => Size::SIZE,
            Self::Pause => 0,
        }
    }

    fn write(&self, w: &mut Writer<'_>) {
        match *self {
            Self::Input(bytes) | Self::Report(bytes) => w.bytes(bytes),
            Self::Resize(size) | Self::Resume(size) => size.write(w),
            Self::Pause => {}
        }
    }

    fn read(packet_type: u8, r: &mut Reader<'a>) -> Result<Self, DecodeError> {
        Ok(match packet_type {
            INPUT => Self::Input(r.rest()),
            REPORT => Self::Report(r.rest()),
            RESIZE => Self::Resize(Size::read(r)?),
            PAUSE => Self::Pause,
            RESUME => Self::Resume(Size::read(r)?),
            other => return Err(DecodeError::UnknownType(other)),
        })
    }
}

impl Format {
    const PLAIN: u8 = 0;
    const VT: u8 = 1;

    fn write(self, w: &mut Writer<'_>) {
        w.u8(match self {
            Self::Plain => Self::PLAIN,
            Self::Vt => Self::VT,
        });
    }

    fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        match r.u8()? {
            Self::PLAIN => Ok(Self::Plain),
            Self::VT => Ok(Self::Vt),
            _ => Err(DecodeError::Malformed("unknown format")),
        }
    }
}

impl<'a> Directory<'a> {
    const HOME: u8 = 0;
    const PATH: u8 = 1;
    const OF: u8 = 2;

    fn size(&self) -> usize {
        1 + match self {
            Self::Home => 0,
            Self::Path(path) => str_size(path),
            Self::Of(addr) => addr.size(),
        }
    }

    fn write(&self, w: &mut Writer<'_>) {
        match *self {
            Self::Home => w.u8(Self::HOME),
            Self::Path(path) => {
                w.u8(Self::PATH);
                w.str(path);
            }
            Self::Of(addr) => {
                w.u8(Self::OF);
                addr.write(w);
            }
        }
    }

    fn read(r: &mut Reader<'a>) -> Result<Self, DecodeError> {
        Ok(match r.u8()? {
            Self::HOME => Self::Home,
            Self::PATH => Self::Path(r.str()?),
            Self::OF => Self::Of(SessionAddr::read(r)?),
            _ => return Err(DecodeError::Malformed("unknown directory")),
        })
    }
}

impl Size {
    const SIZE: usize = 8;

    fn write(&self, w: &mut Writer<'_>) {
        w.u16(self.cols);
        w.u16(self.rows);
        w.u16(self.xpixel);
        w.u16(self.ypixel);
    }

    fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            cols: r.u16()?,
            rows: r.u16()?,
            xpixel: r.u16()?,
            ypixel: r.u16()?,
        })
    }
}
