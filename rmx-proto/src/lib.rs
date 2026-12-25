//! The packets exchanged over `rmx.sock` and their encoding, as specified in
//! `PROTOCOL.md`. No I/O.
//!
//! Each direction has a kind of message for each kind of connection: a
//! control connection carries requests and their answers, a session
//! connection a terminal's packets and the session's output. Decoded messages
//! borrow from the buffer they were read from.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod client;
pub mod daemon;

mod cursor;
mod error;
mod frame;

pub use self::error::{DecodeError, EncodeError};
pub use self::frame::{MAX_PACKET, MAX_PAYLOAD, decode, encode, next_packet, size};

use self::codec::Codec;
use self::cursor::{Reader, Writer, str_size};

/// The protocol version, sent in every packet.
pub const VERSION: u8 = 2;

/// A session: its group and its id within the group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionAddr<'a> {
    pub group: &'a str,
    pub id: u32,
}

/// A session, or a whole group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope<'a> {
    Session(SessionAddr<'a>),
    Group(&'a str),
}

/// How to find a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place<'a> {
    /// The session with this address, which must exist; or the group's most
    /// recently used one, or a new one if it has none.
    At(Scope<'a>),
    /// The group's most recently used one, which must exist.
    Last(&'a str),
    /// A new one in the group.
    New(&'a str),
}

/// A message which travels as one packet: what [`encode`] and [`decode`]
/// take.
pub trait Packet<'a>: Codec<'a> {}

mod codec {
    use crate::{DecodeError, Reader, Writer};

    /// How a message is written as a packet's payload, and read back;
    /// [`encode`](crate::encode) and [`decode`](crate::decode) add and check
    /// the header.
    pub trait Codec<'a>: Sized {
        fn packet_type(&self) -> u8;
        /// Exactly the number of bytes [`write`](Self::write) writes.
        fn payload_size(&self) -> usize;
        fn write(&self, w: &mut Writer<'_>);
        fn read(packet_type: u8, r: &mut Reader<'a>) -> Result<Self, DecodeError>;
    }
}

impl<'a> SessionAddr<'a> {
    fn size(&self) -> usize {
        str_size(self.group) + 4
    }

    fn write(&self, w: &mut Writer<'_>) {
        w.str(self.group);
        w.u32(self.id);
    }

    fn read(r: &mut Reader<'a>) -> Result<Self, DecodeError> {
        Ok(Self {
            group: r.str()?,
            id: r.u32()?,
        })
    }
}

impl<'a> Scope<'a> {
    // `Place` has 1 and 3.
    const SESSION: u8 = 0;
    const GROUP: u8 = 2;

    fn size(&self) -> usize {
        1 + match self {
            Self::Session(addr) => addr.size(),
            Self::Group(group) => str_size(group),
        }
    }

    fn write(&self, w: &mut Writer<'_>) {
        match *self {
            Self::Session(addr) => {
                w.u8(Self::SESSION);
                addr.write(w);
            }
            Self::Group(group) => {
                w.u8(Self::GROUP);
                w.str(group);
            }
        }
    }

    fn read(r: &mut Reader<'a>) -> Result<Self, DecodeError> {
        let kind = r.u8()?;
        Self::read_kind(kind, r)
    }

    fn read_kind(kind: u8, r: &mut Reader<'a>) -> Result<Self, DecodeError> {
        Ok(match kind {
            Self::SESSION => Self::Session(SessionAddr::read(r)?),
            Self::GROUP => Self::Group(r.str()?),
            _ => return Err(DecodeError::Malformed("unknown scope or place")),
        })
    }
}

impl<'a> Place<'a> {
    const LAST: u8 = 1;
    const NEW: u8 = 3;

    fn size(&self) -> usize {
        match self {
            Self::At(scope) => scope.size(),
            Self::Last(group) | Self::New(group) => 1 + str_size(group),
        }
    }

    fn write(&self, w: &mut Writer<'_>) {
        match *self {
            Self::At(scope) => scope.write(w),
            Self::Last(group) => {
                w.u8(Self::LAST);
                w.str(group);
            }
            Self::New(group) => {
                w.u8(Self::NEW);
                w.str(group);
            }
        }
    }

    fn read(r: &mut Reader<'a>) -> Result<Self, DecodeError> {
        Ok(match r.u8()? {
            Self::LAST => Self::Last(r.str()?),
            Self::NEW => Self::New(r.str()?),
            kind => Self::At(Scope::read_kind(kind, r)?),
        })
    }
}
