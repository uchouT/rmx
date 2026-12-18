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
const SWITCH: u8 = 0x16;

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
    /// Asks the session's leader to open the session at the place.
    Switch(Place<'a>),
}

/// How the text of a history comes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Text alone.
    Plain,
    /// Text with its styles, as escape sequences.
    Vt,
}

/// The session to open: where it is, and what to start it with if it is
/// started there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target<'a> {
    Session(SessionAddr<'a>),
    Group(&'a str, Spawn<'a>),
    New(&'a str, Spawn<'a>),
    Last(&'a str),
}

/// How to find a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place<'a> {
    /// The one with this address, which must exist.
    Session(SessionAddr<'a>),
    /// The group's most recently used one, or a new one if it has none.
    Group(&'a str),
    /// A new one in the group.
    New(&'a str),
    /// The group's most recently used one, which must exist.
    Last(&'a str),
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
            Self::Switch(_) => SWITCH,
        }
    }

    fn payload_size(&self) -> usize {
        match self {
            Self::Open(target) => target.size(),
            Self::Rename { addr, name } => addr.size() + str_size(name),
            Self::Resume(_) | Self::Resize(_) => Size::SIZE,
            Self::Input(bytes) => bytes.len(),
            Self::History { .. } => 1 + 4,
            Self::Switch(place) => place.size(),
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
            Self::Switch(place) => place.write(w),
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
            SWITCH => Self::Switch(Place::read(r)?),
            other => return Err(DecodeError::UnknownType(other)),
        })
    }
}

impl<'a> Target<'a> {
    /// The target `place` names, with `spawn` if it may start a session.
    pub fn new(place: Place<'a>, spawn: Spawn<'a>) -> Self {
        match place {
            Place::Session(addr) => Self::Session(addr),
            Place::Group(group) => Self::Group(group, spawn),
            Place::New(group) => Self::New(group, spawn),
            Place::Last(group) => Self::Last(group),
        }
    }

    fn place(&self) -> Place<'a> {
        match *self {
            Self::Session(addr) => Place::Session(addr),
            Self::Group(group, _) => Place::Group(group),
            Self::New(group, _) => Place::New(group),
            Self::Last(group) => Place::Last(group),
        }
    }

    fn spawn(&self) -> Option<&Spawn<'a>> {
        match self {
            Self::Group(_, spawn) | Self::New(_, spawn) => Some(spawn),
            Self::Session(_) | Self::Last(_) => None,
        }
    }

    fn size(&self) -> usize {
        self.place().size() + self.spawn().map_or(0, Spawn::size)
    }

    fn write(&self, w: &mut Writer<'_>) {
        self.place().write(w);
        if let Some(spawn) = self.spawn() {
            spawn.write(w);
        }
    }

    fn read(r: &mut Reader<'a>) -> Result<Self, DecodeError> {
        Ok(match Place::read(r)? {
            Place::Session(addr) => Self::Session(addr),
            Place::Group(group) => Self::Group(group, Spawn::read(r)?),
            Place::New(group) => Self::New(group, Spawn::read(r)?),
            Place::Last(group) => Self::Last(group),
        })
    }
}

impl<'a> Place<'a> {
    pub(crate) fn size(&self) -> usize {
        1 + match self {
            Self::Session(addr) => addr.size(),
            Self::Group(group) | Self::New(group) | Self::Last(group) => str_size(group),
        }
    }

    pub(crate) fn write(&self, w: &mut Writer<'_>) {
        w.u8(match self {
            Self::Session(_) => 0,
            Self::Group(_) => 1,
            Self::New(_) => 2,
            Self::Last(_) => 3,
        });
        match *self {
            Self::Session(addr) => addr.write(w),
            Self::Group(group) | Self::New(group) | Self::Last(group) => w.str(group),
        }
    }

    pub(crate) fn read(r: &mut Reader<'a>) -> Result<Self, DecodeError> {
        Ok(match r.u8()? {
            0 => Self::Session(SessionAddr::read(r)?),
            1 => Self::Group(r.str()?),
            2 => Self::New(r.str()?),
            3 => Self::Last(r.str()?),
            _ => return Err(DecodeError::Malformed("unknown place")),
        })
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
