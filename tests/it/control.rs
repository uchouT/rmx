//! The sessions as the control thread has them.

use rmx_core::Control;
use rmx_core::control::Step;
use rmx_proto::client::{ControlMessage, Directory, Size};
use rmx_proto::{Place, Scope, SessionAddr};

use crate::oracle::encode;

#[test]
fn a_killed_session_keeps_its_id_until_it_exits() {
    let mut control = Control::default();
    assert_eq!(start(&mut control), 0);
    assert_eq!(start(&mut control), 1);

    let kill = encode(&ControlMessage::Kill(Scope::Group("g")));
    let Step::Kill { addrs } = control.process(&kill).then else {
        panic!("not a kill");
    };
    assert_eq!(addrs, [0, 1].map(g));
    // Nothing is left to kill.
    assert!(matches!(control.process(&kill).then, Step::Next));

    assert_eq!(start(&mut control), 2);
    for id in 0..3 {
        assert!(!control.is_empty());
        control.exited(g(id));
    }
    assert!(control.is_empty());
}

#[test]
fn a_created_session_is_not_the_one_used_last() {
    let mut control = Control::default();
    assert_eq!(start(&mut control), 0);
    let create = encode(&ControlMessage::Create {
        group: "g",
        size: Size::default(),
        dir: Directory::Home,
        env: b"",
    });
    let Step::Create { addr, .. } = control.process(&create).then else {
        panic!("not created");
    };
    assert_eq!(addr, g(1));
    assert_eq!(attach(&mut control, Place::Last("g")), 0);
    // It is there all the same.
    let one = Place::At(Scope::Session(g(1)));
    assert_eq!(attach(&mut control, one), 1);
}

fn g(id: u32) -> SessionAddr<'static> {
    SessionAddr { group: "g", id }
}

/// Starts a session in the group, and returns its id.
fn start(control: &mut Control) -> u32 {
    attach(control, Place::New("g"))
}

/// Attaches to the place, and returns the id of the session there.
fn attach(control: &mut Control, place: Place<'_>) -> u32 {
    let attach = encode(&ControlMessage::Attach {
        place,
        size: Size::default(),
        dir: Directory::Home,
        env: b"",
    });
    match control.process(&attach).then {
        Step::Attach { addr, .. } => addr.id,
        _ => panic!("not attached"),
    }
}
