//! rmx as its user has it: its commands, and a terminal it runs in.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use pty_process::Size;
use pty_process::blocking::Pty;
use rmx_core::Conn;
use tempfile::TempDir;

pub const RMX: &str = env!("CARGO_BIN_EXE_rmx");
/// Longer than anything here takes, even on a busy machine.
const PATIENCE: Duration = Duration::from_secs(20);

/// A daemon of its own for each test, and an empty home.
pub struct Rmx {
    dir: TempDir,
}

impl Rmx {
    pub fn new() -> Self {
        let dir = TempDir::new().unwrap();
        Self { dir }
    }

    /// Runs a command which has to work; returns what it printed.
    #[track_caller]
    pub fn run(&self, args: &[&str]) -> String {
        self.run_in(&[], args)
    }

    /// As [`run`](Self::run), with more in the environment.
    #[track_caller]
    pub fn run_in(&self, env: &[(&str, &str)], args: &[&str]) -> String {
        let mut command = self.command();
        let output = command
            .envs(env.iter().copied())
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// Runs `rmx attach target` in a terminal of 80 columns and 24 rows.
    pub fn attach(&self, target: &str) -> Term {
        self.attach_in(&[], target)
    }

    /// As [`attach`](Self::attach), with more in the environment.
    pub fn attach_in(&self, env: &[(&str, &str)], target: &str) -> Term {
        let (pty, terminal) = pty_process::blocking::open().unwrap();
        pty.resize(Size::new(24, 80)).unwrap();
        let mut command = self.command();
        command.envs(env.iter().copied()).args(["attach", target]);
        let command = pty_process::blocking::Command::from(command);
        let client = command.spawn(terminal).unwrap();

        let pty = Arc::new(pty);
        let (sender, output) = mpsc::channel();
        let reader = Arc::clone(&pty);
        // Ends once the client has, and with it the last program there.
        thread::spawn(move || {
            let mut bytes = [0; 4096];
            while let Ok(n @ 1..) = (&*reader).read(&mut bytes) {
                let _ = sender.send(bytes[..n].to_vec());
            }
        });
        Term {
            pty,
            client,
            output,
            shown: Vec::new(),
        }
    }

    pub fn connect(&self) -> Conn<UnixStream> {
        let stream = UnixStream::connect(self.socket()).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        Conn::new(stream)
    }

    pub fn socket(&self) -> PathBuf {
        self.dir.path().join("rmx.sock")
    }

    fn command(&self) -> Command {
        let mut command = Command::new(RMX);
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("SHELL", "/bin/sh")
            .env("TERM", "xterm-256color")
            // Runs what is typed into it.
            .env("RMX_POPUP", "printf 'popup> '; read -r line; eval $line")
            .env("HOME", self.dir.path())
            .env("XDG_RUNTIME_DIR", self.dir.path())
            .env("XDG_STATE_HOME", self.dir.path());
        command
    }
}

/// Ends the sessions, and the daemon with the last one.
impl Drop for Rmx {
    fn drop(&mut self) {
        let list = self.command().arg("ls").output();
        let list = list.map(|output| output.stdout).unwrap_or_default();
        for session in String::from_utf8_lossy(&list).lines() {
            let addr = session.split('\t').next().unwrap_or_default();
            let _ = self.command().args(["kill", addr]).output();
        }
    }
}

/// A terminal with an attached client in it.
pub struct Term {
    pty: Arc<Pty>,
    client: Child,
    output: Receiver<Vec<u8>>,
    /// What the terminal showed since what was last expected of it.
    shown: Vec<u8>,
}

impl Term {
    pub fn input(&self, text: &str) {
        (&*self.pty).write_all(text.as_bytes()).unwrap();
    }

    /// Waits until the terminal shows `text`, and forgets all up to it.
    #[track_caller]
    pub fn expect(&mut self, text: &str) {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let mut shown = self.shown.windows(text.len());
            if let Some(at) = shown.position(|shown| shown == text.as_bytes()) {
                self.shown.drain(..at + text.len());
                return;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            match self.output.recv_timeout(left) {
                Ok(bytes) => self.shown.extend(bytes),
                Err(_) => panic!("no {text:?} in {:?}", String::from_utf8_lossy(&self.shown)),
            }
        }
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        self.pty.resize(Size::new(rows, cols)).unwrap();
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        let _ = self.client.kill();
        let _ = self.client.wait();
    }
}

#[track_caller]
pub fn eventually(condition: impl Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !condition() {
        assert!(Instant::now() < deadline, "it never came to be");
        thread::sleep(Duration::from_millis(10));
    }
}
