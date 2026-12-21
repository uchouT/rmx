//! Packets over a byte stream.

use std::io::{self, ErrorKind, Read, Write};

use rmx_proto::{DecodeError, EncodeError, Packet};

const READ_CHUNK: usize = 64 * 1024;
/// How much room an empty buffer keeps. More goes back, so that a burst does
/// not hold on to memory for as long as the connection lives.
const KEPT: usize = 1024 * 1024;

/// A stream and the bytes in flight on it: those received which are not a
/// whole packet yet, and those queued which the stream has not taken yet.
///
/// The stream may be blocking or not; `Conn` only ever makes one attempt and
/// reports `WouldBlock` like any other outcome.
pub struct Conn<S> {
    stream: S,
    received: Vec<u8>,
    /// Start of the packets in `received` which were not handed out yet.
    unread: usize,
    /// End of what was read into `received`. Past it is room for the next
    /// read, zeroed once rather than for every read.
    filled: usize,
    queued: Vec<u8>,
    /// Start of the bytes in `queued` which the stream has not taken yet.
    unsent: usize,
}

impl<S> Conn<S> {
    pub fn new(stream: S) -> Self {
        Self {
            stream,
            received: Vec::new(),
            unread: 0,
            filled: 0,
            queued: Vec::new(),
            unsent: 0,
        }
    }

    pub fn stream(&self) -> &S {
        &self.stream
    }

    pub fn stream_mut(&mut self) -> &mut S {
        &mut self.stream
    }

    /// Queues `msg`; [`flush`](Self::flush) sends it.
    pub fn send<'a>(&mut self, msg: &impl Packet<'a>) -> Result<(), EncodeError> {
        self.compact();
        crate::append(&mut self.queued, msg)
    }

    /// Queues a packet which is encoded already.
    pub fn send_raw(&mut self, packet: &[u8]) {
        self.compact();
        self.queued.extend_from_slice(packet);
    }

    /// Drops the queued bytes the stream took, once they are most of the
    /// queue: what is kept is never much more than the backlog.
    fn compact(&mut self) {
        if self.unsent > self.queued.len() / 2 {
            self.queued.drain(..self.unsent);
            self.unsent = 0;
        }
    }

    /// Number of queued bytes the stream has not taken yet.
    pub fn backlog(&self) -> usize {
        self.queued.len() - self.unsent
    }

    /// The next received packet as it came, if all of it is here.
    pub fn raw(&self) -> Result<Option<&[u8]>, DecodeError> {
        rmx_proto::next_packet(&self.received[self.unread..self.filled])
    }

    /// Drops the next received packet: the one [`peek`](Self::peek) shows.
    pub fn skip(&mut self) {
        if let Ok(Some(packet)) = self.raw() {
            self.unread += packet.len();
        }
    }

    /// What [`recv`](Self::recv) would return, without taking it.
    pub fn peek<'a, M: Packet<'a>>(&'a self) -> Result<Option<M>, DecodeError> {
        self.raw()?.map(rmx_proto::decode).transpose()
    }

    /// The next received message, or `None` until more bytes are
    /// [`fill`](Self::fill)ed in.
    pub fn recv<'a, M: Packet<'a>>(&'a mut self) -> Result<Option<M>, DecodeError> {
        let Some(packet) = rmx_proto::next_packet(&self.received[self.unread..self.filled])? else {
            return Ok(None);
        };
        self.unread += packet.len();
        rmx_proto::decode(packet).map(Some)
    }
}

impl<S: Read> Conn<S> {
    /// Reads from the stream once. `Ok(0)` means the peer closed it.
    pub fn fill(&mut self) -> io::Result<usize> {
        if self.unread > 0 {
            self.received.copy_within(self.unread..self.filled, 0);
            self.filled -= self.unread;
            self.unread = 0;
        }
        if self.filled == 0 && self.received.len() > KEPT {
            self.received.truncate(KEPT);
            self.received.shrink_to_fit();
        }

        let room = self.filled + READ_CHUNK;
        if self.received.len() < room {
            self.received.resize(room, 0);
        }
        let read = self.stream.read(&mut self.received[self.filled..]);
        self.filled += *read.as_ref().unwrap_or(&0);
        read
    }
}

impl<S: Write> Conn<S> {
    /// Writes queued bytes until none are left, which returns `true`, or the
    /// stream would block, which returns `false`.
    pub fn flush(&mut self) -> io::Result<bool> {
        while self.unsent < self.queued.len() {
            match self.stream.write(&self.queued[self.unsent..]) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(n) => self.unsent += n,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(false),
                Err(e) => return Err(e),
            }
        }
        self.queued.clear();
        self.queued.shrink_to(KEPT);
        self.unsent = 0;
        Ok(true)
    }
}
