//! What holds for any bytes: each function panics if it does not. The tests
//! call them with chosen bytes, `tests/fuzz` with random ones.

use std::io::{self, Read};

use rmx_core::Conn;
use rmx_core::terminal::Input;
use rmx_proto::{Packet, VERSION, client, daemon};

/// A packet's type and payload: what decodes is the same message once it was
/// encoded and decoded again.
pub fn packet(bytes: &[u8]) {
    let [packet_type, payload @ ..] = bytes else {
        return;
    };
    let mut packet = vec![VERSION, *packet_type];
    packet.extend((payload.len() as u32).to_le_bytes());
    packet.extend(payload);

    macro_rules! round_trip {
        ($($message:ty),*) => {$(
            if let Ok(message) = rmx_proto::decode::<$message>(&packet) {
                assert_eq!(rmx_proto::decode(&encode(&message)), Ok(message));
            }
        )*};
    }
    round_trip!(
        client::ControlMessage,
        client::SessionMessage,
        daemon::ControlMessage,
        daemon::SessionMessage
    );
}

/// A stream: its packets are the same however it is cut into reads.
pub fn stream(bytes: &[u8]) {
    let (mut packets, mut rest) = (Vec::new(), bytes);
    while let Ok(Some(packet)) = rmx_proto::next_packet(rest) {
        packets.push(packet);
        rest = &rest[packet.len()..];
    }
    for read in [1, 7, usize::MAX] {
        let mut conn = Conn::new(Cut { bytes, read });
        let mut received = Vec::new();
        while conn.fill().is_ok_and(|n| n > 0) {
            while let Ok(Some(packet)) = conn.raw() {
                received.push(packet.to_vec());
                conn.skip();
            }
        }
        assert_eq!(received, packets, "in reads of {read}");
    }
}

/// What a terminal sends: it is taken apart without losing any of it.
pub fn input(mut bytes: &[u8]) {
    while !bytes.is_empty() {
        let before = bytes;
        let (_, taken) = Input::take(&mut bytes);
        assert!(!taken.is_empty());
        assert_eq!(before.split_at(taken.len()), (taken, bytes));
    }
}

pub fn encode<'a>(message: &impl Packet<'a>) -> Vec<u8> {
    let mut packet = vec![0; rmx_proto::size(message)];
    let written = rmx_proto::encode(message, &mut packet);
    assert_eq!(written, Ok(packet.len()));
    packet
}

/// Hands out at most `read` bytes at a time.
struct Cut<'a> {
    bytes: &'a [u8],
    read: usize,
}

impl Read for Cut<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = self.read.min(buf.len());
        self.bytes.read(&mut buf[..len])
    }
}
