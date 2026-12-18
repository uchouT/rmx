//! What a client sends.

use crate::cursor::str_size;
use crate::{DecodeError, Packet, Reader, SessionAddr, Writer};

const OPEN: u8 = 0x01;
const LIST: u8 = 0x02;
const RENAME: u8 = 0x03;
const RESUME: u8 = 0x10;
const PAUSE: u8 = 0x11;
const INPUT: u8 = 0x12;
const RESIZE: u8 = 0x13;
const KILL: u8 = 0x14;
const HISTORY: u8 = 0x15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Message<'a> {
    /// Makes a session the connection's current one, with output paused.
    Open(Target<'a>),
    List,
    /// Sets a session's display name; an empty one clears it.
    Rename {
        addr: SessionAddr<'a>,
        name: &'a str,
    },

    // The rest is about the current session.
    /// Starts the flow of output: the screen as it is, then what follows.
    /// The size is that of the client's terminal.
    Resume(Size),
    /// Stops the flow of output; what is produced meanwhile is dropped.
    Pause,
    Input(&'a [u8]),
    Resize(Size),
    /// Ends the session.
    Kill,
    /// Asks for the screen, with at most `scrollback` lines of scrollback
    /// above it, as text.
    History {
        format: Format,
        scrollback: u32,
    },
}

/// How the text of a history comes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Text alone.
    Plain,
    /// Text with its styles, as escape sequences.
    Vt,
}

/// How to find the session to open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target<'a> {
    /// The one with this address, which must exist.
    Session(SessionAddr<'a>),
    /// The group's most recently used one, or a new one if it has none.
    Group(&'a str, Spawn<'a>),
    /// A new one in the group.
    New(&'a str, Spawn<'a>),
}

/// What a session is started with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spawn<'a> {
    pub size: Size,
    /// Where the session's process starts. Empty for where the session the
    /// connection is leaving is, or else the user's home.
    pub dir: &'a str,
    /// Added to the environment of the session's process: `KEY=VALUE`
    /// entries, each followed by a NUL.
    pub env: &'a [u8],
}

/// The size of a terminal, as in `struct winsize`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
    pub xpixel: u16,
    pub ypixel: u16,
}

impl<'a> Packet<'a> for Message<'a> {
    fn packet_type(&self) -> u8 {
        match self {
            Self::Open(_) => OPEN,
            Self::List => LIST,
            Self::Rename { .. } => RENAME,
            Self::Resume(_) => RESUME,
            Self::Pause => PAUSE,
            Self::Input(_) => INPUT,
            Self::Resize(_) => RESIZE,
            Self::Kill => KILL,
            Self::History { .. } => HISTORY,
        }
    }

    fn payload_size(&self) -> usize {
        match self {
            Self::Open(target) => target.size(),
            Self::Rename { addr, name } => addr.size() + str_size(name),
            Self::Resume(_) | Self::Resize(_) => Size::SIZE,
            Self::Input(bytes) => bytes.len(),
            Self::History { .. } => 1 + 4,
            Self::List | Self::Pause | Self::Kill => 0,
        }
    }

    fn write(&self, w: &mut Writer<'_>) {
        match *self {
            Self::Open(target) => target.write(w),
            Self::Rename { addr, name } => {
                addr.write(w);
                w.str(name);
            }
            Self::Resume(size) | Self::Resize(size) => size.write(w),
            Self::Input(bytes) => w.bytes(bytes),
            Self::History { format, scrollback } => {
                format.write(w);
                w.u32(scrollback);
            }
            Self::List | Self::Pause | Self::Kill => {}
        }
    }

    fn read(packet_type: u8, r: &mut Reader<'a>) -> Result<Self, DecodeError> {
        Ok(match packet_type {
            OPEN => Self::Open(Target::read(r)?),
            LIST => Self::List,
            RENAME => Self::Rename {
                addr: SessionAddr::read(r)?,
                name: r.str()?,
            },
            RESUME => Self::Resume(Size::read(r)?),
            PAUSE => Self::Pause,
            INPUT => Self::Input(r.rest()),
            RESIZE => Self::Resize(Size::read(r)?),
            KILL => Self::Kill,
            HISTORY => Self::History {
                format: Format::read(r)?,
                scrollback: r.u32()?,
            },
            other => return Err(DecodeError::UnknownType(other)),
        })
    }
}

impl<'a> Target<'a> {
    fn size(&self) -> usize {
        1 + match self {
            Self::Session(addr) => addr.size(),
            Self::Group(group, spawn) | Self::New(group, spawn) => str_size(group) + spawn.size(),
        }
    }

    fn write(&self, w: &mut Writer<'_>) {
        match *self {
            Self::Session(addr) => {
                w.u8(0);
                addr.write(w);
            }
            Self::Group(group, spawn) => {
                w.u8(1);
                w.str(group);
                spawn.write(w);
            }
            Self::New(group, spawn) => {
                w.u8(2);
                w.str(group);
                spawn.write(w);
            }
        }
    }

    fn read(r: &mut Reader<'a>) -> Result<Self, DecodeError> {
        match r.u8()? {
            0 => Ok(Self::Session(SessionAddr::read(r)?)),
            1 => Ok(Self::Group(r.str()?, Spawn::read(r)?)),
            2 => Ok(Self::New(r.str()?, Spawn::read(r)?)),
            _ => Err(DecodeError::Malformed("unknown target")),
        }
    }
}

impl Format {
    fn write(self, w: &mut Writer<'_>) {
        w.u8(match self {
            Self::Plain => 0,
            Self::Vt => 1,
        });
    }

    fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        match r.u8()? {
            0 => Ok(Self::Plain),
            1 => Ok(Self::Vt),
            _ => Err(DecodeError::Malformed("unknown format")),
        }
    }
}

impl<'a> Spawn<'a> {
    fn size(&self) -> usize {
        Size::SIZE + str_size(self.dir) + self.env.len()
    }

    fn write(&self, w: &mut Writer<'_>) {
        self.size.write(w);
        w.str(self.dir);
        w.bytes(self.env);
    }

    fn read(r: &mut Reader<'a>) -> Result<Self, DecodeError> {
        let (size, dir, env) = (Size::read(r)?, r.str()?, r.rest());
        if !env.is_empty() && !env.ends_with(&[0]) {
            return Err(DecodeError::Malformed("environment does not end with NUL"));
        }
        Ok(Self { size, dir, env })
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
