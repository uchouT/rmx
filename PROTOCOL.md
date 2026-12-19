# rmx protocol

Version 1. Spoken over `rmx.sock`, the unix stream socket between an `rmx`
process and the rmx daemon.

## Model

The daemon runs **sessions**: each is a PTY and the processes on it. A
session is identified by its **address**, a group name plus an id which is
unique within the group and never changes. A **group** is nothing more than
the sessions which carry its name.

Everything about a connection is in two pieces of state, both set by the
client:

| State | Values | Changed by |
|---|---|---|
| Current session | none, or one session | `Open` |
| Output | paused, or flowing | `Resume`, `Pause` |

A new connection has no current session. `Open` gives it one, and leaves it
paused. Every other packet either is about the current session and does not
name it, or is a question to the daemon and does not touch it.

A connection is a **client** of its current session from its first `Resume`
until it leaves the session. Only clients have a say in the size of the PTY:

- The PTY has the terminal size of one client, the **leader**.
- The first client of a session leads. After that, a client leads once the
  user does something in its terminal: presses a key, a mouse button, or
  pastes.
- When the leader leaves, the client which has been there longest leads.

A session is **used** when a connection becomes a client of it. Opening a
session does not use it: a connection may open one only to look at it or to
end it.

## Packets

Integers are little-endian. There is no padding.

| Type | Encoding |
|---|---|
| `u8` `u16` `u32` `i32` | That many bits |
| `string` | `u32` length in bytes, then that many bytes of UTF-8 |
| `bytes` | The rest of the packet |
| `address` | `string` group, `u32` id |
| `size` | `u16` columns, `u16` rows, `u16` width in pixels, `u16` height in pixels |

Every packet is a header and a payload:

| Field | Type | |
|---|---|---|
| version | `u8` | 1 |
| type | `u8` | From the tables below |
| length | `u32` | Bytes of payload which follow; at most 1048576 |

From the client:

| Type | Packet | Payload | Answer |
|---|---|---|---|
| 0x01 | [`Open`](#open) | target | `Opened` or `Error` |
| 0x02 | [`List`](#list) | | `Sessions` |
| 0x03 | [`Rename`](#rename) | `address`, `string` name | `Ok` or `Error` |
| 0x10 | [`Resume`](#resume) | `size` | |
| 0x11 | [`Pause`](#pause) | | |
| 0x12 | [`Input`](#input) | `bytes` | |
| 0x13 | [`Resize`](#resize) | `size` | |
| 0x14 | [`Kill`](#kill) | | |
| 0x15 | [`History`](#history) | `u8` format, `u32` scrollback | `Text`, then `Ok`; or `Error` |
| 0x16 | [`Switch`](#switch) | place | `Ok` or `Error` |

From the daemon:

| Type | Packet | Payload |
|---|---|---|
| 0x81 | [`Opened`](#opened) | `address`, `string` name |
| 0x82 | [`Sessions`](#sessions) | `u32` count, then that many entries |
| 0x83 | [`Ok`](#ok) | |
| 0x84 | [`Error`](#error) | `u8` code, `u32` detail |
| 0x85 | [`Text`](#text) | `bytes` |
| 0x90 | [`Output`](#output) | `bytes` |
| 0x91 | [`Exited`](#exited) | `u8` kind, `i32` value |
| 0x92 | [`Go`](#go) | place |

## Rules

1. **No waiting.** The client may send packets back to back, without reading
   in between. `Open` followed by `Resume`, or by `Kill`, is one write.
2. **Answers come in order.** `Open`, `List`, `Rename`, `History` and
   `Switch` are answered in the order they were sent: `History` by any number
   of `Text` and then `Ok`, the others by exactly one packet. No other packet
   is answered.
3. **`Open` leaves first.** The connection leaves its current session before
   the daemon looks for the next one. If the `Open` fails, the connection has
   no current session.
4. **Nowhere to go, nothing happens.** When the connection has no current
   session, `Resume`, `Pause`, `Input`, `Resize` and `Kill` are dropped, and
   `History` and `Switch` are answered by `Error` `NoSession`. So is whatever
   a client sent behind an `Open` which failed.
5. **Old output is told apart by position.** Between sending `Open` and
   reading its answer, a client may still receive `Output`, `Exited` and `Go`
   from the session it is leaving, and should drop them. Nothing from the new
   session comes before `Opened`.
6. **The daemon does not hang up.** It closes a connection only after a
   packet it cannot make sense of, see [Errors](#errors). A client is done
   when it closes the connection; that is how it detaches.

## From the client

### Open

Makes a session the current one. The payload is a target: a place, which
says how to find the session, then a spawn if the place may start one.

A place is a `u8` kind, then the fields of that kind:

| Kind | Place | Fields | The session is |
|---|---|---|---|
| 0 | Session | `address` | The one with that address. It must exist. |
| 1 | Group | `string` group | The session of the group used last, or the one with the lowest id if none was used yet. If the group has no session, one is started. |
| 2 | New | `string` group | One which is started now. |
| 3 | Last | `string` group | The session of the group used last, as for Group. It must exist. |

A spawn is what a session is started with, and follows Group and New:

| Field | Type | |
|---|---|---|
| size | `size` | The size of the new PTY |
| directory | `string` | Where the session's process starts; may be empty |
| environment | `bytes` | `KEY=VALUE` entries, each followed by a 0 byte; may be empty |

A session which is started gets an id one higher than the highest in its
group, or 0 as the first of its group. On its PTY runs the user's login shell,
with the daemon's environment plus the entries of the spawn, which replace the
daemon's variables of the same name.

The shell starts in the directory of the spawn. An empty directory stands for
the one the session which the connection is leaving is in: the working
directory of its shell. Where there is no such session, or the directory does
not exist, the shell starts in the user's home.

Finding a session of a group and starting one if there is none is a single
step in the daemon: two clients which open the same missing group at the same
moment end up in the same session.

Answered by `Opened`, after which the connection is paused, or by `Error`:
`NoGroup` or `NoSession` for a Session or Last place which names nothing,
`Spawn` if the session could not be started.

### List

Asks for all sessions. Answered by `Sessions`. The current session is not
involved and stays what it is.

### Rename

Sets the display name of the session at `address`, which need not be the
current one. The name is only ever shown to the user, it does not identify the
session. An empty name clears it.

Answered by `Ok`, or by `Error` with `NoGroup` or `NoSession`.

### Resume

Starts the flow of output: the daemon sends `Output` packets which recreate
the session's screen as it is now, then the session's output as it is
produced. `size` is the size of the client's terminal, taken as by `Resize`.

The first `Resume` on a session makes the connection a client of it.

### Pause

Stops the flow of output until the next `Resume`. What the session produces
meanwhile is not kept for the client. A client which pauses stays a client
and, if it led, the leader.

### Input

Bytes for the session's process, written to the PTY unchanged.

A terminal sends some bytes on its own: answers to the queries of the
session's process, reports of focus and of the mouse moving, keys being
released. Every client's terminal answers the same queries, so these are
written only if the leader sent them. Input from another client is dropped if
it holds nothing else, and makes that client the leader if it does.

A connection which is not a client may send input as well. It is written
unchanged, and the connection does not lead.

### Resize

The size of the client's terminal has changed. The PTY follows if the client
is the leader. Dropped if the connection is not a client.

### Kill

Ends the session as closing its terminal window would: the daemon closes the
PTY, which hangs up the processes on it. Every connection of the session then
receives `Exited`.

### History

Asks for what the current session shows: its scrollback, then its screen, as
text.

| Field | Type | |
|---|---|---|
| format | `u8` | 0 for plain text; 1 for the text with its styles, as escape sequences |
| scrollback | `u32` | How many lines of scrollback at most go before the screen; 0 for the screen alone |

The screen is the one in use, which is the alternate screen while a program
such as an editor has it. A line which was wrapped only because the terminal
is too narrow comes as one line, and blank lines at the bottom of the screen
are left out. The styles are those of the text alone: nothing sets up the
terminal, such as its modes, cursor or title.

The text is taken at once, when the daemon gets to the packet: it is one
picture of the session, however many `Text` packets it is split over.
`History` does not make the connection a client, and does not use the
session.

Answered by `Text` packets, then `Ok`; or by `Error` `NoSession` when there is
no current session.

### Switch

Asks the current session's leader to open the session at a place: the daemon
sends it `Go`. A program inside the session uses it to move the terminal the
user typed in, rather than attaching a client nested in it.

Answered by `Ok` once `Go` is on its way, or by `Error`: `NoClient` when the
session has no client, `NoSession` when there is no current session. What
then becomes of the leader is not reported.

## From the daemon

### Opened

The answer to an `Open` which worked: the session at `address` is now the
current one, and `name` its display name. The address tells a client which
session a group or new target came to.

### Sessions

The answer to `List`. Each entry is:

| Field | Type | |
|---|---|---|
| address | `address` | |
| name | `string` | The display name; may be empty |

Entries are ordered by group name, then id.

### Ok

The answer to a `Rename` or a `Switch` which worked, and the end of the
answer to a `History`.

### Error

The answer to an `Open`, a `Rename`, a `History` or a `Switch` which did not
work, or the last packet before the daemon closes a connection.

| Code | Name | Meaning | Detail |
|---|---|---|---|
| 0 | Version | The daemon speaks another protocol version | 0 |
| 1 | NoGroup | No such group | 0 |
| 2 | NoSession | No such session, or no current session | 0 |
| 3 | Invalid | The packet is malformed | 0 |
| 4 | Spawn | The session's process could not be started | The errno |
| 5 | Unsupported | The packet's type is unknown | The type |
| 6 | NoClient | The session has no client | 0 |

A client should treat a code it does not know as an error.

### Output

Bytes for the client to write to its terminal unchanged. Sent only while
output flows. A client cannot, and need not, tell the bytes which recreate
the screen from those the session produced since. A screen larger than one
packet is split over several.

### Text

Part of the answer to a `History`. The parts, in order, make up the text.

### Exited

The session's process has exited, and the session is gone. Sent to every
connection whose current session it was, client or not. The connection has no
current session afterwards.

| Kind | `value` is |
|---|---|
| 0 | The exit status |
| 1 | The signal which killed the process |

### Go

Someone asked, with `Switch`, for the client to open the session at the
place. The client opens it as one the user picked, with a spawn of its own.

## Errors

A packet is malformed if its length exceeds the maximum or does not match its
contents exactly, if a field holds a value which is not defined, if a string
is not UTF-8, or if a non-empty environment does not end with a 0 byte.

The daemon answers a malformed packet with `Error` `Invalid`, a packet of a
type it does not know with `Error` `Unsupported`, and one of another version
with `Error` `Version`. It then closes the connection: where the next packet
would start can no longer be relied on.

The header and the `Error` packet have the same layout in every version, so
that a version mismatch can always be reported. The client and the daemon are
one binary; a mismatch only happens when a daemon keeps running across an
upgrade.

A client which receives a packet it cannot make sense of closes the
connection.

## Examples

`>` is sent by the client, `<` by the daemon. Packets on one line are one
write.

Attaching to group `work`, which does not exist yet:

```
> Open(Group "work", 120x40, "TERM=xterm-kitty\0")  Resume(120x40)
< Opened(work:0, "")
< Output(<the screen>)
< Output(<live output>)
> Input("ls\r")
< Output("ls\r\n...")
```

The same connection, later. A popup borrows the terminal:

```
> Pause
> Resume(100x30)
< Output(<the screen>)
```

Looking up the neighbours, then moving to one. Output keeps flowing until the
`Open`:

```
> List
< Output(<live output>)
< Sessions(work:0 "", work:1 "build")
> Open(Session work:1)  Resume(100x30)
< Output(<output of work:0 which was on its way; dropped by the client>)
< Opened(work:1, "build")
< Output(<the screen>)
```

A new session in the group, then detaching:

```
> Open(New "work", 100x30, "TERM=xterm-kitty\0")  Resume(100x30)
< Opened(work:2, "")
< Output(<the screen>)
  (the client closes the connection)
```

Ending a session, on a connection of its own:

```
> Open(Session work:1)  Kill
< Opened(work:1, "build")
  (the client closes the connection)
```

Typing into a session, on a connection of its own:

```
> Open(Session work:1)  Input("make\r")
< Opened(work:1, "build")
  (the client closes the connection)
```

Printing what a session shows, on a connection of its own:

```
> Open(Session work:1)  History(plain, 2000)
< Opened(work:1, "build")
< Text("$ make\n...")
< Text("...")
< Ok
  (the client closes the connection)
```

The session a client is attached to ends, and the client moves on to the
session of the group used last. Had the group no session left, the answer
would be `Error` `NoGroup`, and the client would be done:

```
< Exited(code 0)
> Open(Last "work")  Resume(100x30)
< Opened(work:0, "")
< Output(<the screen>)
```

A shell in session `work:1` asks for the terminal the user typed in to move
to group `notes`, on a connection of its own:

```
> Open(Session work:1)  Switch(Group "notes")
< Opened(work:1, "build")
< Ok
  (the client closes the connection; the leader of work:1 receives:)
< Go(Group "notes")
> Open(Group "notes", 100x30, "TERM=xterm-kitty\0")  Resume(100x30)
< Opened(notes:0, "")
< Output(<the screen>)
```
