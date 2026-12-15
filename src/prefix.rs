//! Finding the prefix key in what a terminal sends.

/// The prefix key, Ctrl-B, as terminals have always sent it.
const PREFIX: u8 = 0x02;
const ESC: u8 = 0x1b;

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
/// twice forwards it once. The prefix is recognized as the byte 0x02 and as
/// the kitty keyboard protocol's `CSI 98 ; 5 u`, which is what a terminal
/// sends once the program in the session has asked for that protocol.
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
                let (key, raw) = Key::take(input);
                self.armed = key == Key::Ignored;
                match key {
                    Key::Prefix => return Some(Event::Forward(raw)),
                    Key::Char(c) => return Some(Event::Command(c)),
                    Key::Other | Key::Ignored => {}
                }
            } else {
                let mut rest = *input;
                while !rest.is_empty() && Key::parse(rest).0 != Key::Prefix {
                    Key::take(&mut rest);
                }
                let plain = &input[..input.len() - rest.len()];
                if plain.is_empty() {
                    Key::take(input);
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

#[derive(PartialEq, Eq)]
enum Key {
    Prefix,
    /// A key which produces this ASCII character.
    Char(u8),
    /// Anything else a user can press.
    Other,
    /// Not a key press: a key being released, or a modifier on its own.
    Ignored,
}

impl Key {
    /// Takes the key at the front of `input` off it; returns the key and its
    /// bytes.
    fn take<'a>(input: &mut &'a [u8]) -> (Self, &'a [u8]) {
        let (key, len) = Self::parse(input);
        let (raw, rest) = input.split_at(len);
        *input = rest;
        (key, raw)
    }

    /// The key at the front of `input`, which is not empty, and the number of
    /// bytes it takes.
    fn parse(input: &[u8]) -> (Self, usize) {
        match *input {
            [PREFIX, ..] => (Self::Prefix, 1),
            [ESC, b'[', ref rest @ ..] => {
                let params = rest
                    .iter()
                    .take_while(|b| matches!(b, b'0'..=b'9' | b';' | b':'))
                    .count();
                match rest.get(params) {
                    Some(b'u') => (Self::from_kitty(&rest[..params]), params + 3),
                    // Any other sequence ends with a byte from this range.
                    Some(0x40..=0x7e) => (Self::Other, params + 3),
                    _ => (Self::Other, params + 2),
                }
            }
            // SS3, which some terminals send function keys in.
            [ESC, b'O', _, ..] => (Self::Other, 3),
            [c @ 0..0x80, ..] => (Self::Char(c), 1),
            [lead, ..] => (Self::Other, utf8_len(lead).min(input.len())),
            [] => (Self::Other, 0),
        }
    }

    /// `params` is `code[:alternates] [; modifiers[:event]] ...`.
    fn from_kitty(params: &[u8]) -> Self {
        let mut fields = params.split(|&b| b == b';');
        let mut number = |default| {
            let mut subfields = fields.next().unwrap_or_default().split(|&b| b == b':');
            let mut number = |default| match subfields.next() {
                Some([]) | None => Some(default),
                Some(digits) => str::from_utf8(digits).ok()?.parse::<u32>().ok(),
            };
            Some((number(default)?, number(1)?))
        };
        let (Some((code, _)), Some((modifiers, event))) = (number(0), number(1)) else {
            return Self::Other;
        };

        const RELEASE: u32 = 3;
        const MODIFIER_KEYS: std::ops::RangeInclusive<u32> = 57441..=57454;
        const CTRL: u32 = 0b100;
        const SHIFT: u32 = 0b1;
        const LOCKS: u32 = 0b1100_0000;

        let modifiers = modifiers.saturating_sub(1) & !LOCKS;
        if event == RELEASE || MODIFIER_KEYS.contains(&code) {
            Self::Ignored
        } else if code == u32::from(b'b') && modifiers == CTRL {
            Self::Prefix
        } else if modifiers & !SHIFT == 0 {
            u8::try_from(code)
                .ok()
                .filter(u8::is_ascii)
                .map_or(Self::Other, Self::Char)
        } else {
            Self::Other
        }
    }
}

/// Length of the UTF-8 sequence `lead` starts.
fn utf8_len(lead: u8) -> usize {
    match lead {
        0xf0.. => 4,
        0xe0.. => 3,
        0xc0.. => 2,
        _ => 1,
    }
}
