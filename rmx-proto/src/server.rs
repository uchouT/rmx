//! What the daemon sends.

use alloc::vec::Vec;

use crate::client::Place;
use crate::cursor::str_size;
use crate::{DecodeError, Packet, Reader, SessionAddr, Writer};

const OPENED: u8 = 0x81;
const SESSIONS: u8 = 0x82;
const OK: u8 = 0x83;
const ERROR: u8 = 0x84;
const TEXT: u8 = 0x85;
const OUTPUT: u8 = 0x90;
const EXITED: u8 = 0x91;
const GO: u8 = 0x92;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message<'a> {
    /// The answer to an open: this session is the current one now. `name` is
    /// its display name.
    Opened {
        addr: SessionAddr<'a>,
        name: &'a str,
    },
    /// The answer to a list.
    Sessions(Vec<SessionInfo<'a>>),
    /// The answer to a rename or a switch, and the end of the answer to a
    /// history.
    Ok,
    /// The answer to an open, a rename, a history or a switch which did not
    /// work, or to a packet the daemon could not make sense of.
    Error(Error),
    /// Part of the answer to a history.
    Text(&'a [u8]),

    // The rest comes from the current session.
    /// Bytes for the client's terminal: the screen after a resume, then the
    /// session's output as it is produced.
    Output(&'a [u8]),
    /// The session's process is gone, and the session with it.
    Exited(Exit),
    /// Asks the client to open the session at the place: someone switched
    /// it.
    Go(Place<'a>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionInfo<'a> {
    pub addr: SessionAddr<'a>,
    pub name: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("the daemon speaks another protocol version")]
    Version,
    #[error("no such group")]
    NoGroup,
    #[error("no such session")]
    NoSession,
    #[error("the daemon could not parse the request")]
    Invalid,
    #[error("starting the session failed (errno {errno})")]
    Spawn { errno: i32 },
    #[error("the daemon does not know packet type {packet_type:#04x}")]
    Unsupported { packet_type: u8 },
    #[error("no terminal is attached to the session")]
    NoClient,
}

/// How a daemon answers a packet it could not decode.
impl From<DecodeError> for Error {
    fn from(error: DecodeError) -> Self {
        match error {
            DecodeError::Version(_) => Self::Version,
            DecodeError::UnknownType(packet_type) => Self::Unsupported { packet_type },
            DecodeError::TooLarge(_) | DecodeError::Malformed(_) => Self::Invalid,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Code(i32),
    Signal(i32),
}

impl<'a> Packet<'a> for Message<'a> {
    fn packet_type(&self) -> u8 {
        match self {
            Self::Opened { .. } => OPENED,
            Self::Sessions(_) => SESSIONS,
            Self::Ok => OK,
            Self::Error(_) => ERROR,
            Self::Text(_) => TEXT,
            Self::Output(_) => OUTPUT,
            Self::Exited(_) => EXITED,
            Self::Go(_) => GO,
        }
    }

    fn payload_size(&self) -> usize {
        match self {
            Self::Opened { addr, name } => addr.size() + str_size(name),
            Self::Sessions(sessions) => 4 + sessions.iter().map(SessionInfo::size).sum::<usize>(),
            Self::Ok => 0,
            Self::Error(_) => Error::SIZE,
            Self::Text(bytes) | Self::Output(bytes) => bytes.len(),
            Self::Exited(_) => Exit::SIZE,
            Self::Go(place) => place.size(),
        }
    }

    fn write(&self, w: &mut Writer<'_>) {
        match self {
            Self::Opened { addr, name } => {
                addr.write(w);
                w.str(name);
            }
            Self::Sessions(sessions) => {
                // As for strings, a count beyond `u32` cannot fit a packet.
                w.u32(sessions.len() as u32);
                sessions.iter().for_each(|session| session.write(w));
            }
            Self::Ok => {}
            Self::Error(error) => error.write(w),
            Self::Text(bytes) | Self::Output(bytes) => w.bytes(bytes),
            Self::Exited(exit) => exit.write(w),
            Self::Go(place) => place.write(w),
        }
    }

    fn read(packet_type: u8, r: &mut Reader<'a>) -> Result<Self, DecodeError> {
        Ok(match packet_type {
            OPENED => Self::Opened {
                addr: SessionAddr::read(r)?,
                name: r.str()?,
            },
            // Collected one by one: the count is not trusted to reserve memory.
            SESSIONS => Self::Sessions(
                (0..r.u32()?)
                    .map(|_| SessionInfo::read(r))
                    .collect::<Result<_, _>>()?,
            ),
            OK => Self::Ok,
            ERROR => Self::Error(Error::read(r)?),
            TEXT => Self::Text(r.rest()),
            OUTPUT => Self::Output(r.rest()),
            EXITED => Self::Exited(Exit::read(r)?),
            GO => Self::Go(Place::read(r)?),
            other => return Err(DecodeError::UnknownType(other)),
        })
    }
}

impl<'a> SessionInfo<'a> {
    fn size(&self) -> usize {
        self.addr.size() + str_size(self.name)
    }

    fn write(&self, w: &mut Writer<'_>) {
        self.addr.write(w);
        w.str(self.name);
    }

    fn read(r: &mut Reader<'a>) -> Result<Self, DecodeError> {
        Ok(Self {
            addr: SessionAddr::read(r)?,
            name: r.str()?,
        })
    }
}

impl Error {
    const SIZE: usize = 5;

    fn write(&self, w: &mut Writer<'_>) {
        let (code, detail) = match *self {
            Self::Version => (0, 0),
            Self::NoGroup => (1, 0),
            Self::NoSession => (2, 0),
            Self::Invalid => (3, 0),
            Self::Spawn { errno } => (4, errno),
            Self::Unsupported { packet_type } => (5, packet_type.into()),
            Self::NoClient => (6, 0),
        };
        w.u8(code);
        w.i32(detail);
    }

    fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let (code, detail) = (r.u8()?, r.i32()?);
        Ok(match code {
            0 => Self::Version,
            1 => Self::NoGroup,
            2 => Self::NoSession,
            3 => Self::Invalid,
            4 => Self::Spawn { errno: detail },
            5 => Self::Unsupported {
                packet_type: detail as u8,
            },
            6 => Self::NoClient,
            _ => return Err(DecodeError::Malformed("unknown error code")),
        })
    }
}

impl Exit {
    const SIZE: usize = 5;

    fn write(&self, w: &mut Writer<'_>) {
        let (kind, value) = match *self {
            Self::Code(code) => (0, code),
            Self::Signal(signal) => (1, signal),
        };
        w.u8(kind);
        w.i32(value);
    }

    fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        match (r.u8()?, r.i32()?) {
            (0, code) => Ok(Self::Code(code)),
            (1, signal) => Ok(Self::Signal(signal)),
            _ => Err(DecodeError::Malformed("unknown exit kind")),
        }
    }
}
