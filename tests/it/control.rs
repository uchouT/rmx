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

fn g(id: u32) -> SessionAddr<'static> {
    SessionAddr { group: "g", id }
}

/// Starts a session in the group, and returns its id.
fn start(control: &mut Control) -> u32 {
    let attach = encode(&ControlMessage::Attach {
        place: Place::New("g"),
        size: Size::default(),
        dir: Directory::Home,
        env: b"",
    });
    match control.process(&attach).then {
        Step::Attach { addr, .. } => addr.id,
        _ => panic!("not attached"),
    }
}
