# Session server (experimental)

`notmux server` is a long-lived process that owns the terminals. The app
(and `notmux tui`, where available) attaches to it instead of running PTYs
itself, so terminals — and the agents running in them — keep going while no
window is open, across app restarts, across server upgrades, and come back
after the machine restarted.

Status: experimental. macOS and Linux: complete and tested. Windows: built
on ConPTY and a loopback TCP transport; both paths are covered by tests that
run on macOS and the code compiles for `x86_64-pc-windows-msvc`, but it has
not been run on a Windows machine yet (see [Windows](#windows)).

## Using it

Pick **NotMux server (experimental)** as the session backend in Settings →
Terminal, or start the app with `NOTMUX_SESSION_BACKEND=server` for one run
without changing the settings.

```bash
notmux server status     # version, pid, socket, running and restorable terminals
notmux server list       # terminals: id, pid, state, size, clients, command, cwd
notmux server agents     # terminals running an agent, with its state
notmux server upgrade    # move every terminal to a server of this version
notmux server stop       # save, kill every terminal and stop; the next start restores them
notmux server run        # run in the foreground (normally started on demand)
notmux server bridge     # stdin/stdout ⇄ server, for SSH (see below)
```

Driving terminals without any window (agents, scripts):

```bash
id=$(notmux server spawn --cwd ~/src/app -- claude)
notmux server wait "$id" --agent-state idle --timeout 120
notmux server send "$id" "run the tests and fix what fails" --enter
notmux server wait "$id" --agent-state blocked,done --timeout 3600
notmux server read "$id"            # the screen, as the server sees it
notmux server kill "$id"
```

`wait` also takes `--output <text>`, `--regex <re>` and `--exit`; it exits 0
when the condition is reached, 1 when the program exits first, 124 on
timeout. More:

```bash
notmux server keys "$id" esc ctrl-c       # special keys (enter, tab, up, ctrl-d, …)
notmux server resize "$id" 120 40
notmux server events                      # JSON lines: started, exited, removed,
                                          # agent_started, agent_state
notmux server agents --machines           # agents here and on the tui-machines hosts
notmux server agents --ssh devbox --ssh build --local
```

Named sessions are separate servers with their own terminals, socket and
saved state (`<config dir>/sessions/<name>`); the app uses the default one:

```bash
notmux server --session work spawn -- claude   # or NOTMUX_SESSION=work
notmux session list                            # default + named, running or stopped
notmux session stop work
```

Clients can show metadata reported for a terminal or workspace (`$name`
tokens in `notmux tui`'s sidebar):

```bash
notmux server report-metadata --token model=opus      # the terminal this runs in
notmux server report-metadata <id> --clear model
notmux server report-metadata --workspace app --token ci=green
```

Terminal metadata (up to 32 values of 256 characters) is listed with the
terminal and moves with it in an upgrade.

`agents` across machines connects through `ssh <host> notmux server bridge`
and lists every agent with its machine and state; unreachable machines are
reported and make the exit code 1.

## Orchestrated agents

The agent orchestration (`notmux orchestrate`) and the agent automation
(`notmux agent`) run inside the server, as notherdr runs them inside the
herdr server: the store, the launched processes and every request live
here, so they work without the app, from `notmux tui` as from the app, and a
quit app or a detached TUI interrupts nothing. They plug in as the server's
extension (`ServerExtension` in `pty_server/host.rs`): `Extension` requests
are answered on their own threads (long polls), `Event` messages tell every
client which worker pane to show or close, a run's state, and a terminal to
focus. A client that connects later asks for the live panes and shows
them. See [Agent orchestration](agent-orchestration.md) and
[Agent automation](agent-automation.md).

The server also keeps the **pane arrangement** of every project (the app's
`LayoutNode` trees, `notmux tui`'s own workspaces as `tui:` projects) and the
shared focus: clients show the server's trees and send their changes (the
app a project's whole tree after a local change, on the revision it knows;
`notmux tui` operations such as move, split, close, divide); every change
reaches every client as a `layout_changed` event. The orchestrator uses the
same operations (`notmux pane …`, `notmux layout …`). Saved in
`<config dir>/orchestration/layouts.json`.

The server keeps the **project list** too (projects with their folders,
colors, worktrees and hooks; the sidebar order): it takes it from the app's
`workspace.json` once, at its first start, and keeps it from then on. Every
client shows it — the app, `notmux tui` (also of other machines over SSH),
`notmux project …` — and every change reaches every client as a
`registry_changed` event. The app sends its own changes (on the revision it
knows); adding, deleting, renaming projects, folders and colors, and
creating and closing worktrees (`notmux project …`, `notmux worktree …`, the
TUI's project menu, apps on other machines) the server carries out itself,
with the app's lifecycle hooks, whether or not the app runs.

The server starts on demand and exits by itself after 30 seconds without
terminals and without clients.

## Architecture

```
NotMux app ──┐                       ┌── PTY ── zsh
notmux CLI ──┼── Unix socket ── notmux server ── PTY ── claude
ssh bridge ──┘   (0600, uid-checked)  └── PTY ── …
```

- **Socket**: `<config dir>/server/notmux.sock` (`~/.notmux/…`, debug builds
  `~/.notmux-dev/…`). When that path is too long for a Unix socket it moves to
  `$TMPDIR/notmux-<uid>/<hash of config dir>.sock`. One path, derived from the
  config dir; no override variables.
- **Ownership**: an exclusive `flock` on `notmux.lock` decides which process
  owns the socket. A stale socket file is replaced only by the lock holder.
- **Protocol** (version 3): length-prefixed frames. Control frames are JSON;
  terminal output and input are binary data frames
  (`crates/notmux-terminal/src/pty_server/protocol.rs`). Both sides send a
  protocol version in the handshake and refuse a mismatch with a readable
  message.
- **PTYs** are held as raw master descriptors (`pty.rs`), so they can be
  handed to another process.
- **App integration**: `PtyManager::new_with_server` keeps the existing
  `PtyManager` API. It forwards spawn, input, resize, kill and pid lookups to
  the server and feeds the server's output into the same `PtyEvent` channel as
  in-process PTYs, so views, agent detection and the remote API are unchanged.
- **Replay**: the server keeps the last 2 MB of output per terminal,
  addressed by absolute byte offsets. A client that attaches gets it before
  the live output, closed by a `ReplayEnd` message; a client that reconnects
  asks for the output after the offset it has and gets exactly that. Clients
  feed replayed output to their emulator with replies suppressed
  (`Terminal::process_replayed_output`): queries in old output, such as a
  device-attributes request, must not be answered into the running program.
  The app skips its own scrollback snapshot for a re-attached terminal. The
  first resize after an attach always reaches the program, so full-screen
  programs redraw.
- **Sizes**: each client's `Resize` is its wish for a terminal; the terminal
  gets the wish of the client with the latest input (typing from a surface
  client, any `Op`, or a `Resize` with `active`, which the app sends while
  its window is in front and the TUI on input in its chrome), else the latest
  wish. Typing from raw subscribers does not count: their emulators answer
  queries through it. When a client disconnects, its terminals take the size
  of the client active before it.
- **Server-side screen**: the server runs its own emulator per terminal. It
  answers `read`, detects agents (from the foreground process) and decides
  their state, reported in listings — for every client, over SSH too; the
  app and `notmux tui` only show it (`pty_server/lifecycle.rs`). Hooks
  first: what an agent's hooks report holds; the screen rules decide while
  no hook has reported, and under a reported `blocked` a rule that shows
  working or idle (not the idle fallback) ends the dialog. A reported
  `done` stays `done` until a client sends `seen` (a key, click or paste
  in the pane) or a new turn starts; a client's `interrupt` (Esc, Ctrl+C in
  the pane) ends a running turn. Both go with `SetAgentState`, so an older
  server only logs them.
- **Listing**: terminals are listed in start order, with the foreground
  process's command line, its current directory (after a `cd`; macOS and
  Linux — also what a restored terminal starts in) and the agent state.
- **Resources**: `Resources` answers the machine's CPU, memory and disk
  usage (`resources.rs`; one sampler thread per server, started on the first
  request, every 2 seconds; notherdr's `server.resources`). The app and
  `notmux tui` show it in their resource bar.
- **Client layouts**: clients can store an opaque layout on the server
  (`SetLayout`/`GetLayout`); it is saved with the server state.

## Upgrades without stopping terminals

`notmux server upgrade` (and any client of a newer version that finds an
older server with running terminals) asks the server to hand over. A server
that speaks an older protocol refuses newer clients; a client that meets
one asks it for the handoff in the old protocol (the handoff itself is the
same in every protocol), so the terminals move to the new server as well:

1. The old server starts `notmux server run --adopt <handoff socket>` from the
   new executable.
2. It pauses every PTY reader at a byte boundary and drains what was read.
3. It sends each terminal's metadata, replay buffer and PTY master
   descriptor (SCM_RIGHTS) to the new server.
4. On the new server's acknowledgement it exits without touching the
   terminals; the new server takes the lock and the socket.
5. Clients reconnect on their own and continue from their byte offset.

The programs in the terminals never notice. If anything fails before the
acknowledgement, the old server resumes, keeps the terminals and tells every
client why (`UpgradeFailed`). An adopted terminal's exit code is not known
(the process is no longer the server's child); its end is still noticed.

`notmux server upgrade` reports one of four outcomes (exit 0 only for the
first): the new server took over; it failed and the old server keeps every
terminal (with the reason); it failed and no server answers (terminals saved
on disk come back at the next start); or the outcome is unknown after 20 s.
`notmux server status` shows whether this platform supports the handoff
(`live handoff`, `live_handoff` in `--json`).

Every descriptor the server keeps is close-on-exec, so neither `ps` nor the
next server at an upgrade inherits the terminals' PTYs (descriptors that an
older server leaked are marked so at start and end with the next upgrade).
On macOS the server raises its soft limit of open files to 8192, as herdr
does. `notmux server status` shows `descriptors <open> of <limit>` and warns
from four fifths of the limit on; the server log warns at the same mark. At
the limit the server can start no program and accept no client.

Agent hooks in a terminal record their sessions in the server's config
directory: the server gives every terminal its `NOTMUX_CONFIG_DIR` unless the
command names one. Records an older version wrote to `~/.config/notmux`
are read while the server's own store does not exist yet.

On another machine, `notmux server upgrade --ssh <host> [--remote-command
<path>]` runs the upgrade there with the notmux installed on that host —
install the new version first. A newer app started after a self-update
upgrades its server the same way on its own.

## Restore after a restart or a stop

Every few seconds the server writes a manifest of its running terminals
(id, start order, directory, argv, size, layouts) next to the socket, and
every 30 seconds their recent output. `notmux server stop` writes both once
more before it ends the terminals (as notherdr saves its session on
shutdown). After a stop, a server crash or a machine restart, the next
server lists these terminals as **restorable** (`dormant`). A client that
spawns a terminal with the same id starts it again — with that client's
current environment, never one saved on disk — and its earlier output stays
in front. The app restores its own panes as before; `notmux tui` restores
the terminals of its saved layout.

When a restorable terminal is started again, the server itself types the
resume command of the agent conversation the agent hooks recorded for it
(`claude --resume <id>`, `codex resume <id>`, `kimi --session <id>`, … — the
19 agents notherdr resumes, with its commands), so it works the same for
every client, also on a remote machine once the agent hooks record sessions
there. It follows the "resume agent sessions"
setting (`auto_resume_agent_sessions`, read when the server starts; like
notherdr's `session.resume_agents_on_restore`, on by default). A
conversation is resumed only after its first completed turn, at most once
per server lifetime, never into a still-running agent, and not when the
agent was exited on purpose (its session-end hook, or — at a stop — an agent
that ran during this server's lifetime and had already exited). Clients
never type the command for terminals the server restored.

## Mistakes of comparable servers that this design avoids

| Problem seen elsewhere | Here |
|---|---|
| Panes inherit the server's environment, frozen at server start. A server started from an old terminal handed every new pane a stale `PATH`, `ZDOTDIR` and app binary path; agent shims then hung. | The client sends every pane's complete command: argv, cwd and the full environment, built fresh by the current app. Restored terminals get the restoring client's environment. |
| A long-lived server keeps running an outdated binary after an update. | A newer client upgrades the server in place (handoff) without stopping a terminal; an idle server is simply replaced; servers exit when unused. |
| Several overlapping environment variables select the socket. | One socket path, derived from the config directory. |
| Clients hang when the server does not answer. | Handshake and requests have deadlines; a dropped connection is re-established (15 s), then attached terminals are reported as exited. If the server cannot be reached, the app runs terminals in-process and logs why. |
| A stuck client stalls output for everybody. | Every client has a bounded queue. A client that stops reading for 3 seconds is disconnected and can re-attach. |
| Re-attaching duplicates or loses output. | Byte offsets: a reconnecting client gets exactly the missing bytes. Handoffs drain readers first; tested across repeated upgrades without a gap. |
| Server-side rendering ties the server to one kind of client. | The server only moves bytes (its own emulator is for screen reading and agent states); clients render themselves. |

For panes the server builds itself (`SpawnSpec::Shell`, used by clients on
another machine), the server's environment is cleaned first: NotMux, herdr,
tmux, screen, terminal-emulator and Claude Code session variables are
dropped, NotMux shim directories are removed from `PATH` and the user's own
`ZDOTDIR` is restored.

## Windows

- **Terminals** run in ConPTY through portable-pty (`pty.rs`, portable
  variant). Input, output, resize, kill and exit codes work as on Unix.
- **Transport**: loopback TCP instead of a Unix socket (`transport.rs`). The
  server writes `<port> <token>` to `<config dir>\server\notmux.port`; a
  client must send that token in an `Auth` message before anything else, or
  the connection is dropped. `notmux server bridge` authenticates for the
  remote client, so SSH to a Windows machine works the same way.
- **Detached start**: the server runs in its own process group without a
  console window, so closing the app's console does not reach it.
- **No upgrade handoff**: a pseudo console cannot move to another process
  (herdr's handoff is Unix-only as well). A server of another version is
  replaced once its terminals are gone; `notmux server upgrade` says so.
- **Agent detection**: Windows has no `ps`; the server reads the agent from
  the command a terminal was started with.
- WSL terminals need no session backend inside WSL; the server keeps them.

## Remote access over SSH

`ssh host notmux server bridge` connects the remote server to stdin/stdout.
SSH does authentication and encryption; no port is opened.
`pty_server::client::connect_over_ssh` speaks the protocol over that bridge
and re-establishes a dropped link.

## Known limits

- Agent hooks that talk to the app's HTTP API (status, notifications) fail
  fast while the app is closed; the orchestration does not depend on it.
- Command arguments and environment values must be UTF-8 (non-UTF-8 values
  are converted lossily or dropped).
- Output written in the last seconds before a crash may be missing from the
  restored history (saved every 30 s).
- Windows: not yet run on a Windows machine (compile-checked, and both
  Windows code paths tested on macOS); no upgrade without stopping
  terminals there.
