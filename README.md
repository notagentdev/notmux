<p align="center">
  <img src=".github/assets/notmux-icon.png" width="256" alt="NotMux">
</p>

# NotMux

A fast, native terminal multiplexer built in Rust with GPUI.
Tabs, splits, detachable windows, command palette, and automatic workspace restore.
An experimental session server keeps terminals and the coding agents in them
running without a window, and `notmux tui` shows them in any terminal, on
this machine and over SSH.

## Installation

### macOS

```bash
curl -fsSL https://raw.githubusercontent.com/notagentdev/notmux/main/install.sh | bash
```

### Linux

```bash
curl -fsSL https://raw.githubusercontent.com/notagentdev/notmux/main/install.sh | bash
```

### Windows

```powershell
irm https://raw.githubusercontent.com/notagentdev/notmux/main/install.ps1 | iex
```

**Windows builds are currently unsigned.** Windows may show an unknown-publisher or SmartScreen warning. Download only from the official [GitHub Releases](https://github.com/notagentdev/notmux/releases); the installer verifies SHA256 checksums, but these do not replace an Authenticode signature.

NotMux has two binaries: `notmux` (CLI, TUI and session server; without a command it starts the TUI) and `notmux-app` (the desktop app). Installers download the latest published GitHub Release and require a matching SHA256 checksum. On macOS, the signed and notarized app is installed to `/Applications/NotMux.app`, which carries both binaries, and `~/.local/bin/notmux` and `~/.local/bin/notmux-app` link to them. Linux installs both to `~/.local/bin`. On Windows, both install to `%LOCALAPPDATA%\Programs\NotMux` (added to `PATH`) with a Start Menu shortcut to the app.

Release targets are macOS Apple Silicon/Intel (when the corresponding ZIP is attached), Linux x86_64, and Windows x86_64. Mobile builds are experimental and are not currently released. Installation requires a published release; drafts are not available through these commands.

For maintainers: see [Desktop releases](docs/releasing.md).

## Features

### Layout & Window Management
- **Split panes** - Horizontal and vertical splits with drag-to-resize dividers
- **Grid placement** - New terminals, editors and browsers fill a row up to four panes, then start a new row
- **Tabs** - Organize terminals in tabbed containers with reordering support
- **Detachable windows** - Pop out any terminal into a separate floating window and reattach later
- **Fullscreen mode** - Focus on a single terminal with next/previous cycling
- **Minimize/restore** - Collapse terminals to their header to save space
- **Per-terminal zoom** - Adjust zoom level (0.5x to 3.0x) independently per terminal
- **Directional focus navigation** - Move focus between panes using arrow-key shortcuts

### Multi-Project Workspace
- **Project columns** - Manage multiple projects side-by-side with resizable columns
- **Sidebar** - Collapsible project list with tree view of terminals, drag-and-drop reordering, and auto-hide mode; with the session server the order is shared with `notmux tui`
- **Project metadata** - Rows show the current git branch and the listening ports of running services
- **Folder colors** - Color-code projects (red, orange, yellow, green, blue, purple, pink)
- **Project switcher** - Quick searchable project navigation overlay
- **Workspace persistence** - Auto-saves full layout, terminal state, and settings to disk

### Terminal
- **Full terminal emulation** - Powered by alacritty_terminal with complete ANSI support
- **Search** - Inline text search with regex support, case sensitivity toggle, and match count
- **Link detection** - Clickable URLs and file paths (supports `file:line:col` syntax)
- **File opener integration** - Open detected files in your editor (VS Code, Cursor, Zed, Sublime, vim, etc.)
- **Bracketed paste mode** - Proper multi-line paste handling with escape sequence injection protection
- **Shift+Enter** - Send literal newline for multi-line input (useful for Claude Code, Python, etc.)
- **Configurable scrollback** - 100 to 100,000 lines
- **Cursor blink** - Toggleable cursor blinking
- **Bell notification** - Visual indicator when a terminal rings the bell
- **Per-terminal shell selection** - Choose a different shell for each terminal
- **Select beyond the visible screen** - In the desktop app and TUI, drag to the top or bottom edge of a terminal and hold to scroll through its history. You can also use the wheel while selecting. If a program captures the mouse, hold Shift when starting the selection.
- **Context menu** - Right-click for copy, paste, select all, and link actions; "Send Right-Clicks to Pane" hands right clicks to programs with mouse support instead (with a modifier held the menu still opens), shared with `notmux tui`

### Session Persistence
- **NotMux session server (experimental)** - A backend that owns the terminals itself; see [Session Server](#session-server-experimental)
- **Session backends** - Keep terminals alive across app restarts using dtach, tmux, or screen (Unix)
- **dtach support** - Lightweight session persistence (preferred backend)
- **Auto-detection** - Automatically selects the best available backend (dtach > tmux > screen)
- **WSL session support** - Session backends work with WSL terminals on Windows
- **Session manager** - Save, load, rename, and delete named workspace sessions
- **Export/import** - Export workspaces to JSON and import them back

### Git Integration
- **Git worktree support** - Create and manage git worktrees as projects directly from the UI
- **Worktree sync watcher** - Auto-discovers new git worktrees every 30 seconds
- **Worktree auto-cleanup** - Removes stale worktree projects when paths no longer exist
- **Worktree path templates** - Configure worktree paths with `{repo}` and `{branch}` variables
- **Merge/stash on close** - Options to merge, stash, fetch, push, or delete branch when closing a worktree
- **Branch detection** - Displays current branch, handles detached HEAD
- **Diff stats** - Tracks lines added/removed with cached git status; at most one status refresh runs per project, and untracked files over 5 MB are skipped, so repos that receive thousands of generated files stay cheap

### Themes & Appearance
- **Built-in themes** - 11 themes from the notagent theme engine: dark, light, one-dark, one-light, tokyo-night, dracula, alucard, anysphere, nord-midnight, poimandres-dark, poimandres-light
- **Custom themes** - Drop notagent-format JSON themes into the custom themes directory (shared with notagent)
- **Live switching** - Theme changes apply instantly across all panes, no restart
- **Configurable fonts** - Font family, size (8-48pt), line height (1.0-3.0), and separate UI font size

### Command Palette & Overlays
- **Command palette** - Searchable list of all actions with keybinding hints
- **Custom commands** - Project-specific actions from `notmux.yaml` (`commands:` with name, command, optional cwd) appear at the top of the palette and run in a new terminal in the project
- **File search** - Fast file lookup within a project (respects .gitignore-style filtering)
- **Settings panel** - GUI for all preferences (theme, font, terminal, hooks, per-project settings)
- **Theme selector** - Live-preview theme picker
- **Keybindings help** - Categorized shortcut reference with search
- **File viewer** - Syntax-highlighted file preview with line numbers and search
- **Diff viewer** - Unified and side-by-side diff views with syntax highlighting

### Customization
- **Custom keybindings** - Override any shortcut via `keybindings.json`
- **Lifecycle hooks** - Run commands on project open/close and worktree create/close (global or per-project)
- **Per-project settings** - Override global settings per project
- **Shell configuration** - Set default shell or pick per terminal (bash, zsh, fish, cmd, PowerShell, WSL)

### Hook Terminals
- **Hook terminals** - Commands prefixed with `terminal:` in hooks spawn visible PTY terminals (e.g., `terminal: claude -p "fix rebase conflict"`)
- **Hook monitor** - Tracks execution history, status (Running/Succeeded/Failed), and duration for all hooks
- **Git hooks** - `pre_merge`, `post_merge`, `before_worktree_remove`, `worktree_removed`, `on_rebase_conflict`, `on_dirty_worktree_close`
- **Environment variables** - Hooks receive `NOTMUX_PROJECT_ID`, `NOTMUX_PROJECT_NAME`, `NOTMUX_PROJECT_PATH`, `NOTMUX_BRANCH`, `NOTMUX_TARGET_BRANCH`, etc.

### Services
- **Project services** - Define services in `notmux.yaml` with name, command, cwd, env vars
- **Docker Compose integration** - Auto-detects and manages Docker Compose services
- **Auto-start & restart** - Services can auto-start on project open and auto-restart on crash
- **Service panel** - Monitor service status (Stopped, Starting, Running, Crashed) and ports

### Agent State
- **Lifecycle state per terminal** - Every terminal that hosts a coding agent carries a state: `working`, `blocked` (needs a decision), `done` (finished, not yet looked at), `idle`, or `unknown`
- **Sidebar rollup** - Project rows show the most urgent state of their terminals, so a blocked agent in a project that is scrolled or collapsed out of view is still visible
- **One state for every client** - With the session server the server decides the state, and the app and `notmux tui` show the same; a finished turn stays `done` until you press a key, click or paste in the pane, and Esc or Ctrl+C there ends a running turn
- **Hooks first, screen second** - Agent hooks (`notmux hooks setup`) report state authoritatively; for agents without hooks herdr's detection manifests read the visible screen (22 agents, among them Claude Code, Codex, Gemini CLI, OpenCode, Cursor, Pi, Kimi Code, Antigravity, Qwen Code and GitHub Copilot)
- **Scriptable** - `notmux wait --until blocked` blocks until an agent needs you, `notmux wait-output --regex` waits for screen text, `notmux agent-explain` shows how a state was determined, and every transition lands in the event log

### Notifications
- **Notification rings & labels** - Panes get a ring and the sidebar shows the latest message when an agent needs attention
- **Terminal escape sequences** - Picks up OSC 9, OSC 99, and OSC 777 notifications from any program
- **Native OS notifications** - Forwards agent/OSC notifications to macOS Notification Center, libnotify (Linux), or Windows toasts while NotMux is in the background; toggle under Settings → General
- **Agent hooks** - `notmux hooks setup` wires Claude Code and Codex to notify on turn completion (`notmux notify` from any script works too)

### AI Tool Integration
- **Claude Code status** - Real-time service status from status.claude.com
- **Claude Code usage** - OAuth-based usage tracking (5-hour, 7-day rate limits, credits)
- **Codex status & usage** - OpenAI Codex status monitoring with OAuth token refresh
- Both integrations are opt-in via settings toggles
- **Agent orchestration** - `notmux orchestrate lead --harness notagent|notagent-lite|claude|codex` opens an orchestrator pane that directs up to 16 live worker panes; workers never spawn workers, agents start unattended with per-folder trust, and every task, result and message goes through `notmux orchestrate`. `spawn --target <pane> [--zone stack|left|right|up|down]` stacks a worker onto a pane as a tab or places it beside one. See [docs/agent-orchestration.md](docs/agent-orchestration.md)
- **Kanban board** - Every project has a board of its assignments (Planned, Queued, Running, Done, Failed, Cancelled); the user and the root plan tickets. In the app **Open Board** (title bar, command palette) shows it over the middle; `notmux tui` opens it as a pane (`prefix+shift+b`), as does `notmux pane board`; `notmux orchestrate board` prints it. Full columns scroll (mouse wheel)
- **Safe stops and retries** - A stop answers only once the worker's process is gone (SIGKILL after two seconds), so its worktree can be handed out right away; `notmux orchestrate ticket add` retries a lost answer with the same ticket id and never plans a ticket twice
- **Agent automation** - `notmux agent list|read|prompt|wait|report|start` drives a recognized agent in a pane from scripts or another agent; it runs in the session server. See [docs/agent-automation.md](docs/agent-automation.md)

### Command-Line Interface
The `notmux` binary is the CLI; without a command it starts the TUI. It also scripts the running app (authentication is automatic on first use):

```bash
notmux projects                      # list projects (* = focused)
notmux terminals                     # list terminals with names and projects
notmux run "cargo test" -t <id>      # run a command in a terminal
notmux send "hello" --enter          # type text (defaults to the current terminal)
notmux key ctrl-c                    # send a special key
notmux split down                    # split the current pane
notmux focus <terminal-id>           # focus a terminal
notmux new-terminal [project]        # create a terminal
notmux orchestrate lead --harness claude   # open an orchestrator pane (see `notmux orchestrate help`)
notmux orchestrate spawn --name w1 --harness codex --task "…"   # root: start a worker
notmux orchestrate list              # runs of my group with states and budget
notmux orchestrate ticket add --title "…"   # plan a ticket on the project's board
notmux agent prompt <agent> "…" --wait      # prompt an agent and wait for its turn
notmux read -t <id>                  # print a terminal's visible content
notmux terminals                     # …now with an agent-state column (working/blocked/done/idle)
notmux wait -t <id> --until blocked  # block until the agent needs a decision (default: blocked,done,idle)
notmux wait-output -t <id> --regex "passed|failed" --timeout 120000   # wait for screen text
notmux agent-status blocked          # report a lifecycle state (used by hooks; also working/idle/done)
notmux agent-explain -t <id>         # how the state was determined (hook vs. screen rule)
notmux add-project <path>            # add a project to the workspace
notmux notify --title "Done"         # send a notification (ring + badge + OS toast)
notmux state                         # full workspace state as JSON
notmux action '<json>'               # any raw ActionRequest
notmux events --follow               # tail the event log
notmux pane list                     # the panes of a project (also move, swap, split, resize)
notmux pane zoom self                # zoom a pane (also current, neighbor, edges, rename, process-info)
notmux project list                  # the server's projects (also get, add, focus, rename, delete)
notmux worktree create --branch feature/x --project shop --focus   # a git worktree as a project (also list, close [--merge])
notmux machine add devbox            # machines over SSH (also list, remove, status, connect)
notmux server status                 # the session server (see below)
notmux tui                           # terminal client (see below)
notmux plugin list                   # plugins (see below)
```

Every mutating action, notification, and terminal exit is appended to
`~/.config/notmux/events.jsonl` (NDJSON, rotates at 10 MB) so external tools
can observe app activity.

Inside a NotMux terminal, commands target that terminal automatically (`NOTMUX_TERMINAL_ID`). Output is tab-separated for grep/awk; pass `--json` for structured output. The same API is reachable over HTTP/WebSocket for remote instances.

### Session Server (experimental)
`notmux server` is a long-lived process that owns the terminals. Terminals and
the agents in them keep running while no window is open, across app restarts,
server upgrades and machine restarts. Pick **NotMux server (experimental)** as
the session backend in Settings → Terminal, or start the app with
`NOTMUX_SESSION_BACKEND=server`.

- **Server-side screen** - The server runs its own emulator per terminal: it renders the screen, answers the program's queries, detects agents and their state, and keeps selection, scroll position and Kitty graphics per terminal for every client
- **Many clients at once** - The app, any number of `notmux tui` windows and the CLI attach to the same server; the project list, pane layouts, focus, zoom, pane names and the sidebar order are shared between them
- **The server keeps the projects** - Projects and their folders live in the server (`orchestration/layouts.json`); the app, `notmux tui`, the CLI and apps on other machines show them and ask for changes, and the project hooks run there whether or not the app is open
- **Sizes follow you** - A terminal shown by several clients takes the size of the client you work in (your latest input, the app window in front), as herdr's foreground client; when that client leaves, the one active before takes over
- **Upgrades without stopping terminals** - `notmux server upgrade` hands every PTY to a server of the new version
- **Restore after a restart** - The server saves its terminals and their rendered history; after a stop, crash or reboot they come back, and agent conversations are resumed (`claude --resume`, `codex resume`, …)
- **Slow clients never stall the server** - A client that cannot keep up skips stale frames and gets the current screen once it catches up
- **Without any window** - `notmux server spawn|send|keys|read|wait|kill` drive terminals from scripts; named sessions (`--session work`) are separate servers

```bash
notmux server status     # version, pid, socket, terminals, open file descriptors
notmux server list       # terminals: id, pid, state, size, clients, command, cwd
notmux server agents     # terminals running an agent, with its state
notmux server upgrade    # move every terminal to a server of this version
notmux server stop       # save and stop; the next start restores the terminals
```

macOS and Linux are complete and tested; Windows is compiled and tested on
macOS but not yet run on a Windows machine. See
[docs/session-server.md](docs/session-server.md).

### Terminal Client: `notmux tui` (experimental)
A terminal client for the session server, modelled on herdr's TUI. It runs in
any terminal and organises the terminals of this machine and other machines in
workspaces of tabs of split panes; detaching leaves every terminal running.

- **Sidebar** - The NotMux projects (drag-and-drop to reorder) with their most urgent agent state and git branch with ahead/behind (`no git` for a folder without a repository), and every agent with its name from `notmux agent start <name>`
- **Projects as in the app** - "new" opens the app's Add Project dialog with a small folder browser and a search below the path; the project menu renames a project, creates, merges and closes worktrees, folds worktree groups and closes a project's panes; a closed last pane leaves the middle with a "Start Terminal" button, as the app's empty project
- **Panes as in the app** - Splits and tab stacks follow the app's layout; dropping a stack's tab on its own pane's edge pulls it out
- **Settings dialog** - Theme, indicators, sound, toasts and the agent integrations (hooks for Claude Code, Codex, OpenCode, Pi, Cursor, Kimi and more: installed, outdated, missing; installed with Enter)
- **herdr's keymap** - Prefix key, navigate, resize and copy modes, a go-to picker, rename dialogs, pane swap and border dragging, context menus and popups
- **Agent attention** - The pane's frame flashes when an agent finishes or needs input (`flash_panes`, on by default); toasts, terminal or system notifications and sounds for background agents
- **Board panes** - The project's kanban board; the mouse wheel scrolls a full column, selecting a card scrolls to it
- **Kitty graphics**, a git panel, custom commands and plugins
- **Config** - `tui.toml` with herdr's options; the focused pane's frame is optional (`show_focused_border`, off by default)

```bash
notmux tui                          # this machine (+ machines from tui-machines)
notmux tui --ssh devbox             # another machine: ssh devbox notmux server bridge
notmux tui --local --ssh a --ssh b  # several machines in one window
```

See [docs/tui.md](docs/tui.md).

### Remote Machines over SSH
- **Remote projects** - The app connects with `ssh <host> notmux server bridge` to the session server on another machine and shows that machine's projects and terminals next to the local ones
- **Shared machine list** - The app and `notmux tui` read the same `tui-machines` file
- **No open port** - SSH does authentication and encryption

### Plugins
Plugins follow herdr's plugin v1: a directory with a `notmux-plugin.toml`
declaring actions, startup and event hooks, panes and link handlers. The whole
`notmux` CLI is the plugin API.

```bash
notmux plugin install owner/repo    # clone from GitHub, build, register
notmux plugin link ./my-plugin      # register a local directory
notmux plugin list
```

### Remote Control & Companion Apps
- **Remote API** - Local HTTP/WebSocket server for remote terminal control (see `docs/remote.md`)
- **Experimental mobile app** - Flutter + Rust FFI source for Android/iOS; not currently built or released (see `docs/mobile-status.md`)
- **Web client** - Browser-based terminal access via built-in web UI
- **Secure pairing** - HMAC-SHA256 token auth with rate-limited pairing codes

### Auto-Update
- **Built-in updater** - Background update checks via GitHub Releases
- **SHA256 verification** - Updates without a valid published checksum are rejected
- **Signed macOS updates** - Replaces the complete app bundle after signature, signing-team and Gatekeeper verification; install and restart are user-triggered
- **Homebrew-aware** - Skips self-update when installed via Homebrew

### Platform Support
- **macOS** - Native traffic light buttons, extended PATH for homebrew shells
- **Linux** - Wayland maximize workaround, auto-detected shells
- **Windows** - Custom titlebar, cmd/PowerShell/WSL support with distro detection

### Resource Bar
- CPU, memory and disk usage of the machine the terminals run on, in one line below the terminals, in the app and in `notmux tui`; the values come from the session server when it is used

## Building

Requires the Rust toolchain in `rust-toolchain.toml` (edition 2024), Bun, and the platform build dependencies. macOS requires Xcode command-line tools; Linux dependencies are listed in `.github/workflows/build.yml`.

```bash
(cd web && bun install --frozen-lockfile && bun run build)
cargo build --locked --release -p notmux -p notmux-cli   # notmux-app and notmux
```

For signed macOS release ZIPs, follow [Desktop releases](docs/releasing.md).

## Running

```bash
cargo build -p notmux-cli          # the app starts the `notmux` beside it
cargo run                          # the desktop app (notmux-app)
cargo run -p notmux-cli            # the TUI (notmux)
```

## Keyboard Shortcuts

| Action | macOS | Linux/Windows |
|--------|-------|---------------|
| New terminal | Cmd+T | Ctrl+Shift+T |
| Close terminal | Cmd+W | Ctrl+Shift+W |
| Split vertical | Cmd+D | Ctrl+Shift+D |
| Split horizontal | Cmd+Shift+D | Ctrl+Alt+D |
| Navigate panes | Cmd+Alt+Arrow | Super+Alt+Arrow |
| Next/prev terminal | Cmd+Shift+]/[ | Ctrl+Tab / Ctrl+Shift+Tab |
| Fullscreen terminal | Shift+Escape | Shift+Escape |
| Command palette | Cmd+Shift+P | Ctrl+Shift+P |
| File search | Cmd+P | Ctrl+Alt+P |
| Find | Cmd+F | Ctrl+Alt+F |
| Copy | Cmd+C | Ctrl+Shift+C |
| Paste | Cmd+V | Ctrl+Shift+V |
| Zoom in/out | Cmd++/- | Ctrl+Shift++/- |
| Reset zoom | Cmd+0 | Ctrl+Shift+0 |
| Toggle sidebar | Cmd+B | Ctrl+Alt+B |
| Settings | Cmd+, | Ctrl+Shift+, |

All shortcuts are customizable via `~/.config/notmux/keybindings.json`.

**The terminal keeps its keys.** While a terminal pane has focus, only keystrokes
carrying the app modifier trigger a NotMux action — Cmd on macOS, Ctrl+Shift or
Ctrl+Alt on Linux and Windows. Everything else goes to the program running
inside the terminal, so Ctrl+D stays EOF, Ctrl+[ stays Esc, and an agent's own
shortcuts keep working instead of being swallowed by the multiplexer. The only
exceptions are keys a terminal cannot use anyway: Ctrl+Tab, Shift+PgUp/PgDn and
Shift+Escape.

## Configuration

Settings are stored in `~/.config/notmux/`:

| File | Purpose |
|------|---------|
| `settings.json` | Theme, font, shell, scrollback, hooks, and other preferences |
| `workspace.json` | The app's view (widths, focus, pinned view); its projects and layouts until the session server takes them over |
| `orchestration/layouts.json` | The session server's project list and pane trees |
| `tui-view.json` | What `notmux tui` shows and its sidebar |
| `keybindings.json` | Custom keyboard shortcuts |
| `notmux.yaml` (project root) | Project services and Docker Compose configuration |

Custom themes (notagent JSON format) live in `~/.notagent/agent/themes/*.json` and appear in the theme picker automatically.

## Documentation

| Guide | Description |
|-------|-------------|
| [Configuration](docs/configuration.md) | Settings, keybindings, custom themes, per-project overrides |
| [Lifecycle Hooks](docs/hooks.md) | Hook terminals, git hooks, environment variables |
| [Project Services](docs/services.md) | notmux.yaml, Docker Compose integration, auto-restart |
| [Git Worktrees](docs/worktrees.md) | Worktree management, sync watcher, path templates |
| [Remote Control API](docs/remote.md) | HTTP/WebSocket API, pairing, authentication |
| [Session Server](docs/session-server.md) | The server that owns the terminals: CLI, upgrades, restore, SSH |
| [notmux tui](docs/tui.md) | Terminal client: keys, `tui.toml`, plugins, named sessions |
| [Agent Orchestration](docs/agent-orchestration.md) | Orchestrator and workers, assignments, messages, kanban board |
| [Agent Automation](docs/agent-automation.md) | `notmux agent`: read, prompt and wait for agents from scripts |
| [Mobile Client](docs/mobile-status.md) | Flutter + Rust FFI mobile companion app |

## Dependencies

- **GPUI** (by [Zed](https://zed.dev)) + **gpui-component** - UI framework
- **alacritty_terminal** - Terminal emulation
- **portable-pty** - PTY management
- **smol** - Async runtime
- **tokio** + **axum** - Remote control server
- **syntect** - Syntax highlighting
- **serde_yaml** - Service config parsing

## Acknowledgments

- NotMux is built on an [Okena](https://github.com/contember/okena) core (MIT) by Contember.
- Thanks to [Zed](https://zed.dev) for [GPUI](https://www.gpui.rs), the UI framework NotMux is built on.
- The embedded browser control's scriptable API is ported from [agent-browser](https://github.com/vercel-labs/agent-browser) by [Vercel Labs](https://github.com/vercel-labs) — thanks!
- The session server, `notmux tui`, the agent automation commands and the plugin format follow [herdr](https://github.com/herdrdev/herdr). Its agent detection manifests and their engine are used under the Apache License 2.0 (see `crates/notmux-terminal/src/agent_manifests/`).

## License

MIT. Third-party licenses ship with every release in `licenses/` (macOS: `NotMux.app/Contents/Resources/licenses/`).
