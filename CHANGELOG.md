# Changelog

## [0.2.0] - 2026-12-28

- The protocol is version 2, and a daemon of 0.1.0 refuses the new `rmx`: end
  your sessions before upgrading
- `rmx create <group>` starts a session in the background and prints its
  address, for scripts and whatever else has no terminal
- `rmx env` prints the environment of the terminal a session is attached to,
  for its shell to catch up with; `$RMX_TRACK_ENV` adds variables to it
- `rmx kill <group>` ends every session of a group
- `rmx-select` also renames and ends sessions, and ends groups; it needs fzf
  0.51
- A killed session is gone at once, not only when its process has exited
- A session takes the size of a terminal as soon as it is attached, or back
  from a popup, not only once something is typed there
- `rmx rename <name>` renames the session it runs in
- `rmx -h` and `rmx -v` print the usage and the version
- `ls --tree` names a session as `<group>:<id>`
- Fixed: when a session ended under a popup, its terminal was given up instead
  of moving on
- Fixed: a new session got the daemon's `DISPLAY`, `SSH_AUTH_SOCK` and the like
  if the terminal it was started from has none
- Fixed: Neovim kept its size when another terminal took the lead, if that
  terminal reports its size in band, as kitty and Ghostty do
- Fixed: the working directory and the colors a program set were garbled or
  lost when its session was attached again

## [0.1.0] - 2026-12-22

First release.

- Persistent terminal sessions in groups, kept by one daemon
- `attach`, `ls`, `kill`, `rename`, `send`, `history`
- A prefix key, `ctrl-b` or `$RMX_PREFIX`, to detach and to move between
  sessions and groups
- Popups: `$RMX_POPUP` borrows the terminal and can switch it; `rmx-select`
  is one
- Linux and macOS

[0.2.0]: https://github.com/uchouT/rmx/releases/tag/v0.2.0
[0.1.0]: https://github.com/uchouT/rmx/releases/tag/v0.1.0
