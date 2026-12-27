//! What a session is started with.

/// The variables which describe where the client runs rather than where the
/// daemon does: a new session gets the client's.
const CLIENT_ENV: [&str; 11] = [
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

/// Where the client runs.
pub fn dir() -> Option<String> {
    std::env::current_dir()
        .ok()?
        .into_os_string()
        .into_string()
        .ok()
}

/// The client's values of [`CLIENT_ENV`], as `KEY=VALUE` entries each
/// followed by a 0 byte.
pub fn env() -> Vec<u8> {
    let mut env = Vec::new();
    for key in CLIENT_ENV {
        if let Some(value) = std::env::var_os(key) {
            env.extend_from_slice(format!("{key}=").as_bytes());
            env.extend_from_slice(value.as_encoded_bytes());
            env.push(0);
        }
    }
    env
}
