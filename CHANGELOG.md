# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- Persistent terminal sessions, kept by one daemon which starts with the
  first session and exits with the last
- Groups: `rmx attach <group>` attaches to the group's last used session, and
  starts the group if it does not exist
- `rmx attach <group>:<id>`, `<group>:+` — attach to a given session, or a new
  one
- `rmx ls`, `rmx kill`, `rmx rename`; inside a session or a popup, `rmx ls`
  marks the session with `*`, and `rmx ls --tree` draws the sessions below
  their groups
- `rmx history` prints a session's scrollback and screen as plain text, or
  with their styles with `--vt`; `--screen` and `--scrollback <lines>` limit
  how much
- `rmx send` writes text, or its stdin, to a session as if typed
- Prefix keys, after `ctrl-b`: `d` detach, `c` new session, `h`/`l` previous
  and next session, `j`/`k` next and previous group, `s` popup, `ctrl-b` to
  send `ctrl-b`; recognized under the kitty keyboard protocol too
- `RMX_PREFIX` names another prefix key, such as `C-a`, `A-x` or `f5`
- Popups: `ctrl-b s` lends the terminal to `$RMX_POPUP`, which can switch
  the client with `rmx attach`; there is none by default
- `rmx-select`, a picker for `$RMX_POPUP` which starts on the current
  session and previews the screen of each
- `rmx attach` inside a session switches the terminal the user typed it in,
  rather than nesting a client
- When a session ends, its clients move on to the session of its group used
  last; they are done only with the last session of the group
- A switch to a session which is gone, or cannot be started, leaves the
  client where it was: the terminal leaves a session only once the next one
  is attached
- Keys typed behind a switch, even in the same write, go to where the switch
  lands
- Several terminals can attach to one session: its size follows the one the
  user last typed, clicked or pasted in, and only that terminal answers the
  program's queries
- Reattaching redraws the screen and up to 10,000 lines of scrollback
- A new session starts where the client was started, or with `ctrl-b c`
  where the current session's shell is
- Linux and macOS

[Unreleased]: https://github.com/uchouT/rmx/commits/main
