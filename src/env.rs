//! What the daemon is told about where a client runs, and how a shell in a
//! session takes that over.

use std::os::unix::ffi::OsStrExt;

use anyhow::{Result, bail};
use rmx_proto::client::variables;

/// The variables which describe where the client runs rather than where the
/// daemon does. `RMX_TRACK_ENV` names more.
const TRACKED: [&str; 11] = [
    "TERM",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "WINDOWID",
    "SSH_AUTH_SOCK",
    "SSH_AGENT_PID",
    "SSH_CONNECTION",
    "KITTY_LISTEN_ON",
    "KITTY_PID",
    "KITTY_WINDOW_ID",
];

/// The client's working directory.
pub fn dir() -> Option<String> {
    std::env::current_dir()
        .ok()?
        .into_os_string()
        .into_string()
        .ok()
}

/// The tracked variables as the client has them, encoded for the daemon.
pub fn tracked() -> Result<Vec<u8>> {
    let more = std::env::var("RMX_TRACK_ENV").unwrap_or_default();
    let more = more
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let mut env = Vec::new();
    for name in TRACKED.into_iter().chain(more) {
        if !is_name(name.as_bytes()) {
            bail!("$RMX_TRACK_ENV: {name:?} does not name a variable");
        }
        env.extend_from_slice(name.as_bytes());
        if let Some(value) = std::env::var_os(name) {
            env.push(b'=');
            env.extend_from_slice(value.as_bytes());
        }
        env.push(0);
    }
    Ok(env)
}

/// The commands which give a POSIX shell the variables in `env`.
pub fn shell_commands(env: &[u8]) -> Vec<u8> {
    let mut commands = Vec::new();
    for (name, value) in variables(env) {
        // The programs in a session go by the TERM it was started with.
        if name == b"TERM" || !is_name(name) {
            continue;
        }
        commands.extend(match value {
            Some(value) => {
                let parts: Vec<_> = value.split(|&b| b == b'\'').collect();
                let value = parts.join(&br"'\''"[..]);
                [b"export ", name, b"='", &value, b"'\n"].concat()
            }
            None => [b"unset ", name, b"\n"].concat(),
        });
    }
    commands
}

/// Whether a shell takes this for the name of a variable.
fn is_name(name: &[u8]) -> bool {
    let word = |b: &u8| b.is_ascii_alphanumeric() || *b == b'_';
    name.iter().all(word) && name.first().is_some_and(|b| !b.is_ascii_digit())
}
