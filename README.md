# rmx

Persistent terminal sessions, in groups, switched with a prefix key.

## Design

- **Pass through, never redraw.** What a program writes reaches your terminal
  as it was written; rmx translates nothing and draws nothing of its own.
- **Persistence, groups and switching, nothing else.** Splits, tabs, layout
  and rendering belong to your terminal and your window manager.
- **Any terminal.** The prefix key is caught in the client, so rmx works the
  same in every terminal emulator and over ssh.
- **Composable.** A picker is an ordinary program which uses the same
  commands you do.
- **Invisible to what it keeps alive.** A program in a session sees an
  ordinary terminal.

## Sessions and groups

Sessions are laid out the way [niri](https://github.com/YaLTeR/niri) lays out
windows and workspaces: the sessions of a group side by side, the groups one
above the other. After the prefix key, `h` and `l` go to the previous and
next session of the group, `j` and `k` to the next and previous group, and
`c` opens a new session where you are.

A group is no more than the sessions which carry its name. It appears with
its first session and is gone with its last, and so does the daemon.

```sh
rmx attach work      # the group's last used session, started if need be
rmx attach work:+    # a new session in the group
rmx create work      # the same, with no terminal attached; prints its address
rmx ls --tree        # the sessions, below their groups
```

## Popup

The prefix key and `s` lend the terminal to the command in `$RMX_POPUP`.
Whatever that command attaches to with `rmx attach`, the terminal switches
to. rmx has no popup of its own: anything which can run in a terminal can be
one. It finds the `rmx` which runs it in `$RMX`, and the session it was
opened from in `$RMX_SESSION`.

`rmx-select` is one such popup, a picker which previews each session's screen.
It makes, renames and ends sessions too, and names its keys at the top. It
needs [fzf](https://github.com/junegunn/fzf) 0.51 or later:

```sh
export RMX_POPUP=rmx-select
```

## Usage

`rmx` with no arguments prints [usage.txt](usage.txt): the commands, the keys,
and how `$RMX_PREFIX` names another prefix key than `ctrl-b`.

## Development

rmx runs on Linux and macOS. Building it takes Rust and
[Zig](https://ziglang.org/) 0.17, which builds libghostty-vt:

```sh
cargo install --path .
```

To work on it, [Nix](https://nixos.org/) brings these and the other tools, in
the versions CI uses:

```sh
nix develop
cargo xtask ci       # fmt, clippy and tests: what CI runs
```

- [ARCHITECTURE.md](ARCHITECTURE.md): what each crate is for, and what a
  change must not break
- [PROTOCOL.md](PROTOCOL.md): what crosses the socket

## License

[MIT](LICENSE)
