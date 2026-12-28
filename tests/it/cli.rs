//! What the user of a terminal sees.
//!
//! The shell echoes what is typed, so what a test waits for is never in what
//! it types: `$((1+1))` shows as `2` only once the shell ran it.

use rmx_proto::client::{ControlMessage, Directory, SessionMessage, Size};
use rmx_proto::daemon::{self, Error};
use rmx_proto::{Place, Scope, SessionAddr};

use crate::term::{RMX, Rmx, eventually};

#[test]
fn a_session_outlives_its_terminal() {
    let rmx = Rmx::new();
    let mut term = rmx.attach("work");
    term.input("echo first-$((1+1))\r");
    term.expect("first-2");
    term.input("\x02d");
    term.expect("[detached from work:0]");
    assert_eq!(rmx.run(&["ls"]), "work:0\t\n");

    rmx.run(&["send", "work:0", "echo second-$((1+1))\r"]);
    eventually(|| rmx.run(&["history", "work:0"]).contains("second-2"));
    rmx.run(&["rename", "work:0", "main"]);
    assert_eq!(rmx.run(&["ls"]), "work:0\tmain\n");

    let mut term = rmx.attach("work");
    term.expect("first-2");
    term.expect("second-2");
    term.input(&format!("{RMX} rename mine\r"));
    eventually(|| rmx.run(&["ls"]) == "work:0\tmine\n");
}

#[test]
fn what_a_program_made_of_its_terminal_is_there_again() {
    let rmx = Rmx::new();
    let mut term = rmx.attach("g");
    term.input(r"printf '\033]2;t\a\033]7;file://h/d\a\033]10;#010203\a\033]11;#040506\a'");
    term.input(r"; printf '\033]12;#070809\aset-%d' $((1+1))");
    term.input("\r");
    term.expect("set-2");
    term.input("\x02d");
    term.expect("[detached from g:0]");

    rmx.attach("g").expect(concat!(
        "\x1b]2;t\x1b\\",
        "\x1b]7;file://h/d\x1b\\",
        "\x1b]10;rgb:01/02/03\x1b\\",
        "\x1b]11;rgb:04/05/06\x1b\\",
        "\x1b]12;rgb:07/08/09\x1b\\",
    ));
}

#[test]
fn the_end_of_a_session_leads_to_the_one_used_last_and_in_the_end_nowhere() {
    let rmx = Rmx::new();
    let mut term = rmx.attach("g");
    term.input("echo zero-$((1+1))\r");
    term.expect("zero-2");
    term.input("\x02cecho one-$((1+1))\r");
    term.expect("one-2");
    term.input("\x02cexit\r");
    term.expect("one-2");
    term.input("exit\r");
    term.expect("zero-2");
    term.input("exit 3\r");
    term.expect("[g:0 exited with status 3]");
    // The daemon goes with the last session.
    eventually(|| !rmx.socket().exists());
    assert_eq!(rmx.run(&["ls"]), "");
}

#[test]
fn keys_typed_behind_a_move_go_where_it_leads() {
    let rmx = Rmx::new();
    let mut term = rmx.attach("g");
    // A move pressed during another, such as the first attach, is ignored.
    term.input("echo here-$((1+1))\r");
    term.expect("here-2");
    for (key, session) in [("c", "g:1"), ("c", "g:2"), ("h", "g:1"), ("l", "g:2")] {
        term.input(&format!("\x02{key}echo {key}:$RMX_SESSION\r"));
        term.expect(&format!("{key}:{session}"));
    }
}

#[test]
fn attach_in_a_session_or_a_popup_moves_the_terminal() {
    let rmx = Rmx::new();
    for group in ["other", "popup"] {
        let mut term = rmx.attach(group);
        term.input(&format!("echo {group}-$((1+1))\r"));
        term.expect(&format!("{group}-2"));
    }
    let mut term = rmx.attach("g");
    term.input(&format!("{RMX} attach other\r"));
    term.expect("other-2");
    term.input("\x02s");
    term.expect("popup> ");
    term.input("$RMX attach popup\r");
    term.expect("popup-2");
    assert_eq!(
        rmx.run(&["ls", "--tree"]),
        "g\n└── g:0\t\nother\n└── other:0\t\npopup\n└── popup:0\t\n"
    );
}

#[test]
fn a_session_is_created_without_a_terminal_and_moves_none() {
    let rmx = Rmx::new();
    // Starts the daemon.
    assert_eq!(rmx.run(&["create", "build"]), "build:0\n");
    rmx.run(&["send", "build:0", "stty size; echo made-$((1+1))\r"]);
    eventually(|| rmx.run(&["history", "build:0"]).contains("made-2"));
    assert!(rmx.run(&["history", "build:0"]).contains("24 80"));

    let mut term = rmx.attach("work");
    term.input(&format!("{RMX} c build; echo in-$RMX_SESSION\r"));
    term.expect("build:1");
    term.expect("in-work:0");
    assert_eq!(rmx.run(&["ls"]), "build:0\t\nbuild:1\t\nwork:0\t\n");
}

#[test]
fn a_session_which_ends_under_a_popup_leads_to_the_next() {
    let rmx = Rmx::new();
    let mut term = rmx.attach("g");
    term.input("echo here-$((1+1))\r");
    term.expect("here-2");
    term.input("\x02cecho there-$((1+1))\r");
    term.expect("there-2");
    term.input("\x02s");
    term.expect("popup> ");
    // Until the session is gone, and has said so.
    term.input("$RMX kill g:1; while $RMX ls | grep g:1; do sleep 0.1; done\r");
    term.expect("here-2");
}

#[test]
fn a_killed_group_is_gone_at_once_and_leads_nowhere() {
    let rmx = Rmx::new();
    let _other = rmx.attach("other");
    let mut term = rmx.attach("g");
    // Outlives the hangup for a while.
    term.input("trap '' HUP; echo zero-$((1+1)); exec sleep 60\r");
    term.expect("zero-2");
    term.input("\x02cecho one-$((1+1))\r");
    term.expect("one-2");

    eventually(|| rmx.run(&["ls"]).contains("other:0"));
    rmx.run(&["kill", "g"]);
    assert_eq!(rmx.run(&["ls"]), "other:0\t\n");
    term.expect("[g:1 ");
}

#[test]
fn terminals_share_a_session_and_the_one_typed_in_sets_its_size() {
    let rmx = Rmx::new();
    // Both may start the daemon, and the group.
    let (mut a, mut b) = (rmx.attach("g"), rmx.attach("g"));
    a.input("echo both-$((1+1))\r");
    a.expect("both-2");
    b.expect("both-2");
    assert_eq!(rmx.run(&["ls"]), "g:0\t\n");

    b.resize(100, 30);
    b.input("until stty size | grep '30 100'; do sleep 0.1; done\r");
    b.expect("30 100\r\n");
    a.input("stty size\r");
    a.expect("24 80\r\n");
}

#[test]
fn a_program_which_asked_for_size_reports_hears_of_another_leader() {
    let rmx = Rmx::new();
    let mut a = rmx.attach("g");
    a.input("printf '\\033[?2048h'; cat\r");
    a.expect("\x1b[?2048h");

    let b = rmx.attach("g");
    b.resize(100, 30);
    b.input("x");
    a.expect("[48;30;100;0;0t");
    drop(b);
    a.expect("[48;24;80;0;0t");
}

#[test]
fn a_shell_takes_over_the_environment_of_the_terminal_typed_in() {
    let rmx = Rmx::new();
    let desk = [("DISPLAY", ":0"), ("SSH_AUTH_SOCK", "/desk")];
    let ssh = [
        ("SSH_AUTH_SOCK", "/it's $HOME"),
        ("RMX_TRACK_ENV", "FOO, BAR"),
        ("BAR", "bar"),
    ];
    let show = r#"echo "$DISPLAY|$SSH_AUTH_SOCK|$BAR|$TERM.""#;
    let take_over = format!("eval \"$({RMX} env)\"; {show}\r");

    let mut desk = rmx.attach_in(&desk, "g");
    desk.input(&format!("{show}\r"));
    desk.expect(":0|/desk||xterm-256color.");
    let mut ssh = rmx.attach_in(&ssh, "g");
    ssh.input(&take_over);
    ssh.expect("|/it's $HOME|bar|xterm-256color.");
    desk.input(&take_over);
    desk.expect(":0|/desk|bar|xterm-256color.");

    // Without a terminal, there is nothing to take over.
    for term in [ssh, desk] {
        term.input("\x02d");
        drop(term);
    }
    eventually(|| rmx.run(&["env", "g:0"]).is_empty());
}

#[test]
fn a_session_has_no_variable_its_client_does_not_have() {
    let rmx = Rmx::new();
    let desk = [("DISPLAY", ":0"), ("SSH_AUTH_SOCK", "/desk")];
    // Starts the daemon, which has them from then on.
    rmx.run_in(&desk, &["create", "desk"]);
    rmx.run_in(&[("SSH_AUTH_SOCK", "/ssh")], &["create", "ssh"]);
    rmx.run(&["send", "ssh:0", "echo \"[$DISPLAY|$SSH_AUTH_SOCK]\"\r"]);
    eventually(|| rmx.run(&["history", "ssh:0"]).contains("[|/ssh]"));
}

#[test]
fn packets_behind_an_attach_reach_the_session() {
    let rmx = Rmx::new();
    let _term = rmx.attach("g");
    eventually(|| rmx.run(&["ls"]) == "g:0\t\n");

    let mut conn = rmx.connect();
    let addr = SessionAddr { group: "g", id: 0 };
    conn.send(&ControlMessage::Attach {
        place: Place::At(Scope::Session(addr)),
        size: Size::default(),
        dir: Directory::Home,
        env: b"",
    })
    .unwrap();
    conn.send(&SessionMessage::Input(b"echo in-$((1+1))\r"))
        .unwrap();
    conn.flush().unwrap();
    eventually(|| rmx.run(&["history", "g:0"]).contains("in-2"));
}

#[test]
fn a_packet_out_of_place_is_answered_and_closes_its_connection() {
    let rmx = Rmx::new();
    let _term = rmx.attach("g");
    eventually(|| rmx.run(&["ls"]) == "g:0\t\n");

    let mut conn = rmx.connect();
    conn.send(&SessionMessage::Pause).unwrap();
    conn.flush().unwrap();
    while conn.fill().unwrap() > 0 {}
    let error = Error::Unsupported { packet_type: 0x13 };
    let answer = daemon::ControlMessage::Error(error);
    assert_eq!(conn.recv(), Ok(Some(answer)));
    assert_eq!(rmx.run(&["ls"]), "g:0\t\n");
}
