# Changelog

All notable changes to NotMux are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.4.4] - 2026-12-14

### Fixed

- Terminal selections in the desktop app and TUI now extend through scrollback
  when dragging to an edge or using the mouse wheel.
- File operations reject copying or moving a directory into itself. Moves only
  fall back to copying across filesystems.
- Adding a path to `.gitignore` preserves existing rules and skips duplicates.

### Changed

- Path autocomplete runs in the background after a 100 ms pause in typing.
- Fuzzy search reuses buffers and reads less file data.

## [0.4.3] - 2026-12-14

### Changed

- An orchestrator has no limit of worker starts unless it is started with
  `--budget N`. The default of 16 starts over its whole life (taken over from
  notherdr) stopped long jobs although no worker was running any more.

### Fixed

- A stopped worker's process is gone when the stop answers (SIGKILL after
  two seconds), so its worktree can be handed out right away.
- `orchestrate ticket add` retries a lost answer with the same ticket id
  instead of risking a second ticket.
- Board columns in `notmux tui` scroll with the mouse wheel; cards below a
  full column were out of reach before.
- The app's board no longer stays at "Loading the board…" when it opens
  while the window draws (first start).
- The Add button of the TUI's Add Project dialog adds the path again, as the
  app's does; with a folder selected in the list it opened that folder, one
  level deeper with every click.

## [0.4.2] - 2026-12-08

### Added

- The session server keeps the project list (projects and their folders,
  `orchestration/layouts.json`): the app, `notmux tui`, the CLI and apps on
  other machines show the same list and ask the server for changes; project
  and worktree hooks run there, whether or not the app is open.
- `notmux tui`: "new" opens the app's Add Project dialog in the terminal,
  with a small folder browser (`..`, ↑↓, ↵/→ open, ← up, double click) and a
  search below the path.
- `notmux tui`: "Rename Project" in the project menu.
- `notmux tui`: a settings dialog (theme, indicators, sound, toasts) with
  herdr's agent integrations: which agent hooks are installed, outdated or
  missing, installed with Enter.
- `notmux tui`: dropping a stack's tab on its own pane's edge pulls it out.
- `notmux tui`: the agent row shows the agent's name from `notmux agent
  start <name>` / `agent rename` (else its kind), as herdr; a project without
  a git repository shows `no git` on its second line.
- `notmux server status` shows the server's open file descriptors and warns
  close to the limit.

### Changed

- The session server decides the agent state for every client (hooks first,
  the screen fills the gaps): the app and `notmux tui` show the same. A
  finished turn stays `done` until a key, click or paste in the pane; Esc or
  Ctrl+C there ends a running turn.
- A tab holds one pane, as in the app: dropping on the edge of a stacked
  pane splits the whole stack; older layouts with splits in tabs are
  flattened.

### Fixed

- The session server no longer leaks PTY descriptors at every `server
  upgrade` (they were not close-on-exec): after many upgrades it ran out of
  descriptors, agents blinked in and out of listings and no client could
  connect. On macOS it raises its descriptor limit to 8192, as herdr.

## [0.4.0] - 2026-12-03

### Added

- `notmux project list|get|add|focus|rename|delete`, `notmux worktree
  list|create|close [--merge]` and `notmux machine list|add|remove|status|
  connect`: the app's projects, git worktrees and SSH machines from the CLI.
- `notmux pane current|neighbor|edges|rename|process-info|zoom|input`. Zoom,
  pane names and right-click passthrough are shared by the session server:
  a pane zoomed in the TUI is fullscreen in the app and back.
- "Send Right-Clicks to Pane" in the terminal menu of the app and the TUI:
  right clicks reach programs with mouse support (with a modifier held the
  menu still opens).
- `notmux orchestrate spawn --target <pane> [--zone stack|left|right|up|down]`
  stacks a worker onto a pane as a tab or places it beside one.
- `notmux tui`: the app's project menu (create, merge and close worktrees,
  fold worktree groups, Close Project), and an empty middle with a
  "Start Terminal" button, as the app's empty project.
- The project's board opens over the whole middle; a board button sits
  beside the bell in the app.

### Changed

- A terminal shown by several clients (app, TUI windows) takes the size of
  the client the user works in: the latest input, the app window in front.
  Before, the last client to resize won, so a TUI behind another window
  could shrink a pane right after it was enlarged.
- `notmux tui` no longer opens a new workspace when the last one closes.

### Fixed

- `notmux tui`: the last pane of a project can be closed again (it closes as
  in the app, the project stays).
- `notmux tui`: the close question no longer crashes in windows narrower
  than 30 columns, and it disappears once answered.
- `notmux tui`: herdr's state icons for idle and unknown agents.

## [0.3.2] - 2026-12-01

### Fixed

- `notmux tui`: the resource bar (and the mode bar in its row) is on the
  main background again, not on a lighter band, with an app theme.
- `notmux tui`: an idle agent or workspace without a state icon keeps the
  icon's column in the sidebar, so the names stay aligned.

## [0.3.1] - 2026-12-01

### Changed

- Two binaries, as herdr and herdr-desktop: `notmux` is the CLI, TUI and
  session server without GPUI (it runs on headless hosts), and without a
  command it starts the TUI. The desktop app is `notmux-app`, started from
  the icon or with `notmux-app`; it ships `notmux` beside itself.

### Fixed

- The macOS installer puts `notmux` and `notmux-app` on `PATH`
  (`~/.local/bin` links into `/Applications/NotMux.app`); before, `notmux`
  was not found in a terminal after installing.

## [0.3.0] - 2026-11-30

### Added

- Experimental session server (`notmux server`; Windows via ConPTY and a
  token-protected loopback transport, not yet run on Windows): terminals and the
  agents in them keep running while no NotMux window is open, move to a new
  server version without stopping (`notmux server upgrade`, automatic for a
  newer client) and are restored after a server or machine restart. Choose
  the "NotMux server" session backend or set `NOTMUX_SESSION_BACKEND=server`.
  `notmux server spawn|send|keys|read|wait|resize|kill|agents|events` drive
  terminals and agents from scripts without the app (`wait --agent-state
  blocked`, `agents --machines` across SSH hosts, `events` as a JSON stream).
  Orchestrated `notmux agent` runs survive app restarts with the server.
  `notmux server upgrade` reports whether the old server kept the terminals
  when a handoff fails, and `--ssh <host>` upgrades another machine's server.
  Named sessions (`--session <name>`, `notmux session list|attach|stop`) run
  separate servers; `notmux server report-metadata` attaches values to
  terminals and workspaces for clients to show.
  See `docs/session-server.md`.
- Experimental `notmux tui`, modelled on herdr's TUI: workspaces of tabs of
  split panes over the terminals of several machines (local and
  `--ssh <host>`, or listed in `tui-machines`); a sidebar with the workspaces
  (state, git branch, ahead/behind) and every agent with its state; herdr's
  keys (`ctrl+b`) with navigate, resize and copy modes, a go-to picker with
  search and state filters, rename dialogs, pane swap, border dragging,
  context menus, notifications when an agent finishes or needs input,
  popups and custom commands, git worktree workspaces and a `tui.toml`
  config with herdr's options (keys, theme, `[ui]`, notifications delivered as
  toast, terminal or system notifications, sounds, configurable sidebar rows
  with tokens, rules and reported metadata, IME cursor, ASCII input source in
  prefix mode). Kitty graphics in panes are shown in compatible terminals.
  Plugins follow herdr's plugin v1 (`notmux plugin install|link|…`, actions,
  event and startup hooks, panes, link handlers). The layout is saved on the
  server; detaching leaves everything running; restored terminals resume their
  agent conversation. See `docs/tui.md`.
- Agent automation after herdr's `herdr agent …`, run by the session server:
  `notmux agent start|prompt|wait|read|send-keys|report|rename|focus|attach`
  start an agent in an idle shell pane, prompt it, wait for its lifecycle or
  its own report, and `notmux events --follow --json` streams the reports.
  See `docs/agent-automation.md`.
- Screen detection for 22 agents with herdr's detection manifests (among
  them OpenCode, Pi, Kimi Code, Antigravity, Qwen Code, GitHub Copilot,
  Cursor, Devin and Droid); the state an agent's own hooks report wins for
  pi, kimi, opencode, kilo, omp, mastracode and notagent.
- A kanban board for agent work in the app and the TUI.
- Remote projects over SSH, replacing the remote pair dialog.
- A resource bar in the app.

### Changed

- `clear` (and any erase-display) empties the scrollback instead of pushing
  the last screen into it, as herdr does.
- Restored scrollback stores rendered history instead of raw PTY bytes, so
  restored sessions no longer replay prompt redraws and cursor jumps.

### Fixed

- A hidden terminal cursor rests in the focused pane instead of jumping into
  the status bar.
- A closed pane frees its agent's name at once.
- Windows: the git panel bars and the title strip drag the window.
- The file search re-scans when the ignored/hidden filters change.
- Releases ship the third-party licenses (`licenses/`).

## [0.2.1] - 2026-10-25

### Fixed

- Windows: the window can be dragged by the title-bar areas again (empty
  strip above the sidebar, column headers, free space next to the top tabs).
- Codex workers record their sessions under their own pane: a codex shim
  adds `--no-daemon`, because the shared app-server daemon ran every hook in
  the environment of the terminal that started it.
- Agent panes still running when NotMux quit come back as ordinary panes
  that resume their session; panes interrupted by an earlier restart can be
  closed again.

## [0.2.0] - 2026-10-09

### Agent orchestration

- `notmux agent`: one pane can orchestrate up to four worker panes running
  notagent, Claude Code, Codex or any executable. `lead` opens an
  orchestrator, `spawn`/`assign` hand out work, `next`/`wait` block for it,
  `message`/`inbox` carry questions, `finish` reports; workers never spawn
  workers, a root has a start budget, and results are immutable. Managed
  agents start unattended (`--yolo`, `--dangerously-skip-permissions`,
  `--dangerously-bypass-approvals-and-sandbox`) with the vendor's folder
  trust written first; every such write is recorded on the run.
- Managed panes join the project's grid, show a run header line, roll up
  into the sidebar like any agent, report through `notmux terminals` and
  `/v1/state`, and are never respawned as shells. Everything they started is
  killed when NotMux quits; unfinished runs are marked interrupted on the
  next start.
- No agent is modified: notagent runs with its own `--yolo --approve` and
  the skill as appended system prompt, waiting cooperatively; `notmux hooks
  setup notagent` adds one `UserPromptSubmit` entry that drains a managed
  run's inbox into the prompt. See `docs/agent-orchestration.md`.

### Added

- A welcome screen on the first start, when the workspace has no projects,
  with an "Add project" link; the sidebar now opens by default.
- New terminals, editors and browsers fill a row to the right up to four
  panes, then start a new row below, instead of docking beneath the layout.

### Fixed

- Memory and CPU blow-up in repositories that receive many untracked files
  (e.g. a render writing thousands of frames): every file-system batch
  started another concurrent git status refresh, and each one read every
  untracked file whole. Refreshes are now single-flight per project, and
  untracked files are counted streamed, capped at 5 MB and cached. The diff
  viewer shows a placeholder for untracked files over 5 MB instead of loading
  them.
- A browser pane that is partly scrolled out of view or overlapped no longer
  draws over other terminals.
- The right panel header keeps clear of the window controls on Windows and
  Linux.

## [0.1.3]

### Fixed

- Keep History commit subjects on one line and shorten them at the end, while
  Changes and Stash directory paths continue to shorten only at the beginning.
- Includes the local hook authentication and non-destructive hook configuration
  fixes prepared for v0.1.2, which was not published.

### Updating

- Update the app and CLI together and restart NotMux. Existing token files do
  not need to be deleted.

## [0.1.2]

### Fixed

- Local agent hooks no longer lose authentication when remote tokens expire or
  a temporary request fails. Local CLI access no longer registers or rewrites
  shared token files; remote authentication remains protected.
- Preserve user-defined Claude Code and Codex hooks, settings, and Codex trust
  records during installation and removal. Repeated installation is idempotent;
  invalid, read-only, or concurrently modified configurations are not overwritten.
- Shorten Git-panel directory paths only at the beginning, using the available
  display width. The path tail stays visible in both Changes and Stash lists.

### Updating

- Update the app and CLI together and restart NotMux to activate the new local
  authentication. Existing token files do not need to be deleted.

## [0.1.1]

### Fixed

- Keep Git file lists in a consistent path order across full refreshes and
  individual file updates, preventing files from jumping between positions.
- Read the Windows installer's checksum manifest as UTF-8 text, including when
  GitHub serves it as a binary response.

### Distribution

- macOS Apple Silicon builds are Developer ID signed and notarized.
- Linux x86_64 and Windows x86_64 builds are available. Windows builds remain
  unsigned.

## [0.1.0] - 2026-08-12

First public release.

NotMux is a native terminal multiplexer written in Rust on top of GPUI. It
keeps the things a multiplexer is good at — splits, tabs, persistent sessions —
and adds the parts that a terminal alone leaves to you: multiple projects side
by side, git and worktree state where you are already looking, and a CLI that
drives the running app so everything here is scriptable.

### Layout & windows

- Horizontal and vertical splits with drag-to-resize dividers, tabbed
  containers with reordering, and directional focus navigation.
- Detach any terminal into a floating window and reattach it later.
- Fullscreen focus mode, minimize-to-header, and per-terminal zoom (0.5x–3.0x).
- Multiple projects as resizable columns, with a collapsible sidebar that shows
  each project's terminals, current git branch, and listening ports.
- Full layout, terminal state, and settings are saved to disk and restored on
  the next start.

### Terminal

- Complete ANSI emulation via `alacritty_terminal`.
- Inline search with regex, case sensitivity, and a match count.
- Clickable URLs and file paths, including `file:line:col`, opening in VS Code,
  Cursor, Zed, Sublime, vim, and others.
- Bracketed paste with escape-sequence injection protection, Shift+Enter for
  literal newlines, configurable scrollback from 100 to 100,000 lines.
- Per-terminal shell selection across bash, zsh, fish, cmd, PowerShell, and WSL.

### Session persistence

- Terminals survive an app restart through dtach, tmux, or screen on Unix, with
  automatic backend detection (dtach preferred) and WSL support on Windows.
- Named workspace sessions can be saved, loaded, renamed, and deleted, and
  workspaces export to and import from JSON.

### Git & worktrees

- Create and manage git worktrees as first-class projects, with path templates
  using `{repo}` and `{branch}`.
- New worktrees are discovered automatically every 30 seconds; stale ones are
  cleaned up when their paths disappear.
- Merge, stash, fetch, push, or delete the branch when closing a worktree.
- Branch display including detached HEAD, plus cached diff stats.
- Unified and side-by-side diff views with syntax highlighting.

### Automation & extensibility

- Lifecycle hooks on project open/close and worktree create/close, globally or
  per project, with `pre_merge`, `post_merge`, `before_worktree_remove`,
  `worktree_removed`, `on_rebase_conflict`, and `on_dirty_worktree_close`.
- Hooks prefixed with `terminal:` spawn a visible PTY pane instead of running
  blind, and the hook monitor records status and duration for every run.
- Project services and Docker Compose integration defined in `notmux.yaml`,
  with auto-start, auto-restart, and a status panel.
- Custom per-project commands in `notmux.yaml` surface at the top of the
  command palette.

### Notifications

- Panes get an attention ring and the sidebar shows the latest message when a
  long-running program or agent needs you.
- OSC 9, OSC 99, and OSC 777 escape sequences are picked up from any program.
- Native OS notifications on macOS, Linux (libnotify), and Windows while NotMux
  is in the background.
- `notmux hooks setup` wires Claude Code and Codex to notify on turn
  completion; `notmux notify` does the same from any script.

### Command-line interface

The `notmux` binary doubles as a client for the running app, authenticating
automatically on first use:

```bash
notmux projects                      # list projects
notmux run "cargo test" -t <id>      # run a command in a terminal
notmux send "hello" --enter          # type text
notmux split down                    # split the current pane
notmux read -t <id>                  # print a terminal's visible content
notmux state                         # full workspace state as JSON
notmux events --follow               # tail the event log
```

Inside a NotMux terminal, commands target that terminal automatically. Output
is tab-separated for grep and awk, or JSON with `--json`. Every mutating
action, notification, and terminal exit is appended to
`~/.config/notmux/events.jsonl` so external tools can follow along.

### Remote control & companion apps

- Local HTTP/WebSocket server for controlling terminals remotely, with
  HMAC-SHA256 token auth and rate-limited pairing codes.
- Browser-based web client served by the app itself.
- Flutter + Rust FFI companion app for Android and iOS.

### Appearance

- 11 built-in themes from the notagent theme engine: dark, light, one-dark,
  one-light, tokyo-night, dracula, alucard, anysphere, nord-midnight,
  poimandres-dark, and poimandres-light.
- Custom themes in notagent JSON format from `~/.notagent/agent/themes/`.
- Live theme switching without a restart, plus configurable font family, size,
  line height, and a separate UI font size.
- Every keybinding is overridable through `~/.config/notmux/keybindings.json`.

### Also included

- Command palette, file search, syntax-highlighted file viewer, settings panel,
  and a searchable keybinding reference.
- Background update checks against GitHub Releases with SHA256 verification;
  self-update is skipped for Homebrew installs.
- Opt-in Claude Code and Codex status and usage tracking.
- Status bar with CPU, memory, and clock.

### Platform support

- **macOS** 11 or newer, Apple Silicon and Intel — native traffic lights and an
  extended PATH for Homebrew shells.
- **Linux** x86_64 — Wayland maximize workaround, auto-detected shells.
- **Windows** x86_64 — custom titlebar, cmd/PowerShell/WSL with distro
  detection.

### Agent state

- Every terminal that hosts a coding agent carries a lifecycle state —
  `working`, `blocked`, `done`, `idle`, or `unknown`. `done` is derived: the
  agent finished and nobody has looked at the pane since; clicking or typing
  into it moves it to `idle`, typing also answers a `blocked` prompt.
- Sidebar project rows roll the state of their terminals up (blocked before
  working before done), so an agent that needs a decision in a project that
  is collapsed or scrolled out of view is still visible.
- Agent hooks report `blocked` for approval and question prompts. Hook
  reports stay authoritative while the agent runs.
- Agents without hooks are read from the visible screen with a small rule
  table per agent (Claude Code, Codex, Gemini CLI, OpenCode, Cursor). A known
  agent whose screen matches no rule shows `unknown` rather than a guess. A
  background pass covers every terminal, including ones in projects that are
  not on screen, and clears the state once the agent process is gone.
- `/v1/state` exposes a per-terminal `terminal_states` map (state, source,
  agent kind, pending notification, waiting-for-input, OSC title).
  `set_agent_activity` and `notify` accept an optional `state`.
- CLI: `notmux wait --until <states>` blocks until a terminal's agent reaches
  one of the states, `notmux wait-output <text>|--regex` blocks until the
  visible screen matches, `notmux agent-explain` shows how the state was
  determined. `notmux terminals` has a state column and `notmux agent-status`
  accepts `blocked`.
- Every effective lifecycle transition is appended to `events.jsonl` as an
  `agent_state` event with its cause — `hook`, `screen` (plus the rule that
  fired), `exit`, `notification` (a badge arrived), `seen` (the user
  dismissed it or answered), or `interrupt` (Esc / Ctrl+C in the pane).
- On platforms without a child-process probe the agent kind comes from the
  session store the agents' own hooks write, and a session end recorded
  there clears the terminal's agent state.
- A browser pane opened by an agent (`notmux browser open` from inside a
  NotMux terminal) lands in the agent's own project instead of the one the
  user is looking at; explicit `--pane`/`--project` still win.

### Known limitations

- The macOS build is ad-hoc signed rather than notarized. Gatekeeper will
  refuse the first launch; clear the quarantine flag with
  `xattr -dr com.apple.quarantine /Applications/NotMux.app` or open it once via
  right-click → Open.
- The mobile app has no text selection, pinch-to-zoom, or two-finger scrollback
  yet, and renders with the dark palette regardless of the desktop theme.
- Git status for remote (SSH) projects is not read yet, so status coloring in
  the sidebar and file explorer stays empty for them.
