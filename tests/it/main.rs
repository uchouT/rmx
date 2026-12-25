//! All tests, in one binary: each file in `tests/` would be linked on its own.
//!
//! They hold rmx to what others see of it, and to nothing of how it is made:
//! the terminal, the socket, and the packets which go in and out of a
//! `Client` and a `Control`.

// `clippy.toml` allows it in the `#[test]` functions alone.
#![allow(clippy::unwrap_used)]

mod cli;
mod client;
mod control;
mod oracle;
mod term;
mod wire;
