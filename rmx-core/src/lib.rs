//! The protocol's three parties as state machines without I/O: the daemon's
//! control thread, a session, and a client with a terminal.
//!
//! Each takes the packets of its peer through `process`, and the events of
//! its own side through the other methods; a session takes the requests of a
//! control connection handed over to it through `request`. What a call comes
//! to is its return value: the packets to send, already encoded, and the one
//! thing the caller does next. The caller owns the sockets, the PTY and the
//! terminal, and only carries that out.
//!
//! [`Conn`], behind the `std` feature, is the one thing here which reads and
//! writes: packets over a stream the caller brings.

#![cfg_attr(not(feature = "std"), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod client;
#[cfg(feature = "std")]
pub mod conn;
pub mod control;
pub mod session;
pub mod terminal;

use alloc::borrow::ToOwned as _;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use rmx_proto::{EncodeError, MAX_PAYLOAD, Packet, SessionAddr, daemon};

pub use self::client::Client;
#[cfg(feature = "std")]
pub use self::conn::Conn;
pub use self::control::Control;
pub use self::session::{ConnId, Session, Vt};

/// A session's address, kept: a [`SessionAddr`] borrows from its packet.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Addr {
    pub group: String,
    pub id: u32,
}

impl Addr {
    pub fn borrow(&self) -> SessionAddr<'_> {
        SessionAddr {
            group: &self.group,
            id: self.id,
        }
    }
}

impl From<SessionAddr<'_>> for Addr {
    fn from(addr: SessionAddr<'_>) -> Self {
        Self {
            group: addr.group.to_owned(),
            id: addr.id,
        }
    }
}

/// As the command line writes it: `group:id`.
impl fmt::Display for Addr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.group, self.id)
    }
}

/// Appends `packet` to `out`, encoded; nothing if it cannot be.
fn append<'a>(out: &mut Vec<u8>, packet: &impl Packet<'a>) -> Result<(), EncodeError> {
    let start = out.len();
    out.resize(start + rmx_proto::size(packet), 0);
    let encoded = rmx_proto::encode(packet, &mut out[start..]);
    if encoded.is_err() {
        out.truncate(start);
    }
    encoded.map(drop)
}

/// Appends `packet` to `out`, encoded.
///
/// Only a payload over the protocol's maximum fails to encode, and nothing
/// rmx sends gets that large but a list of tens of thousands of sessions;
/// such a packet is left out.
fn push<'a>(out: &mut Vec<u8>, packet: &impl Packet<'a>) {
    let _ = append(out, packet);
}

/// Appends `bytes` to `out` as `Output` packets.
fn push_output(out: &mut Vec<u8>, bytes: &[u8]) {
    for chunk in bytes.chunks(MAX_PAYLOAD) {
        push(out, &daemon::SessionMessage::Output(chunk));
    }
}
