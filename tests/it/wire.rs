//! The bytes on the socket, which programs other than rmx rely on, and what
//! is made of bytes nobody should send.

use std::fmt::Debug;

use rmx_proto::client::{self, Directory, Format, Size};
use rmx_proto::daemon::{self, Error, Exit, SessionInfo};
use rmx_proto::{Packet, Place, Scope, SessionAddr};

use crate::oracle;

const ADDR: SessionAddr<'_> = SessionAddr { group: "g", id: 2 };
const G2: &[u8] = b"\x01\0\0\0g\x02\0\0\0";
const SIZE: Size = Size {
    cols: 80,
    rows: 24,
    xpixel: 0x102,
    ypixel: 3,
};

#[test]
fn every_packet_has_its_bytes() {
    use client::ControlMessage as Request;
    let size = b"\x50\0\x18\0\x02\x01\x03\0";
    let attach = |place, dir, env| Request::Attach {
        place,
        size: SIZE,
        dir,
        env,
    };
    check(Request::List, 0x01, &[]);
    let name = "né";
    check(
        Request::Rename { addr: ADDR, name },
        0x02,
        &[G2, b"\x03\0\0\0n\xc3\xa9"],
    );
    let kill = Request::Kill(Scope::Session(ADDR));
    check(kill, 0x03, &[b"\0", G2]);
    let kill = Request::Kill(Scope::Group("g"));
    check(kill, 0x03, &[b"\x02\x01\0\0\0g"]);
    let bytes = b"ls\r";
    check(Request::Send { addr: ADDR, bytes }, 0x04, &[G2, bytes]);
    for (format, byte) in [(Format::Plain, 0), (Format::Vt, 1)] {
        let history = Request::History {
            addr: ADDR,
            format,
            scrollback: 256,
        };
        check(history, 0x05, &[G2, &[byte], b"\0\x01\0\0"]);
    }
    let place = Place::At(Scope::Session(ADDR));
    check(
        Request::Switch { addr: ADDR, place },
        0x06,
        &[G2, b"\0", G2],
    );
    check(
        attach(Place::Last("g"), Directory::Home, b""),
        0x07,
        &[b"\x01\x01\0\0\0g", size, b"\0"],
    );
    check(
        attach(Place::At(Scope::Group("g")), Directory::Path("/"), b"A=b\0"),
        0x07,
        &[b"\x02\x01\0\0\0g", size, b"\x01\x01\0\0\0/", b"A=b\0"],
    );
    check(
        attach(Place::New("g"), Directory::Of(ADDR), b"A\0"),
        0x07,
        &[b"\x03\x01\0\0\0g", size, b"\x02", G2, b"A\0"],
    );
    let create = Request::Create {
        group: "g",
        size: SIZE,
        dir: Directory::Path("/"),
        env: b"A=b\0",
    };
    check(
        create,
        0x08,
        &[b"\x01\0\0\0g", size, b"\x01\x01\0\0\0/", b"A=b\0"],
    );
    check(Request::Environment(ADDR), 0x09, &[G2]);

    use client::SessionMessage as Terminal;
    check(Terminal::Input(b"x"), 0x10, &[b"x"]);
    check(Terminal::Report(b"x"), 0x11, &[b"x"]);
    check(Terminal::Resize(SIZE), 0x12, &[size]);
    check(Terminal::Pause, 0x13, &[]);
    check(Terminal::Resume(SIZE), 0x14, &[size]);

    use daemon::ControlMessage as Answer;
    let name = "n";
    check(
        Answer::Attached { addr: ADDR, name },
        0x81,
        &[G2, b"\x01\0\0\0n"],
    );
    let session = SessionInfo { addr: ADDR, name };
    check(
        Answer::Sessions(vec![session, session]),
        0x82,
        &[b"\x02\0\0\0", G2, b"\x01\0\0\0n", G2, b"\x01\0\0\0n"],
    );
    check(Answer::Ok, 0x83, &[]);
    let errors = [
        (Error::Version, b"\x00\0\0\0\0"),
        (Error::NoGroup, b"\x01\0\0\0\0"),
        (Error::NoSession, b"\x02\0\0\0\0"),
        (Error::Invalid, b"\x03\0\0\0\0"),
        (Error::Spawn { errno: 2 }, b"\x04\x02\0\0\0"),
        (Error::Unsupported { packet_type: 9 }, b"\x05\x09\0\0\0"),
        (Error::NoClient, b"\x06\0\0\0\0"),
        (Error::Full, b"\x07\0\0\0\0"),
    ];
    for (error, bytes) in errors {
        check(Answer::Error(error), 0x84, &[bytes]);
        check(daemon::SessionMessage::Error(error), 0x84, &[bytes]);
    }
    check(Answer::Text(b"x"), 0x85, &[b"x"]);
    check(Answer::Created(ADDR), 0x86, &[G2]);
    check(Answer::Environment(b"A=b\0"), 0x87, &[b"A=b\0"]);

    use daemon::SessionMessage as Event;
    check(Event::Output(b"x"), 0x90, &[b"x"]);
    check(
        Event::Exited(Exit::Code(-1)),
        0xa0,
        &[b"\0\xff\xff\xff\xff"],
    );
    check(Event::Exited(Exit::Signal(9)), 0xa0, &[b"\x01\x09\0\0\0"]);
    check(Event::Go(place), 0xa1, &[b"\0", G2]);
}

/// `message` is the packet of this type and payload, and one a byte off is
/// refused or is another message, but does no harm.
fn check<'a, M: Packet<'a> + Debug>(message: M, packet_type: u8, payload: &[&[u8]]) {
    let payload = payload.concat();
    let header = [2, packet_type, payload.len() as u8, 0, 0, 0];
    let packet = [&header[..], &payload].concat();
    assert_eq!(oracle::encode(&message), packet, "{message:?}");
    near(&[&[packet_type], &payload[..]].concat(), oracle::packet);
}

#[test]
fn a_stream_is_the_same_packets_however_it_is_cut() {
    let input = oracle::encode(&client::SessionMessage::Input(b"keys"));
    let pause = oracle::encode(&client::SessionMessage::Pause);
    let packets = [input, pause].concat().repeat(3);
    let unfinished = b"\x02\x10\x04\0\0\0ke";
    let too_large = b"\x02\x10\xff\xff\xff\xff";
    oracle::stream(&[&packets, &unfinished[..]].concat());
    oracle::stream(&[&packets, &too_large[..], &packets].concat());
}

#[test]
fn whatever_a_terminal_sends_is_kept() {
    for sample in [
        "a\x1bb\x1bOPé",
        "\x1b[98;5:3u\x1b[27;5;98~",
        "\x1b[<35;1;1M\x1b[?1;2c\x1b[I",
        "\x1b]11;rgb:0/0/0\x1b\\\x1bP1$r\x07",
    ] {
        near(sample.as_bytes(), oracle::input);
    }
}

/// Holds `oracle` to `bytes`, to every beginning of them, and to them with
/// any one byte changed to any other.
fn near(bytes: &[u8], oracle: fn(&[u8])) {
    for end in 0..=bytes.len() {
        oracle(&bytes[..end]);
    }
    let mut changed = bytes.to_vec();
    for at in 0..bytes.len() {
        for byte in 0..=u8::MAX {
            changed[at] = byte;
            oracle(&changed);
        }
        changed[at] = bytes[at];
    }
}
