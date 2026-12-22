//! A packet is a header followed by its payload:
//! `[version: u8][type: u8][length: u32][payload: length bytes]`.

use crate::{DecodeError, EncodeError, Packet, Reader, VERSION, Writer};

const HEADER_SIZE: usize = 6;

/// The largest payload a packet may have.
pub const MAX_PAYLOAD: usize = 1 << 20;
/// The largest packet: a header and the largest payload.
pub const MAX_PACKET: usize = HEADER_SIZE + MAX_PAYLOAD;

/// The complete packet at the start of `bytes`, or `None` if more bytes have
/// to arrive first. Pass it to [`decode`], then drop its bytes from the buffer.
pub fn next_packet(bytes: &[u8]) -> Result<Option<&[u8]>, DecodeError> {
    let Some(&[_version, _type, l0, l1, l2, l3]) = bytes.first_chunk() else {
        return Ok(None);
    };
    let len = u32::from_le_bytes([l0, l1, l2, l3]);
    if len as usize > MAX_PAYLOAD {
        return Err(DecodeError::TooLarge(len));
    }
    Ok(bytes.get(..HEADER_SIZE + len as usize))
}

/// Size of the packet [`encode`] writes for `msg`.
pub fn size<'a>(msg: &impl Packet<'a>) -> usize {
    HEADER_SIZE + msg.payload_size()
}

/// Writes `msg` to the start of `dst` as one packet and returns the packet's
/// size.
pub fn encode<'a>(msg: &impl Packet<'a>, dst: &mut [u8]) -> Result<usize, EncodeError> {
    let payload = msg.payload_size();
    if payload > MAX_PAYLOAD {
        return Err(EncodeError::TooLarge(payload));
    }
    let needed = HEADER_SIZE + payload;
    let dst = dst
        .get_mut(..needed)
        .ok_or(EncodeError::BufferTooSmall { needed })?;

    let mut w = Writer::new(dst);
    w.u8(VERSION);
    w.u8(msg.packet_type());
    w.u32(payload as u32);
    msg.write(&mut w);
    debug_assert_eq!(w.remaining(), 0, "payload_size does not match write");
    Ok(needed)
}

/// Decodes `packet`, which must be exactly one packet; see [`next_packet`].
pub fn decode<'a, M: Packet<'a>>(packet: &'a [u8]) -> Result<M, DecodeError> {
    let mut r = Reader::new(packet);
    let (version, packet_type, len) = (r.u8()?, r.u8()?, r.u32()?);
    if version != VERSION {
        return Err(DecodeError::Version(version));
    }
    if len as usize != r.remaining() {
        return Err(DecodeError::Malformed("length does not match the packet"));
    }
    let msg = M::read(packet_type, &mut r)?;
    if r.remaining() != 0 {
        return Err(DecodeError::Malformed("trailing bytes"));
    }
    Ok(msg)
}
