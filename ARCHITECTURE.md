# Architecture

This document describes the high-level architecture of rmx: where things
are, and what has to stay true about them. What crosses the socket is in
[PROTOCOL.md](PROTOCOL.md).

## Bird's Eye View

```
terminal ── rmx attach ──┐
terminal ── rmx attach ──┤ rmx.sock      rmx daemon
            rmx ls ──────┘               ├─ control thread     which sessions there are
                                         └─ session thread ×N  PTY, terminal state, its clients
                                             └─ shell          on the PTY
```

A session is one PTY and the processes on it. A group is the sessions which
carry its name, and nothing else. A client moves a terminal between sessions;
the daemon keeps the sessions alive and remembers their screens.

There is one binary: a client starts the daemon from its own executable.

## Code Map

This section talks briefly about the crates. Pay attention to the
**Architecture Invariant** sections: they are what a change must not break.

Dependencies point inward: `rmx` → `rmx-daemon` → `rmx-vt`, and all three →
`rmx-core` → `rmx-proto`.

### [`rmx-proto`](./rmx-proto)

The packets and their encoding, as PROTOCOL.md specifies them. Decoded
messages borrow from the buffer they were read from.

**Architecture Invariant**: no I/O. `no_std` with `alloc`, no
platform-dependent code, `#![forbid(unsafe_code)]`.

**Architecture Invariant**: this crate holds what crosses the socket and
nothing else. What a message means is `rmx-core`'s business.

**Architecture Invariant**: PROTOCOL.md and this crate say the same thing. A
change to one is a change to the other.

### [`rmx-core`](./rmx-core)

The protocol's three parties as state machines: `Control` knows which
sessions there are, `Session` is one session and its connections, `Client` is
a terminal attached through any number of sessions. The `terminal` module
tells apart what a terminal sends: the keys the user presses, and what the
terminal sends on its own.

A state machine takes its peer's packets through `process` and the events of
its own side through its other methods. What a call comes to is its return
value: the packets to send, already encoded, and the one thing the caller
does next.

**Architecture Invariant**: no I/O: a state machine is handed bytes, and
returns bytes and decisions. `no_std` with `alloc`, no platform-dependent
code, `#![forbid(unsafe_code)]`.

`Conn`, packets over a stream the caller brings, is the one thing here which
reads and writes. It is behind the `std` feature.

### [`rmx-vt`](./rmx-vt)

The terminal a session's process draws on, kept by libghostty-vt. It is never
rendered; it remembers the screen so that a client can be shown it later.

**Architecture Invariant**: libghostty's API is used here and nowhere else.

### [`rmx-daemon`](./rmx-daemon)

The daemon: a control thread, which has the listening socket and every
control connection, and one thread per session, which has that session's
PTY, terminal state and session connections. It is a library, entered
through `rmx daemon`.

**Architecture Invariant**: every piece of state has one owning thread.
Nothing is shared and nothing is locked. Threads pass messages, and a
connection moves with the message which hands it over.

**Architecture Invariant**: the control thread waits for no session. It
answers a request at once, or hands it over with its connection. Finding or
starting a session is one step of it, so two clients which open the same
missing group get the same session.

**Architecture Invariant**: what differs between Linux and macOS, and all
`unsafe`, is in `src/sys/`. The rest of the crate is `#![deny(unsafe_code)]`.

### [`rmx`](./src)

The binary: the command line, the attached client, the prefix key, popups.

**Architecture Invariant**: a popup uses the commands a user has, and one
pipe to answer through. There is no interface for popups alone.

### [`xtask`](./xtask)

Project automation, as `cargo xtask`.

## Cross-Cutting Concerns

### Errors

Libraries return concrete errors: `thiserror` types in `rmx-proto`,
`io::Result` in `rmx-daemon`. `anyhow` is for the binary.

A bad packet is answered with an `Error`, then its connection is closed.
However a session's thread ends, the control thread hears of it, and the
other sessions go on.

### Continuous integration

**Architecture Invariant**: CI runs `cargo xtask ci` in `nix develop` and
nothing more. [`flake.lock`](./flake.lock) pins the compilers and tools, so
what passes on a developer's machine passes there. `nix flake update` moves
them on.

Releases are built with the same tools. For Linux, `cargo zigbuild` links with
the pinned Zig: a plain build in `nix develop` runs only where its Nix store
is.

### Testing

Tests are at the boundaries, where behavior stays while the code behind it
changes: a terminal rmx runs in, the bytes on the socket, and the packets
which go in and out of a `Client`. What a race decides over a socket is tested
on the `Client`, where the order is given.

All are in [`tests/it`](./tests/it), one binary, as each file directly in
`tests/` would be linked on its own. The harnesses of the crates are off:

```sh
cargo test                # everything
cargo test cli::          # one module
```

`oracle.rs` there has what holds for any bytes. [`tests/fuzz`](./tests/fuzz)
runs it on random ones; bytes it finds become one more call of the oracle in
`tests/it`. It is not part of CI. The crates it covers have no `unsafe`, so it
goes without a sanitizer, which would take a nightly compiler:

```sh
cargo fuzz run -s none packet --fuzz-dir tests/fuzz    # or stream, input
```
