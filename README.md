# rmx

Persistent terminal sessions, in groups, switched with a prefix key. The
output of a program reaches your terminal as it was written: rmx keeps
sessions alive and moves your terminal between them, and leaves splits,
tabs and rendering to your terminal and window manager.

```sh
rmx attach work              # the group's last used session, started if need be
rmx attach work -n           # a new session in the group
rmx ls                       # work:0, work:1, ...
echo make | rmx send work:1  # type into a session
rmx history work:1           # what it shows, as text
```

While attached, press `ctrl-b` and then `d` to detach, `c` for a new session,
`h`/`l` for the previous and next session of the group, `j`/`k` for the next
and previous group, `s` for the popup. `rmx` with no arguments lists the
commands.

`rmx attach` typed inside a session moves the terminal it was typed in,
rather than nesting. When a session ends, its terminals move on to the
group's session used last.

## Popup

`ctrl-b s` lends the terminal to the command in `$RMX_POPUP`; whatever it
attaches to with `rmx attach`, the terminal switches to. rmx has no popup of
its own. The release comes with `rmx-select`, a picker which previews each
session's screen and needs [fzf](https://github.com/junegunn/fzf) 0.38 or
later:

```sh
export RMX_POPUP=rmx-select
```

## Install

Download a release for Linux or macOS, or build it with Rust and
[Zig](https://ziglang.org/) 0.17, which builds libghostty-vt:

```sh
cargo install --path .
```

## Documents

- [DESIGN.md](DESIGN.md): what rmx is, and what it keeps true
- [ARCHITECTURE.md](ARCHITECTURE.md): how the code is organized
- [PROTOCOL.md](PROTOCOL.md): what crosses the socket
