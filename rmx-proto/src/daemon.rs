//! What the daemon sends.

use alloc::vec::Vec;

use crate::cursor::str_size;
use crate::{Codec, DecodeError, Packet, Place, Reader, SessionAddr, Writer};

const ATTACHED: u8 = 0x81;
const SESSIONS: u8 = 0x82;
const OK: u8 = 0x83;
const ERROR: u8 = 0x84;
const TEXT: u8 = 0x85;
const CREATED: u8 = 0x86;
const ENVIRONMENT: u8 = 0x87;

const OUTPUT: u8 = 0x90;
const EXITED: u8 = 0xA0;
const GO: u8 = 0xA1;

/// An answer, on a control connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlMessage<'a> {
    /// The answer to an attach: the connection is a session connection of
    /// this session now. `name` is its display name.
    Attached {
        addr: SessionAddr<'a>,
        name: &'a str,
    },
    /// The answer to a list.
    Sessions(Vec<SessionInfo<'a>>),
    /// The answer to a rename, a kill, a send or a switch, and the end of the
    /// answer to a history.
    Ok,
    /// The answer to a request which did not work, or to a packet the daemon
    /// could not make sense of.
    Error(Error),
    /// Part of the answer to a history.
    Text(&'a [u8]),
    /// The answer to a create: the session it started.
    Created(SessionAddr<'a>),
    /// The leader's environment, for [`variables`](crate::client::variables).
    Environment(&'a [u8]),
}

/// The session's output and events, on a session connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionMessage<'a> {
    /// Bytes for the client's terminal: the screen after an attach or a
    /// resume, then the session's output as it is produced.
    Output(&'a [u8]),
    /// The session's process is gone, and the session with it. The daemon
    /// closes the connection next.
    Exited(Exit),
    /// Asks the client to attach to the place: someone switched it.
    Go(Place<'a>),
    /// The daemon could not make sense of a packet, and closes the connection
    /// next.
    Error(Error),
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
    #[error("the daemon could not parse the packet")]
    Invalid,
    #[error("starting the session failed (errno {errno})")]
    Spawn { errno: i32 },
    #[error("packet type {packet_type:#04x} is unknown, or not for this connection")]
    Unsupported { packet_type: u8 },
    #[error("no terminal is attached to the session")]
    NoClient,
    #[error("the session's process is not reading; its input is full")]
    Full,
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

impl<'a> Packet<'a> for ControlMessage<'a> {}

impl<'a> Codec<'a> for ControlMessage<'a> {
    fn packet_type(&self) -> u8 {
        match self {
            Self::Attached { .. } => ATTACHED,
            Self::Sessions(_) => SESSIONS,
            Self::Ok => OK,
            Self::Error(_) => ERROR,
            Self::Text(_) => TEXT,
            Self::Created(_) => CREATED,
            Self::Environment(_) => ENVIRONMENT,
        }
    }

    fn payload_size(&self) -> usize {
        match self {
            Self::Attached { addr, name } => addr.size() + str_size(name),
            Self::Sessions(sessions) => 4 + sessions.iter().map(SessionInfo::size).sum::<usize>(),
            Self::Ok => 0,
            Self::Error(_) => Error::SIZE,
            Self::Text(bytes) | Self::Environment(bytes) => bytes.len(),
            Self::Created(addr) => addr.size(),
        }
    }

    fn write(&self, w: &mut Writer<'_>) {
        match self {
            Self::Attached { addr, name } => {
                addr.write(w);
                w.str(name);
            }
            Self::Sessions(sessions) => {
                // As for strings, a count beyond `u32` cannot fit a packet.
                w.u32(sessions.len() as u32);
                for session in sessions {
                    session.write(w);
                }
            }
            Self::Ok => {}
            Self::Error(error) => error.write(w),
            Self::Text(bytes) | Self::Environment(bytes) => w.bytes(bytes),
            Self::Created(addr) => addr.write(w),
        }
    }

    fn read(packet_type: u8, r: &mut Reader<'a>) -> Result<Self, DecodeError> {
        Ok(match packet_type {
            ATTACHED => Self::Attached {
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
            CREATED => Self::Created(SessionAddr::read(r)?),
            ENVIRONMENT => Self::Environment(r.rest()),
            other => return Err(DecodeError::UnknownType(other)),
        })
    }
}

impl<'a> Packet<'a> for SessionMessage<'a> {}

impl<'a> Codec<'a> for SessionMessage<'a> {
    fn packet_type(&self) -> u8 {
        match self {
            Self::Output(_) => OUTPUT,
            Self::Exited(_) => EXITED,
            Self::Go(_) => GO,
            Self::Error(_) => ERROR,
        }
    }

    fn payload_size(&self) -> usize {
        match self {
            Self::Output(bytes) => bytes.len(),
            Self::Exited(_) => Exit::SIZE,
            Self::Go(place) => place.size(),
            Self::Error(_) => Error::SIZE,
        }
    }

    fn write(&self, w: &mut Writer<'_>) {
        match self {
            Self::Output(bytes) => w.bytes(bytes),
            Self::Exited(exit) => exit.write(w),
            Self::Go(place) => place.write(w),
            Self::Error(error) => error.write(w),
        }
    }

    fn read(packet_type: u8, r: &mut Reader<'a>) -> Result<Self, DecodeError> {
        Ok(match packet_type {
            OUTPUT => Self::Output(r.rest()),
            EXITED => Self::Exited(Exit::read(r)?),
            GO => Self::Go(Place::read(r)?),
            ERROR => Self::Error(Error::read(r)?),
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

    const VERSION: u8 = 0;
    const NO_GROUP: u8 = 1;
    const NO_SESSION: u8 = 2;
    const INVALID: u8 = 3;
    const SPAWN: u8 = 4;
    const UNSUPPORTED: u8 = 5;
    const NO_CLIENT: u8 = 6;
    const FULL: u8 = 7;

    fn write(&self, w: &mut Writer<'_>) {
        let (code, detail) = match *self {
            Self::Version => (Self::VERSION, 0),
            Self::NoGroup => (Self::NO_GROUP, 0),
            Self::NoSession => (Self::NO_SESSION, 0),
            Self::Invalid => (Self::INVALID, 0),
            Self::Spawn { errno } => (Self::SPAWN, errno),
            Self::Unsupported { packet_type } => (Self::UNSUPPORTED, packet_type.into()),
            Self::NoClient => (Self::NO_CLIENT, 0),
            Self::Full => (Self::FULL, 0),
        };
        w.u8(code);
        w.i32(detail);
    }

    fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let (code, detail) = (r.u8()?, r.i32()?);
        Ok(match code {
            Self::VERSION => Self::Version,
            Self::NO_GROUP => Self::NoGroup,
            Self::NO_SESSION => Self::NoSession,
            Self::INVALID => Self::Invalid,
            Self::SPAWN => Self::Spawn { errno: detail },
            Self::UNSUPPORTED => Self::Unsupported {
                packet_type: u8::try_from(detail)
                    .map_err(|_| DecodeError::Malformed("no such packet type"))?,
            },
            Self::NO_CLIENT => Self::NoClient,
            Self::FULL => Self::Full,
            _ => return Err(DecodeError::Malformed("unknown error code")),
        })
    }
}

impl Exit {
    const SIZE: usize = 5;

    const CODE: u8 = 0;
    const SIGNAL: u8 = 1;

    fn write(&self, w: &mut Writer<'_>) {
        let (kind, value) = match *self {
            Self::Code(code) => (Self::CODE, code),
            Self::Signal(signal) => (Self::SIGNAL, signal),
        };
        w.u8(kind);
        w.i32(value);
    }

    fn read(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        match (r.u8()?, r.i32()?) {
            (Self::CODE, code) => Ok(Self::Code(code)),
            (Self::SIGNAL, signal) => Ok(Self::Signal(signal)),
            _ => Err(DecodeError::Malformed("unknown exit kind")),
        }
    }
}
