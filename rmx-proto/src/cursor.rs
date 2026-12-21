//! Reading and writing the protocol's primitive types. Integers are little
//! endian; byte strings are preceded by their length as a `u32`.

use crate::DecodeError;

/// Reads from a packet's payload.
pub struct Reader<'a> {
    buf: &'a [u8],
}

impl<'a> Reader<'a> {
    pub(crate) fn new(buf: &'a [u8]) -> Self {
        Self { buf }
    }

    pub(crate) fn remaining(&self) -> usize {
        self.buf.len()
    }

    /// Everything which has not been read yet.
    pub fn rest(&mut self) -> &'a [u8] {
        core::mem::take(&mut self.buf)
    }

    pub fn u8(&mut self) -> Result<u8, DecodeError> {
        self.array().map(u8::from_le_bytes)
    }

    pub fn u16(&mut self) -> Result<u16, DecodeError> {
        self.array().map(u16::from_le_bytes)
    }

    pub fn u32(&mut self) -> Result<u32, DecodeError> {
        self.array().map(u32::from_le_bytes)
    }

    pub fn i32(&mut self) -> Result<i32, DecodeError> {
        self.array().map(i32::from_le_bytes)
    }

    pub fn str(&mut self) -> Result<&'a str, DecodeError> {
        let len = self.u32()?;
        let bytes = self.take(len as usize)?;
        core::str::from_utf8(bytes).map_err(|_| DecodeError::Malformed("string is not UTF-8"))
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let (array, rest) = self.buf.split_first_chunk().ok_or(TRUNCATED)?;
        self.buf = rest;
        Ok(*array)
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], DecodeError> {
        let (bytes, rest) = self.buf.split_at_checked(len).ok_or(TRUNCATED)?;
        self.buf = rest;
        Ok(bytes)
    }
}

const TRUNCATED: DecodeError = DecodeError::Malformed("truncated");

/// Writes a packet into a buffer of exactly the packet's size.
///
/// Writing past the end panics: it means a [`Codec::payload_size`] does not
/// match its [`Codec::write`].
///
/// [`Codec::payload_size`]: crate::codec::Codec::payload_size
/// [`Codec::write`]: crate::codec::Codec::write
pub struct Writer<'a> {
    buf: &'a mut [u8],
}

impl<'a> Writer<'a> {
    pub(crate) fn new(buf: &'a mut [u8]) -> Self {
        Self { buf }
    }

    pub(crate) fn remaining(&self) -> usize {
        self.buf.len()
    }

    pub fn bytes(&mut self, bytes: &[u8]) {
        let (dst, rest) = core::mem::take(&mut self.buf).split_at_mut(bytes.len());
        dst.copy_from_slice(bytes);
        self.buf = rest;
    }

    pub fn u8(&mut self, value: u8) {
        self.bytes(&value.to_le_bytes());
    }

    pub fn u16(&mut self, value: u16) {
        self.bytes(&value.to_le_bytes());
    }

    pub fn u32(&mut self, value: u32) {
        self.bytes(&value.to_le_bytes());
    }

    pub fn i32(&mut self, value: i32) {
        self.bytes(&value.to_le_bytes());
    }

    pub fn str(&mut self, value: &str) {
        // A length beyond `u32` is beyond `MAX_PAYLOAD` too; `encode` has
        // already rejected the packet.
        self.u32(value.len() as u32);
        self.bytes(value.as_bytes());
    }
}

/// Encoded size of a string.
pub(crate) const fn str_size(value: &str) -> usize {
    4 + value.len()
}
