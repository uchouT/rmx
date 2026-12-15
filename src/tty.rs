//! The terminal the client runs on.

use std::io;

use anyhow::{Result, bail};
use rmx_proto::client::Size;
use rustix::io::Errno;
use rustix::stdio::{stdin, stdout};
use rustix::termios::{OptionalActions, Termios};

/// Brings a terminal back to its initial state, whatever the program which
/// drew on it last left behind: screen, modes, and the colors it may have
/// changed.
const RESET: &[u8] = b"\x1bc\x1b]110\x1b\\\x1b]111\x1b\\\x1b]112\x1b\\";

/// The terminal in raw mode: every key reaches the client as it is, and
/// nothing is echoed. Dropping it gives the terminal back as it was found.
pub struct Tty {
    original: Termios,
    /// Something was drawn which a reset has to clean up.
    drawn: bool,
}

impl Tty {
    pub fn raw() -> Result<Self> {
        if !rustix::termios::isatty(stdin()) || !rustix::termios::isatty(stdout()) {
            bail!("not a terminal");
        }
        let tty = Self {
            original: rustix::termios::tcgetattr(stdin())?,
            drawn: false,
        };
        tty.resume()?;
        Ok(tty)
    }

    /// Lends the terminal to another program, in the mode it was found in.
    pub fn suspend(&self) -> io::Result<()> {
        Ok(rustix::termios::tcsetattr(
            stdin(),
            OptionalActions::Now,
            &self.original,
        )?)
    }

    /// Takes the terminal back after [`suspend`](Self::suspend).
    pub fn resume(&self) -> io::Result<()> {
        let mut raw = self.original.clone();
        raw.make_raw();
        Ok(rustix::termios::tcsetattr(
            stdin(),
            OptionalActions::Now,
            &raw,
        )?)
    }

    pub fn size(&self) -> io::Result<Size> {
        let size = rustix::termios::tcgetwinsize(stdout())?;
        Ok(Size {
            cols: size.ws_col,
            rows: size.ws_row,
            xpixel: size.ws_xpixel,
            ypixel: size.ws_ypixel,
        })
    }

    /// Reads what was typed. `Ok(0)` means the terminal is gone.
    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match rustix::io::read(stdin(), &mut *buf) {
                Err(Errno::INTR) => {}
                // What reading a terminal which hung up fails with.
                Err(Errno::IO) => return Ok(0),
                read => return Ok(read?),
            }
        }
    }

    pub fn write(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        self.drawn = true;
        while !bytes.is_empty() {
            match rustix::io::write(stdout(), bytes) {
                Ok(n) => bytes = &bytes[n..],
                Err(Errno::INTR) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    /// Wipes what a session drew, before another one draws or the terminal
    /// is given back.
    pub fn reset(&mut self) -> io::Result<()> {
        if self.drawn {
            self.write(RESET)?;
            self.drawn = false;
        }
        Ok(())
    }
}

impl Drop for Tty {
    fn drop(&mut self) {
        let _ = self.reset();
        let _ = self.suspend();
    }
}
