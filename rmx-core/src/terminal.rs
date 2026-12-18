//! Telling apart what a terminal sends: what the user does in it, and what it
//! sends on its own.

const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;
/// The bit of a mouse button which reports motion.
const MOTION: u32 = 32;

/// One thing a terminal sends to the program in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// A key which produces this ASCII byte. Ctrl and a letter produce a
    /// control byte, whichever way the terminal encodes them.
    Key(u8),
    /// Anything else the user does: another key, a mouse button, a paste.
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
            [ESC, b'[', ref rest @ ..] => csi(rest),
            // SS3, which some terminals send function keys in.
            [ESC, b'O', _, ..] => (Self::Action, 3),
            // OSC, DCS, APC, PM and SOS: strings, which only answers are.
            [ESC, b']' | b'P' | b'_' | b'^' | b'X', ref rest @ ..] => {
                (Self::Report, 2 + string(rest))
            }
            [c @ 0..0x80, ..] => (Self::Key(c), 1),
            [lead, ..] => (Self::Action, utf8_len(lead)),
            [] => (Self::Action, 0),
        }
    }
}

/// Whether `bytes` holds anything the user did.
pub fn by_user(mut bytes: &[u8]) -> bool {
    while !bytes.is_empty() {
        if Input::take(&mut bytes).0 != Input::Report {
            return true;
        }
    }
    false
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
        (_, b'u') => kitty(params),
        _ => Input::Action,
    };
    (input, len)
}

/// A key in the kitty keyboard protocol: `code[:alternates] [;
/// modifiers[:event]] ...`.
fn kitty(params: &[u8]) -> Input {
    let mut fields = params.split(|&b| b == b';');
    let mut field = |default| {
        let mut subfields = fields.next().unwrap_or_default().split(|&b| b == b':');
        let mut subfield = |default| match subfields.next() {
            Some([]) | None => Some(default),
            Some(digits) => number(digits),
        };
        Some((subfield(default)?, subfield(1)?))
    };
    let (Some((code, _)), Some((modifiers, event))) = (field(0), field(1)) else {
        return Input::Action;
    };

    const RELEASE: u32 = 3;
    const MODIFIER_KEYS: std::ops::RangeInclusive<u32> = 57441..=57454;
    const CTRL: u32 = 0b100;
    const SHIFT: u32 = 0b1;
    const LOCKS: u32 = 0b1100_0000;

    let modifiers = modifiers.saturating_sub(1) & !LOCKS;
    let ascii = u8::try_from(code).ok().filter(u8::is_ascii);
    match ascii {
        _ if event == RELEASE || MODIFIER_KEYS.contains(&code) => Input::Report,
        Some(c) if modifiers & !SHIFT == 0 => Input::Key(c),
        Some(c @ b'a'..=b'z') if modifiers == CTRL => Input::Key(c & 0x1f),
        _ => Input::Action,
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
