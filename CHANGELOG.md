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
- `rmx attach <group> -s <id>`, `-n` — attach to a given session, or a new one
- `rmx ls`, `rmx kill`, `rmx rename`
- `rmx history` prints a session's scrollback and screen as plain text, or
  with their styles with `--vt`; `--screen` and `--scrollback <lines>` limit
  how much
- Prefix keys, after `ctrl-b`: `d` detach, `c` new session, `h`/`l` previous
  and next session, `j`/`k` next and previous group, `s` popup, `ctrl-b` to
  send `ctrl-b`; recognized under the kitty keyboard protocol too
- Popups: any command can borrow the terminal and switch the client with
  `rmx switch`; `fzf` by default, `$RMX_POPUP` to change it
- Several terminals can attach to one session: its size follows the one the
  user last typed, clicked or pasted in, and only that terminal answers the
  program's queries
- Reattaching redraws the screen and up to 10,000 lines of scrollback
- A new session starts where the client was started, or with `ctrl-b c`
  where the current session's shell is
- Linux and macOS

[Unreleased]: https://github.com/uchouT/rmx/commits/main
