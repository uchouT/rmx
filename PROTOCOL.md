# The rmx protocol

Version 2. Spoken between an `rmx` process and the rmx daemon, over the unix
stream socket `rmx.sock`.

This document specifies what the two ends of a connection can observe, not
how either is built.

## Terms

| Term | Meaning |
|---|---|
| daemon | The process which runs the sessions; one per user. |
| client | A process which connects to the daemon, such as `rmx attach` or `rmx kill`. |
| session | A PTY and the processes on it. |
| address | What identifies a session: a group name and an id. The id is unique in its group and never changes. |
| group | The sessions which carry the same group name, and nothing else. |
| name | A session's display name. It is for people, and identifies nothing. |
| control connection | A connection which carries requests and their answers. |
| session connection | A connection which is a terminal of one session: it receives the session's output and sends the terminal's input. |
| attach | To turn a control connection into a session connection. |
| leader | Of the connections attached to a session, the one whose terminal size the PTY follows. |
| last used | Of the sessions of a group, the one attached to most recently. |
| place | A way to find a session; see [Place](#place). |

## Connections

Every connection starts as a control connection. A successful `Attach` makes
it a session connection for good: it never becomes a control connection
again, and never moves to another session.

| | Client sends | Daemon sends |
|---|---|---|
| control connection | requests | answers |
| session connection | terminal packets | output and events |

A session connection is either **flowing**, and receives output, or
**paused**, and does not.

| State | Event | New state |
|---|---|---|
| control | `Attach` succeeds | session, flowing |
| control | `Attach` fails | control |
| session, flowing | `Pause` | session, paused |
| session, paused | `Resume` | session, flowing |
| session | `Exited` | closed |
| any | the client closes the connection | closed |

### Rules

1. **Requests may be pipelined.** A client may send several requests on a
   control connection without reading the answers in between. `Attach` is
   the exception: it is the last request on its connection, and the client
   sends nothing more until it has read the answer.
2. **Answers come in order**, one per request; a `History` is answered by any
   number of `Text` and then one `Ok`. An answer depends on its request
   alone, not on what the connection sent before.
3. **A packet belongs to one kind of connection.** Requests go on control
   connections, terminal packets on session connections.
4. **The daemon closes a connection in two cases only**: after a packet it
   cannot accept, see [Errors](#errors), and after `Exited`.

### Leader

The PTY has the size of the leader's terminal.

- A connection which attaches becomes it, and so does one which sends `Input`
  or `Resume`: the user is at that terminal.
- When the leader goes, the connection attached longest becomes it.

## Encoding

Integers are little-endian. Nothing is padded.

| Type | Encoding |
|---|---|
| `u8` `u16` `u32` `i32` | that many bits |
| `string` | `u32` length in bytes, then that many bytes of UTF-8 |
| `bytes` | the rest of the packet |
| `address` | `string` group, `u32` id |
| `size` | `u16` columns, `u16` rows, `u16` width in pixels, `u16` height in pixels |
| `place` | `u8` kind, then the kind's fields; see [Place](#place) |
| `scope` | `u8` kind, then the kind's fields; see [Kill](#kill) |
| `directory` | `u8` kind, then the kind's fields; see [Attach](#attach) |

A packet is a header and a payload:

| Field | Type | |
|---|---|---|
| version | `u8` | 2 |
| type | `u8` | see [Packets](#packets) |
| length | `u32` | bytes of payload which follow; at most 1048576 |

## Packets

Requests, on a control connection:

| Type | Request | Payload | Answer |
|---|---|---|---|
| 0x01 | [`List`](#list) | | `Sessions` |
| 0x02 | [`Rename`](#rename) | `address`, `string` name | `Ok` or `Error` |
| 0x03 | [`Kill`](#kill) | `scope` | `Ok` or `Error` |
| 0x04 | [`Send`](#send) | `address`, `bytes` | `Ok` or `Error` |
| 0x05 | [`History`](#history) | `address`, `u8` format, `u32` scrollback lines | `Text`…, then `Ok`; or `Error` |
| 0x06 | [`Switch`](#switch) | `address`, `place` | `Ok` or `Error` |
| 0x07 | [`Attach`](#attach) | `place`, `size`, `directory`, `bytes` environment | `Attached` or `Error` |
| 0x08 | [`Create`](#create) | `string` group, `size`, `directory`, `bytes` environment | `Created` or `Error` |
| 0x09 | [`Environment`](#environment) | `address` | `Environment` or `Error` |

Answers:

| Type | Answer | Payload | |
|---|---|---|---|
| 0x81 | `Attached` | `address`, `string` name | The connection is now attached to this session. |
| 0x82 | `Sessions` | `u32` count, then that many of `address`, `string` name | Every session, ordered by group name, then by id. |
| 0x83 | `Ok` | | The request worked. |
| 0x84 | [`Error`](#errors) | `u8` code, `i32` detail | The request failed. |
| 0x85 | `Text` | `bytes` | Part of a history; the parts in order are the whole. |
| 0x86 | `Created` | `address` | This session is started. |
| 0x87 | [`Environment`](#environment) | `bytes` | The environment the leader attached with. |

Terminal packets, on a session connection. None is answered:

| Type | Packet | Payload |
|---|---|---|
| 0x10 | [`Input`](#input-and-report) | `bytes` |
| 0x11 | [`Report`](#input-and-report) | `bytes` |
| 0x12 | [`Resize`](#resize) | `size` |
| 0x13 | [`Pause`](#pause-and-resume) | |
| 0x14 | [`Resume`](#pause-and-resume) | `size` |

Output and events, on a session connection:

| Type | Packet | Payload |
|---|---|---|
| 0x90 | [`Output`](#output) | `bytes` |
| 0xA0 | [`Exited`](#exited) | `u8` kind, `i32` value |
| 0xA1 | [`Go`](#go) | `place` |

## Place

A place says how to find a session. `Attach`, `Switch` and `Go` carry one.

| Kind | Place | Fields | The session | If there is none |
|---|---|---|---|---|
| 0 | Session | `address` | the one at the address | fails |
| 1 | Last | `string` group | the group's last used; the one with the lowest id if none was attached to yet | fails |
| 2 | Group | `string` group | as for Last | one is started |
| 3 | New | `string` group | always a new one | |

A session which is started gets an id one above the highest in its group, or
0 in a group without sessions. Killed sessions whose process has yet to exit
count here, and only here.

Finding a group's session, or starting one, is a single step of the daemon:
two connections which attach to the same missing group at the same moment
end up on the same session.

## Requests

A request which carries an `address` fails with `NoGroup` or `NoSession` if
there is no such session.

### List

Asks for every session.

### Rename

Sets the session's name. An empty name clears it.

### Kill

Ends sessions as closing their terminal windows would: the daemon closes the
PTYs, which hangs up the processes on them.

| Kind | Scope | Fields | Ends | If there is none |
|---|---|---|---|---|
| 0 | Session | `address` | the one at the address | fails |
| 2 | Group | `string` group | all of the group's | fails |

The kinds are those of the same [places](#place).

`Ok` means the sessions are gone: no request which follows finds them. Their
processes exit on their own time, and one which ignores the hangup is killed.
Once its process has exited, a session's connections receive `Exited`.

### Send

Writes the bytes to the session's PTY as they are, as if typed. Nothing is
added, not even a newline, and the leader stays who it is.

`Ok` means the bytes are queued for the PTY. If the session's process is not
reading, and its queued input together with this packet would exceed 1 MiB,
the answer is `Full` and none of the packet's bytes are written.

### History

Asks for what the session shows, as text: at most `scrollback lines` of
scrollback, then the screen. With 0 lines, the screen alone.

| Format | |
|---|---|
| 0 | plain text |
| 1 | text with its styles, as escape sequences |

The screen is the one in use: the alternate screen while a program such as
an editor has it. A line wrapped only for want of columns comes as one line,
and blank lines at the bottom are left out. Styles are those of the text;
nothing sets a mode, the cursor or the title.

The text is taken at one moment between the request and the first `Text`.
Asking for a history does not count as using the session.

### Switch

Asks the session's leader to attach to `place`: the daemon sends it
[`Go`](#go). A program in a session uses this to move the terminal the user
is at, instead of nesting a client in the session.

`Ok` means `Go` is sent; where the leader went is not reported. Without a
session connection, the answer is `NoClient`.

### Attach

Makes the connection a session connection of the session at `place`.

| Field | Type | |
|---|---|---|
| place | `place` | |
| size | `size` | of the client's terminal; also the PTY's first size if a session is started |
| directory | `directory` | where the process of a session which is started begins |
| environment | `bytes` | `NAME=VALUE` entries, and `NAME` for a variable the client does not have, each followed by a 0 byte; may be empty |

| Kind | Directory | Fields | |
|---|---|---|---|
| 0 | Home | | the user's home |
| 1 | Path | `string` path | that path |
| 2 | Of | `address` | where the shell of the session at the address is |

The environment is what describes where the client runs, such as `DISPLAY` or
`SSH_AUTH_SOCK`; the client chooses the variables. They stay with the
connection, for [`Environment`](#environment).

A session which is started runs the user's login shell, in the daemon's
environment with the entries set and unset on top. The directory is used only
then. If the path, or the session of Of, does not exist, it begins in the
user's home.

On success the answer is `Attached`, which names the session the place led
to. The connection is a session connection, flowing: the `Output` which
follows first redraws the session's screen, then carries what the session
produces. The session counts as used.

On failure the connection stays a control connection. The error is `NoGroup`
or `NoSession` if the place finds nothing, and `Spawn` if the session could
not be started.

### Create

Starts a new session in the group, with a PTY of `size`, and attaches nothing
to it: the connection stays a control connection. The directory and the
environment are as for [`Attach`](#attach).

`Created` names the session, which does not count as used. The error is
`Spawn` if the session could not be started.

### Environment

Asks for the environment the session's leader sent with its `Attach`, which
comes back as it was. A process keeps the environment it was started with, and
the terminal its user is at may since be another: a shell in the session can
catch up with this.

Without a session connection, the answer is `NoClient`.

## Terminal packets

### Input and Report

A terminal sends two kinds of bytes, and the client tells them apart:

- `Input` is what the user does: keys, mouse buttons, pastes. It is written
  to the PTY as it is, and makes its sender the leader.
- `Report` is what the terminal sends on its own: answers to queries, focus,
  mouse motion, key releases. Every terminal answers the same query, so only
  the leader's are written to the PTY; the others are dropped.

### Resize

The client's terminal has a new size. The PTY follows if the sender is the
leader.

### Pause and Resume

`Pause` stops the output until the next `Resume`. What the session produces
meanwhile is not kept for the connection. A paused connection stays attached,
and stays the leader if it was.

`Resume` starts the output again: the `Output` which follows first redraws
the session's screen. Its size is that of the terminal now, and its sender
becomes the leader.

## Output and events

### Output

Bytes for the client to write to its terminal as they are. A client cannot
tell a redraw from new output, and need not. A screen larger than a packet
comes as several.

### Exited

The session's process has exited, and the session is gone. The daemon closes
the connection next.

| Kind | Value |
|---|---|
| 0 | the exit status |
| 1 | the signal which ended the process |

### Go

Someone asked, with `Switch`, that this connection's terminal attach to
`place`.

## What a client does

The daemon's behavior is specified above. A client has these duties besides:

- **Tell `Input` from `Report`**, as [defined](#input-and-report).
- **Split what is too long.** A `Send` or an `Input` beyond the largest
  payload goes as several packets, in order.
- **Make before break.** To move its terminal to another session, a client
  opens a new connection and attaches it, while the old session connection
  goes on. On `Attached` it uses the new connection and closes the old one;
  the redraw covers the old screen. On `Error` it closes the new connection,
  and the terminal stays where it is. What the user types after asking for
  the move belongs behind it: the client holds it, and sends it to the
  session the terminal ends up on.
- **Follow `Go`**, by make before break, with Of the current session as the
  directory. A client which is already moving ignores it: the user's own
  choice comes first.
- **After `Exited`**, the client decides: end, or attach elsewhere with a new
  connection.
- **Treat an unknown error code as an error**, and close a connection which
  sent a packet it cannot read.

## Errors

| Code | Error | Meaning | Detail |
|---|---|---|---|
| 0 | Version | the daemon speaks another protocol version | 0 |
| 1 | NoGroup | no such group | 0 |
| 2 | NoSession | no such session | 0 |
| 3 | Invalid | the packet is malformed | 0 |
| 4 | Spawn | the session's process could not be started | errno |
| 5 | Unsupported | the packet's type is unknown, or not for this kind of connection | the type |
| 6 | NoClient | the session has no session connection | 0 |
| 7 | Full | the session's input is full; the packet's bytes were not written | 0 |

A packet is malformed if its length exceeds the maximum or does not match its
payload, if a field has a value which is not defined, if a string is not
UTF-8, or if a non-empty environment does not end with a 0 byte.

The daemon answers a malformed packet with `Invalid`, one of an unknown type
or for the other kind of connection with `Unsupported`, and one of another
version with `Version`. Then it closes the connection, on which nothing more
can be relied on. On a session connection this `Error` is the last packet.

The header and `Error` have the same layout in every version, so that a
mismatch can always be reported. Client and daemon are one binary; versions
differ only when a daemon outlives an upgrade.

## Examples

`>` is sent by the client, `<` by the daemon. Where several connections are
involved, `A>`, `B<` and so on name them.

Attaching to the group `work`, which does not exist yet:

```
> Attach(Group "work", 120x40, Home, "TERM=xterm-kitty\0")
< Attached(work:0, "")
< Output(<the screen>)
> Input("ls\r")
< Output("ls\r\n...")
```

A popup borrows the terminal:

```
> Pause
> Resume(100x30)
< Output(<the screen>)
```

The terminal is on `work:0`, through connection A. The client asks which
sessions there are, and moves to the next one:

```
B> List
B< Sessions(work:0 "", work:1 "build")
B> Attach(Session work:1, 100x30, Of work:0, "TERM=xterm-kitty\0")
A< Output(<output of work:0>)
B< Attached(work:1, "build")
B< Output(<the screen>)
   (the client uses B and closes A)
```

Moving to a session which does not exist. The terminal stays on B:

```
C> Attach(Session work:9, 100x30, Of work:1, "TERM=xterm-kitty\0")
C< Error(NoSession)
   (the client closes C)
B< Output(<output of work:1>)
```

Printing what a session shows:

```
> History(work:1, plain, 2000)
< Text("$ make\n...")
< Text("...")
< Ok
```

Ending a whole group. The terminal on `notes:0` learns of it once the process
has exited, and finds nothing left to move to:

```
K> Kill(Group "notes")
K< Ok
N< Exited(signal 1)
   (the daemon closes N)
M> Attach(Last "notes", 100x30, Home, "TERM=xterm-kitty\0")
M< Error(NoGroup)
```

The session ends, and the client moves to the group's last used one. Had the
group none left, the answer would be `NoGroup`, and the client would end:

```
B< Exited(status 0)
   (the daemon closes B)
C> Attach(Last "work", 100x30, Home, "TERM=xterm-kitty\0")
C< Attached(work:0, "")
C< Output(<the screen>)
```

A shell in `work:0` asks for the user's terminal to move to the group
`notes`. The leader of `work:0`, connection C, is told, and moves:

```
S> Switch(work:0, Group "notes")
S< Ok
C< Go(Group "notes")
D> Attach(Group "notes", 100x30, Of work:0, "TERM=xterm-kitty\0")
D< Attached(notes:0, "")
D< Output(<the screen>)
   (the client uses D and closes C)
```

Two terminals on one session; A leads. B's terminal answers a query, then the
user presses a key in B:

```
B> Report("\e[?62;22c")     dropped: B is not the leader
B> Input("q")               written to the PTY; B leads, and the PTY takes B's size
```
