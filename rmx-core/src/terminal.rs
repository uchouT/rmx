//! Telling apart what a terminal sends: what the user does in it, and what it
//! sends on its own.

const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;
/// The bit of a mouse button which reports motion.
const MOTION: u32 = 32;

/// One thing a terminal sends to the program in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// A key, whichever way the terminal encodes it.
    Key(Key),
    /// Anything else the user does: text beyond ASCII, a mouse button, a
    /// paste.
    Action,
    /// What the terminal sends on its own: an answer to a query, a report of
    /// focus or of the mouse moving, a key being released, a modifier on its
    /// own.
    Report,
}

impl Input {
    /// Takes the next thing off the front of `bytes`, which is not empty;
    /// returns it and its bytes.
    pub fn take<'a>(bytes: &mut &'a [u8]) -> (Self, &'a [u8]) {
        let (input, len) = Self::parse(bytes);
        let (raw, rest) = bytes.split_at(len.clamp(1, bytes.len()));
        *bytes = rest;
        (input, raw)
    }

    /// The thing at the front of `bytes`, and the number of bytes it takes.
    fn parse(bytes: &[u8]) -> (Self, usize) {
        match *bytes {
            // With nothing behind it, no sequence starts here: this is Alt
            // and a key.
            [ESC, _] => (Self::Key(Key::byte(ESC)), 1),
            [ESC, b'[', ref rest @ ..] => csi(rest),
            // SS3, which some terminals send function keys in.
            [ESC, b'O', end, ..] => (Self::Key(Key::new(1, end, 0)), 3),
            // OSC, DCS, APC, PM and SOS: strings, which only answers are.
            [ESC, b']' | b'P' | b'_' | b'^' | b'X', ref rest @ ..] => {
                (Self::Report, 2 + string(rest))
            }
            [c @ 0..0x80, ..] => (Self::Key(Key::byte(c)), 1),
            [lead, ..] => (Self::Action, utf8_len(lead)),
            [] => (Self::Action, 0),
        }
    }
}

/// A key and the modifiers held with it, as the kitty keyboard protocol
/// writes them: `CSI code ; modifiers end`.
///
/// The control bytes which terminals send without that protocol stand for
/// several keys. Those are one key here, so that a key is the same whether or
/// not the program in the session has asked for the protocol: Ctrl-I is Tab,
/// Ctrl-M is Enter, Ctrl-[ is Esc.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    code: u32,
    end: u8,
    modifiers: u8,
}

impl Key {
    pub const SHIFT: u8 = 0b1;
    pub const ALT: u8 = 0b10;
    pub const CTRL: u8 = 0b100;
    pub const SUPER: u8 = 0b1000;

    /// The key of `CSI code ; modifiers end`, in the one form it has here.
    pub fn new(code: u32, end: u8, modifiers: u8) -> Self {
        let held = |modifier| modifiers & modifier != 0;
        let (code, end, modifiers) = match (code, end) {
            (65..=90, b'u') => (code + 32, end, modifiers | Self::SHIFT),
            (1, b'Z') => (9, b'u', modifiers | Self::SHIFT),
            (1 | 7, b'~') => (1, b'H', modifiers),
            (4 | 8, b'~') => (1, b'F', modifiers),
            (11, b'~') => (1, b'P', modifiers),
            (12, b'~') => (1, b'Q', modifiers),
            (1, b'R') => (13, b'~', modifiers),
            (14, b'~') => (1, b'S', modifiers),
            (_, b'u') if held(Self::CTRL) && !held(Self::SHIFT) => match u8::try_from(code) {
                Ok(b'i') => (9, end, modifiers & !Self::CTRL),
                Ok(b'm') => (13, end, modifiers & !Self::CTRL),
                Ok(b'[') => (27, end, modifiers & !Self::CTRL),
                Ok(b'@') => (32, end, modifiers),
                Ok(b'/') => (u32::from(b'_'), end, modifiers),
                _ => (code, end, modifiers),
            },
            _ => (code, end, modifiers),
        };
        Self {
            code,
            end,
            modifiers,
        }
    }

    /// The character the key types, if it is a key which types one.
    pub fn char(self) -> Option<char> {
        let types = self.end == b'u' && self.modifiers == 0;
        char::from_u32(self.code).filter(|_| types)
    }

    /// Takes this key off the front of `bytes`, if it is there; returns its
    /// bytes.
    ///
    /// Without the kitty keyboard protocol, a key held with Alt is ESC and
    /// the key, and so are Esc and the key pressed one after the other. Both
    /// are taken for the first.
    pub fn take<'a>(self, bytes: &mut &'a [u8]) -> Option<&'a [u8]> {
        let mut rest = *bytes;
        if rest.is_empty() {
            return None;
        }
        let (mut found, raw) = Input::take(&mut rest);
        let mut wanted = self;
        if raw == [ESC] && self.modifiers & Self::ALT != 0 && !rest.is_empty() {
            found = Input::take(&mut rest).0;
            wanted.modifiers &= !Self::ALT;
        }
        if found != Input::Key(wanted) {
            return None;
        }
        let (raw, rest) = bytes.split_at(bytes.len() - rest.len());
        *bytes = rest;
        Some(raw)
    }

    /// The key a terminal sends the ASCII byte `c` for.
    fn byte(c: u8) -> Self {
        let (code, modifiers) = match c {
            0 => (b' ', Self::CTRL),
            9 | 13 | ESC => (c, 0),
            1..=26 => (c | 0x60, Self::CTRL),
            28..=31 => (c | 0x40, Self::CTRL),
            _ => (c, 0),
        };
        Self::new(code.into(), b'u', modifiers)
    }
}

/// A control sequence, from what follows `ESC [`.
fn csi(rest: &[u8]) -> (Input, usize) {
    let params = rest.iter().take_while(|b| matches!(b, 0x30..=0x3f)).count();
    let between = rest[params..]
        .iter()
        .take_while(|b| matches!(b, 0x20..=0x2f))
        .count();
    let (params, intermediates) = (&rest[..params], &rest[params..params + between]);
    let len = 2 + params.len() + between + 1;
    let Some(&end @ 0x40..=0x7e) = rest.get(params.len() + between) else {
        // Unfinished, or not a sequence after all.
        return (Input::Action, len - 1);
    };
    let input = match (params.first(), end) {
        // SGR mouse: a button pressed, or a report of a release or of motion.
        (Some(b'<'), b'M') => match params[1..].split(|&b| b == b';').next().and_then(number) {
            Some(button) if button & MOTION == 0 => Input::Action,
            _ => Input::Report,
        },
        (Some(b'<'), _) => Input::Report,
        // Answers to queries carry a private marker or an intermediate byte.
        (Some(b'?' | b'>' | b'='), _) => Input::Report,
        _ if !intermediates.is_empty() => Input::Report,
        // Focus.
        (None, b'I' | b'O') => Input::Report,
        // The cursor's position, the terminal's status, its window.
        (_, b'R' | b'n' | b't') => Input::Report,
        // X10 mouse: three bytes follow.
        (None, b'M') => {
            let button = u32::from(rest.get(1).map_or(0, |b| b.wrapping_sub(32)));
            let input = if button & MOTION == 0 && button & 3 != 3 {
                Input::Action
            } else {
                Input::Report
            };
            return (input, len + 3);
        }
        (_, b'A'..=b'H' | b'P'..=b'S' | b'Z' | b'u' | b'~') => key(params, end),
        _ => Input::Action,
    };
    (input, len)
}

/// A key, from the parameters and the last byte of its sequence:
/// `code[:alternates] [; modifiers[:event]] ...`, as xterm and the kitty
/// keyboard protocol have it.
fn key(params: &[u8], end: u8) -> Input {
    let mut fields = params.split(|&b| b == b';');
    let mut field = || {
        let mut subfields = fields.next().unwrap_or_default().split(|&b| b == b':');
        let mut subfield = || match subfields.next() {
            Some([]) | None => Some(1),
            Some(digits) => number(digits),
        };
        Some((subfield()?, subfield()?))
    };
    let (Some((code, _)), Some((modifiers, event))) = (field(), field()) else {
        return Input::Action;
    };

    const RELEASE: u32 = 3;
    const MODIFIER_KEYS: core::ops::RangeInclusive<u32> = 57441..=57454;
    const LOCKS: u8 = 0b1100_0000;

    if event == RELEASE || MODIFIER_KEYS.contains(&code) {
        return Input::Report;
    }
    let (code, end) = match (code, end) {
        // The start and the end of a paste.
        (200 | 201, b'~') => return Input::Action,
        // xterm's modifyOtherKeys: the code is the third parameter.
        (27, b'~') => (field().map_or(0, |(code, _)| code), b'u'),
        key => key,
    };
    match u8::try_from(modifiers.saturating_sub(1)) {
        Ok(modifiers) => Input::Key(Key::new(code, end, modifiers & !LOCKS)),
        Err(_) => Input::Action,
    }
}

/// The length of a string's body and of what ends it: BEL, or `ESC \`. One
/// not yet ended takes all there is.
fn string(rest: &[u8]) -> usize {
    match rest.iter().position(|&b| b == BEL || b == ESC) {
        Some(i) if rest[i] == BEL => i + 1,
        Some(i) => (i + 2).min(rest.len()),
        None => rest.len(),
    }
}

fn number(digits: &[u8]) -> Option<u32> {
    str::from_utf8(digits).ok()?.parse().ok()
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
