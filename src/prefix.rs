//! Finding the prefix key in what a terminal sends.

use rmx_core::terminal::Input;

/// The prefix key, Ctrl-B: the byte 0x02, or the kitty keyboard protocol's
/// `CSI 98 ; 5 u`, which is what a terminal sends once the program in the
/// session has asked for that protocol.
const PREFIX: Input = Input::Key(0x02);

/// What the bytes read from a terminal amount to.
#[derive(Debug, PartialEq, Eq)]
pub enum Event<'a> {
    /// Bytes for the session, untouched.
    Forward(&'a [u8]),
    /// The key pressed after the prefix.
    Command(u8),
}

/// Splits terminal input into bytes for the session and commands for rmx.
///
/// A command is the prefix key followed by one more key. Pressing the prefix
/// twice forwards it once. What the terminal sends on its own in between is
/// forwarded, and the prefix goes on waiting for a key.
#[derive(Default)]
pub struct Prefix {
    /// The prefix was pressed; the next key is a command.
    armed: bool,
}

impl Prefix {
    /// Takes the next event off the front of `input`; `None` once `input` is
    /// used up. Events come in the order the keys were pressed, so a caller
    /// which acts on a command before asking for more can let that command
    /// decide where the rest goes.
    pub fn next<'a>(&mut self, input: &mut &'a [u8]) -> Option<Event<'a>> {
        while !input.is_empty() {
            if self.armed {
                let (key, raw) = Input::take(input);
                if key == Input::Report {
                    return Some(Event::Forward(raw));
                }
                self.armed = false;
                match key {
                    PREFIX => return Some(Event::Forward(raw)),
                    Input::Key(c) => return Some(Event::Command(c)),
                    _ => {}
                }
            } else {
                let mut rest = *input;
                loop {
                    let mut after = rest;
                    if rest.is_empty() || Input::take(&mut after).0 == PREFIX {
                        break;
                    }
                    rest = after;
                }
                let plain = &input[..input.len() - rest.len()];
                if plain.is_empty() {
                    Input::take(input);
                    self.armed = true;
                } else {
                    *input = rest;
                    return Some(Event::Forward(plain));
                }
            }
        }
        None
    }
}
