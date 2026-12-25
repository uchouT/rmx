//! What a client makes of packets which cross each other: moves another
//! session answers late, or not at all. Over a socket these are races.

use rmx_core::Client;
use rmx_core::client::{Link, Move, Outcome, Step};
use rmx_proto::client::{SessionMessage, Size};
use rmx_proto::daemon::{self, ControlMessage, Error, Exit};
use rmx_proto::{Packet, Place, Scope, SessionAddr};

use crate::oracle::encode;

const G0: ControlMessage<'_> = attached(0);
const G1: ControlMessage<'_> = attached(1);
const REFUSED: ControlMessage<'_> = ControlMessage::Error(Error::NoSession);
const EXITED: daemon::SessionMessage<'_> = daemon::SessionMessage::Exited(Exit::Code(0));

const fn attached(id: u32) -> ControlMessage<'static> {
    let addr = SessionAddr { group: "g", id };
    ControlMessage::Attached { addr, name: "" }
}

#[test]
fn what_is_typed_during_a_move_goes_where_it_ends() {
    for answer in [G1, REFUSED] {
        let mut wire = Wire::attached();
        wire.press(Move::NewSession);
        wire.input(b"ls\r");
        assert_eq!(wire.session, b"");
        wire.receive(Link::Pending, &answer);
        assert_eq!(wire.session, encode(&SessionMessage::Input(b"ls\r")));
    }
}

#[test]
fn a_session_which_ends_during_a_move_ends_the_client_only_if_the_move_fails() {
    for (answer, over) in [(G1, false), (REFUSED, true)] {
        let mut wire = Wire::attached();
        wire.press(Move::NewSession);
        wire.receive(Link::Session, &EXITED);
        assert!(!wire.over);
        wire.receive(Link::Pending, &answer);
        assert_eq!(wire.over, over);
    }
}

#[test]
fn what_the_terminal_sends_on_its_own_is_a_report() {
    let mut wire = Wire::attached();
    wire.input(b"a\x1b[Ib");
    let sent = [
        encode(&SessionMessage::Input(b"a")),
        encode(&SessionMessage::Report(b"\x1b[I")),
        encode(&SessionMessage::Input(b"b")),
    ];
    assert_eq!(wire.session, sent.concat());
}

/// A client, and what it sent on its connections.
struct Wire {
    client: Client,
    session: Vec<u8>,
    pending: Vec<u8>,
    over: bool,
}

impl Wire {
    /// Attached to `g:0`, with nothing sent since.
    fn attached() -> Self {
        let mut client = Client::new(Size::default(), Vec::new());
        client.attach(Place::At(Scope::Group("g")), None).unwrap();
        let mut wire = Self {
            client,
            session: Vec::new(),
            pending: Vec::new(),
            over: false,
        };
        wire.receive(Link::Pending, &G0);
        wire
    }

    fn press(&mut self, to: Move) {
        self.pending = self.client.step(to).unwrap();
    }

    fn input(&mut self, bytes: &[u8]) {
        self.session.extend(self.client.input(bytes));
    }

    /// Does what a caller has to do with a packet of the daemon.
    fn receive<'a>(&mut self, link: Link, message: &impl Packet<'a>) {
        let packet = encode(message);
        let Outcome { send, then, .. } = self.client.process(link, &packet);
        match link {
            Link::Session => self.session.extend(send),
            Link::Pending => self.pending = send,
        }
        match then {
            Step::Next => {}
            Step::Connect(send) => self.pending = send,
            Step::Attached => self.session = std::mem::take(&mut self.pending),
            Step::Abandon(send) => self.session.extend(send),
            Step::End(_) => self.over = true,
        }
    }
}
