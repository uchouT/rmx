//! The packets exchanged over `rmx.sock` and their encoding, as specified in
//! `PROTOCOL.md`. No I/O.
//!
//! Each direction has one kind of message. Decoded messages borrow from the
//! buffer they were read from.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod client;
pub mod server;

mod cursor;
mod error;
mod frame;

pub use self::cursor::{Reader, Writer};
pub use self::error::{DecodeError, EncodeError};
pub use self::frame::{MAX_PAYLOAD, decode, encode, next_packet, size};

/// The protocol version, sent in every packet.
pub const VERSION: u8 = 1;

/// A session: its group and its id within the group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionAddr<'a> {
    pub group: &'a str,
    pub id: u32,
}

/// What travels as one packet. Implementations describe the payload;
/// [`encode`] and [`decode`] add and check the header.
pub trait Packet<'a>: Sized {
    fn packet_type(&self) -> u8;
    /// Exactly the number of bytes [`write`](Self::write) writes.
    fn payload_size(&self) -> usize;
    fn write(&self, w: &mut Writer<'_>);
    fn read(packet_type: u8, r: &mut Reader<'a>) -> Result<Self, DecodeError>;
}

impl<'a> SessionAddr<'a> {
    fn size(&self) -> usize {
        cursor::str_size(self.group) + 4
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
