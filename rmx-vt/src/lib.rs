//! The terminal a session's process draws on, kept by `libghostty-vt`. It is
//! never rendered; it only remembers the screen so that a client can be shown
//! it later. Changes in libghostty's API end here.

#![forbid(unsafe_code)]

use libghostty_vt::Error;
use libghostty_vt::color::Rgb;
use libghostty_vt::fmt::{self, Extras, Formatter};
use libghostty_vt::mode::Mode;
use libghostty_vt::point::{Coordinate, Point};
use libghostty_vt::selection::Selection;
use rmx_core::Vt;
use rmx_proto::client::{Format, Size};

/// How many lines which have scrolled off the screen are kept, and shown
/// again to a client which attaches.
const SCROLLBACK_LINES: usize = 10_000;

pub struct Terminal {
    term: libghostty_vt::Terminal<'static>,
}

impl Terminal {
    pub fn new(size: Size) -> Result<Self, Error> {
        let mut term = libghostty_vt::Terminal::new(size.cols.max(1), size.rows.max(1))?;
        // The lines are the limit. libghostty's own default is one in bytes,
        // and small: a few hundred lines.
        term.set_scrollback_max_lines(Some(SCROLLBACK_LINES))?
            .set_scrollback_max_bytes(Some(usize::MAX))?;
        Ok(Self { term })
    }

    fn try_resize(&mut self, size: Size) -> Result<(), Error> {
        let (cols, rows) = (size.cols.max(1), size.rows.max(1));
        let cell = |pixels: u16, cells: u16| u32::from(pixels / cells);
        self.term
            .resize(cols, rows, cell(size.xpixel, cols), cell(size.ypixel, rows))
    }

    fn try_snapshot(&mut self) -> Result<Vec<u8>, Error> {
        // Synchronized output is a handshake between the process and the
        // terminal it is drawing on right now. Replayed, it would leave the
        // new terminal waiting for an end which may never come.
        let synchronized = self.term.mode(Mode::SYNC_OUTPUT)?;
        self.term.set_mode(Mode::SYNC_OUTPUT, false)?;
        let snapshot = self.format();
        self.term.set_mode(Mode::SYNC_OUTPUT, synchronized)?;
        snapshot
    }

    /// The scrollback, then the screen with its modes and cursor.
    fn format(&self) -> Result<Vec<u8>, Error> {
        let origin = Coordinate { x: 0, y: 0 };
        let rows = self.term.rows()?;
        let last = Coordinate {
            x: self.term.cols()? - 1,
            y: u32::from(rows) - 1,
        };
        let mut out = Vec::new();

        // The scrollback goes first, as plain styled text, and is pushed off
        // the screen so that the screen can then be drawn at fixed positions.
        let history = self.term.scrollback_rows()?;
        if history > 0 {
            let end = Coordinate {
                x: last.x,
                y: history as u32 - 1,
            };
            let (start, end) = (Point::History(origin), Point::History(end));
            self.format_region(start, end, fmt::Format::Vt, Extras::NONE, &mut out)?;
            out.extend(std::iter::repeat_n(*b"\r\n", rows.into()).flatten());
        }
        out.extend_from_slice(b"\x1b[0m\x1b[2J\x1b[H");

        // Not the palette: it would replace the colors of the client's own
        // terminal with libghostty's defaults. Nor the working directory:
        // libghostty writes a NUL after it.
        let extras = Extras::ALL.difference(Extras::PALETTE | Extras::PWD);
        let (start, end) = (Point::Active(origin), Point::Active(last));
        self.format_region(start, end, fmt::Format::Vt, extras, &mut out)?;

        let mut osc = |number: u8, value: &[u8]| {
            out.extend_from_slice(format!("\x1b]{number};").as_bytes());
            out.extend_from_slice(value);
            out.extend_from_slice(b"\x1b\\");
        };
        for (number, value) in [(2, self.term.title()?), (7, self.term.pwd()?)] {
            if !value.is_empty() {
                osc(number, value);
            }
        }
        // No defaults are set, so these are the colors the process chose.
        let colors = [
            (10, self.term.fg_color()?),
            (11, self.term.bg_color()?),
            (12, self.term.cursor_color()?),
        ];
        for (number, color) in colors {
            if let Some(Rgb { r, g, b }) = color {
                osc(number, format!("rgb:{r:02x}/{g:02x}/{b:02x}").as_bytes());
            }
        }
        Ok(out)
    }

    /// The screen in use, below at most `scrollback` lines of scrollback, as
    /// text in `format` which ends with a line break unless it is empty.
    fn try_history(&self, format: Format, scrollback: u32) -> Result<Vec<u8>, Error> {
        let history = u32::try_from(self.term.scrollback_rows()?).unwrap_or(u32::MAX);
        let start = match scrollback.min(history) {
            0 => Point::Active(Coordinate { x: 0, y: 0 }),
            lines => Point::History(Coordinate {
                x: 0,
                y: history - lines,
            }),
        };
        let end = Point::Active(Coordinate {
            x: self.term.cols()? - 1,
            y: u32::from(self.term.rows()?) - 1,
        });
        let (format, newline) = match format {
            Format::Plain => (fmt::Format::Plain, &b"\n"[..]),
            Format::Vt => (fmt::Format::Vt, &b"\r\n"[..]),
        };
        let mut out = Vec::new();
        self.format_region(start, end, format, Extras::NONE, &mut out)?;
        if !out.is_empty() {
            out.extend_from_slice(newline);
        }
        Ok(out)
    }

    /// Appends the text from `start` to `end`. Lines which were wrapped only
    /// for want of columns come as one, and blank lines at the end are left
    /// out.
    fn format_region(
        &self,
        start: Point,
        end: Point,
        format: fmt::Format,
        extras: Extras,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        let (start, end) = (self.term.grid_ref(start)?, self.term.grid_ref(end)?);
        let mut formatter = Formatter::new(&self.term)?;
        formatter
            .set_format(format)?
            .set_unwrap(true)?
            .set_extras(extras)?
            .set_selection(Some(Selection::new(&self.term, start, end, false)))?;
        out.extend_from_slice(&formatter.format_alloc(None)?);
        Ok(())
    }
}

/// libghostty fails these only when it is out of memory. A session is better
/// off with a stale or blank picture of its screen than dead, so failures are
/// logged and survived.
impl Vt for Terminal {
    fn feed(&mut self, bytes: &[u8]) {
        self.term.vt_write(bytes);
    }

    fn resize(&mut self, size: Size) {
        if let Err(e) = self.try_resize(size) {
            eprintln!("rmx: resizing the terminal state: {e}");
        }
    }

    fn reports_size(&self) -> bool {
        self.term.mode(Mode::IN_BAND_RESIZE).unwrap_or(false)
    }

    fn snapshot(&mut self) -> Vec<u8> {
        self.try_snapshot().unwrap_or_else(|e| {
            eprintln!("rmx: taking a snapshot of the terminal state: {e}");
            Vec::new()
        })
    }

    fn history(&self, format: Format, scrollback: u32) -> Vec<u8> {
        self.try_history(format, scrollback).unwrap_or_else(|e| {
            eprintln!("rmx: formatting the history: {e}");
            Vec::new()
        })
    }
}
