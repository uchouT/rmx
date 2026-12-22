//! Finding the prefix key in what a terminal sends.

use anyhow::{Result, bail};
use rmx_core::terminal::{Input, Key};

/// What the bytes read from a terminal amount to.
#[derive(Debug, PartialEq, Eq)]
pub enum Event<'a> {
    /// Bytes for the session, untouched.
    Forward(&'a [u8]),
    /// The key pressed after the prefix.
    Command(Key),
}

/// Splits terminal input into bytes for the session and commands for rmx.
///
/// A command is the prefix key followed by one more key. Pressing the prefix
/// twice forwards it once. What the terminal sends on its own in between is
/// forwarded, and the prefix goes on waiting for a key.
pub struct Prefix {
    key: Key,
    /// The prefix was pressed; the next key is a command.
    armed: bool,
}

impl Prefix {
    /// The prefix key `$RMX_PREFIX` names, or Ctrl-B.
    pub fn from_env() -> Result<Self> {
        let name = std::env::var("RMX_PREFIX").unwrap_or_else(|_| "C-b".to_owned());
        let Some(key) = key(&name) else {
            bail!("RMX_PREFIX takes a key like C-a, A-x or f5, not `{name}`");
        };
        Ok(Self { key, armed: false })
    }

    /// Takes the next event off the front of `input`; `None` once `input` is
    /// used up. Events come in the order the keys were pressed, so a caller
    /// which acts on a command before asking for more can let that command
    /// decide where the rest goes.
    pub fn next<'a>(&mut self, input: &mut &'a [u8]) -> Option<Event<'a>> {
        while !input.is_empty() {
            if self.armed {
                if let Some(raw) = self.key.take(input) {
                    self.armed = false;
                    return Some(Event::Forward(raw));
                }
                match Input::take(input) {
                    (Input::Report, raw) => return Some(Event::Forward(raw)),
                    (Input::Key(key), _) => {
                        self.armed = false;
                        return Some(Event::Command(key));
                    }
                    (Input::Action, _) => self.armed = false,
                }
            } else if self.key.take(input).is_some() {
                self.armed = true;
            } else {
                let mut rest = *input;
                while !rest.is_empty() && self.key.take(&mut { rest }).is_none() {
                    Input::take(&mut rest);
                }
                let plain = &input[..input.len() - rest.len()];
                *input = rest;
                return Some(Event::Forward(plain));
            }
        }
        None
    }
}

/// The key `name` stands for: `C-`, `A-`, `S-` and `Super-` for the modifiers,
/// and an ASCII character or one of the names below.
fn key(mut name: &str) -> Option<Key> {
    const MODIFIERS: [(&str, u8); 4] = [
        ("C-", Key::CTRL),
        ("A-", Key::ALT),
        ("S-", Key::SHIFT),
        ("Super-", Key::SUPER),
    ];
    let mut modifiers = 0;
    while let Some((rest, modifier)) = MODIFIERS
        .iter()
        .find_map(|&(prefix, modifier)| Some((name.strip_prefix(prefix)?, modifier)))
    {
        name = rest;
        modifiers |= modifier;
    }
    let (code, end) = match name {
        "space" => (32, b'u'),
        "tab" => (9, b'u'),
        "enter" => (13, b'u'),
        "esc" => (27, b'u'),
        "backspace" => (127, b'u'),
        "ins" => (2, b'~'),
        "del" => (3, b'~'),
        "pageup" => (5, b'~'),
        "pagedown" => (6, b'~'),
        "up" => (1, b'A'),
        "down" => (1, b'B'),
        "right" => (1, b'C'),
        "left" => (1, b'D'),
        "end" => (1, b'F'),
        "home" => (1, b'H'),
        "f1" => (1, b'P'),
        "f2" => (1, b'Q'),
        "f3" => (13, b'~'),
        "f4" => (1, b'S'),
        "f5" => (15, b'~'),
        "f6" => (17, b'~'),
        "f7" => (18, b'~'),
        "f8" => (19, b'~'),
        "f9" => (20, b'~'),
        "f10" => (21, b'~'),
        "f11" => (23, b'~'),
        "f12" => (24, b'~'),
        _ => match *name.as_bytes() {
            [c @ b'!'..=b'~'] => (u32::from(c), b'u'),
            _ => return None,
        },
    };
    Some(Key::new(code, end, modifiers))
}
