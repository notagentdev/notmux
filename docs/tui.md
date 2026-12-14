# notmux tui (experimental)

A terminal client for the [session server](session-server.md), modelled on
herdr's TUI: it runs in any terminal, organises the terminals of this machine
and other machines (over SSH) in **workspaces** of **tabs** of split
**panes**, shows every agent and its state, and detaching leaves every
terminal — and every agent in it — running.

```bash
notmux tui                          # this machine (+ machines from tui-machines)
notmux tui --ssh devbox             # another machine: ssh devbox notmux server bridge
notmux tui --local --ssh a --ssh b  # several machines in one window
notmux tui --ssh devbox --remote-command ~/.local/bin/notmux
```

`notmux attach` is an alias. Without `--ssh`, the client connects to this
machine and to every machine listed in `<config dir>/tui-machines`, one per
line: `host [notmux path on host]` (`#` starts a comment). Machines that
cannot be reached are reported and skipped. The NotMux app and any number of
clients can be attached to the same server at once. Started inside a
terminal of the same server, the client never shows its own terminal.

## Concepts

- **Workspace**: the top-level container, one per repository, task or
  investigation. A new workspace is named after its directory. Its state in
  the sidebar is the most urgent state of the agents in it.
- **Pane**: a real terminal on one of the machines. Panes can be split right
  or down, swapped, resized, zoomed, renamed and closed.
- **Tab**: as in the NotMux app, panes stack: every place in the layout
  holds one or more terminals as tabs (the app's tab groups), one shown.
  There is no tab bar above the layout; each place has its own tab strip.
- **Agent states** (herdr's): `●` yellow working, `●` red blocked (needs
  you), `●` teal done (finished, not looked at), `○` green idle (seen),
  `·` unknown. The server decides them for every client, the app
  included: done turns idle once a key, a click or a paste went into the
  pane (here or in the app); Esc or Ctrl+C in the pane ends a running turn.
  They work for remote machines too.

## Screen

- **Sidebar** (26 columns, `prefix+b`): **Projects** above — the project
  list the session server keeps (the same as in the app and for `notmux
  project`), as the app lists it: folders with their projects, worktrees
  under their main project, the project's colored folder icon, its name and
  the rolled-up agent state. Every other connected machine's projects
  follow under `@ <machine>`, from that machine's server. Clicking a project
  shows its tree; a project without panes shows "Start Terminal". Deleting,
  renaming ("Rename Project") and worktrees (the project menu) are carried
  out by the project's server, whether or not the app runs. "new"
  (`shift+n`) opens the app's "Add Project" dialog with a small open
  dialog in it: target machine (when several), name, path, a search and
  the path's folders (`..` first; this machine only). `↑↓` select a folder,
  `↵`/`→` or a double click open it (its first folder is selected next),
  `←` goes up; typing in the search lists the folders below the path whose
  name holds it (nearest first, four levels deep). The name follows the
  folder until it is typed. Without a selected folder `↵ add` lets the
  machine's server make the project with a terminal; `esc` drops the
  selection, then closes; `tab` changes the field. The server's own
  workspaces follow under "workspaces". **Agents** below — every agent with
  machine (when several), workspace, name and state, local and on SSH
  machines. The last row shows the mode (PREFIX, NAVIGATE, RESIZE, COPY),
  disconnected machines and a named session, else the help key.
  Right-click for a menu.
- **Colors**: by default (`theme.name = "notmux"`) the NotMux app's theme,
  computed like the app does (page background, surfaces, text, muted,
  accent and status colors, the app's terminal palette); the app's agent
  indicators (a spinner while working, nothing when idle). herdr's themes
  stay selectable.
- **Panes**: no frames; thin lines between them. Above every pane its tab
  strip, like the app's: one tab per stacked terminal with its agent state,
  name and `×` (close), the shown tab raised (in the accent colour in the
  focused pane), `+` for a new tab in that stack. `@host` when several
  machines are connected; `↑n` while scrolled back.
- **The arrangement comes from the server**: a workspace of a listed
  project, and the workspaces made here (kept as `tui:` projects), show the
  tree of their machine's session server. Dragging, splitting, new tabs,
  closing, swapping, resizing (keys and dragged separators) and switching
  tabs go to the server as operations and come back as the new tree — in
  the app and every other client at the same time; the focus is shared as
  well. The orchestrator arranges the same trees with `notmux pane …` (see
  [Agent orchestration](agent-orchestration.md#arranging-panes)).
  SSH machines work the same way through their own server; only a machine
  whose server is older than this client gets workspaces of this client's
  own. This client keeps where it looks and its sidebar in
  `<config dir>/tui-view.json`.
- **Orchestrated workers**: the server places a worker beside its root —
  the first splits the root to the right, later ones go below the previous
  worker (notherdr's placement); a root opened with `lead` becomes a tab on
  the focused pane. Workers started while this client was away appear when
  it connects. `notmux agent focus` focuses the agent's pane; `notmux agent
  attach <target>` opens the TUI zoomed into it.
- **Drag and drop**: drag a tab onto a pane — onto its middle to stack it
  there, near an edge to put it beside (left, right) or above / below
  (top, bottom); the target zone is highlighted while dragging. Clicking a
  tab shows it. A split inside one tab of an app tab group is shown as
  further tabs of that stack.
- **Resource bar** (notherdr's): one row below the panes, centered,
  `CPU 12% | RAM 8.0/32.0 GiB | SSD 240.0/512.0 GiB` of the focused
  terminal's machine — asked from its server every 2 seconds, so an SSH
  machine shows its own values. When the line does not fit it shows the
  percentages (`CPU 12% | RAM 25% | SSD 47%`); unknown values, or a
  disconnected machine, show `--`. The disk is the one holding the server's
  working directory; its free space is what macOS reports as available,
  purgeable space included (more than `df` shows).
- **Toasts**: messages and notifications at the top right.

## Keys

The defaults are herdr's. Prefix: **`ctrl+b`**, then:

| Key | Action |
|---|---|
| `c` | new tab in the focused pane's stack (on its machine, in its directory) |
| `v` / `minus` | split right / down |
| `h` `j` `k` `l` | focus the pane to the left / below / above / right |
| `shift+h/j/k/l` | swap with that pane |
| `tab` / `shift+tab` | next / previous pane |
| `z` | zoom the focused pane |
| `x` | close pane (asks) |
| `r` | resize mode: `h/j/k/l` or arrows, `esc` ends |
| `[` | copy mode |
| `e` | open the pane's scrollback in `$EDITOR` (popup) |
| `n` / `p`, `1`–`9` | next / previous tab, tab n of the focused stack |
| `shift+t` / `shift+x` | rename / close the shown tab (= the pane) |
| `shift+p` | rename pane |
| `shift+n` | new project (the "Add Project" dialog) |
| `shift+g` | new git worktree workspace (asks for the branch) |
| `shift+w` / `shift+d` | rename / close workspace |
| `w` | workspace navigation: `up`/`down` pick, `enter` switch, `1`–`9` jump, `h/j/k/l` move focus, `esc` leave |
| `g` | go to: every agent and terminal by workspace; `/` search (name, agent, tab, workspace, branch, path), `b w i d` filter blocked / working / idle / done, `a` all, `left`/`right` previous / next workspace, `enter` go |
| `o` | go to the latest notification (an agent that finished or needs input) |
| `b` | toggle the sidebar |
| `shift+b` | the project's kanban board (opens a board pane beside the focused pane, or shows it) |
| `s` | settings dialog (theme, indicators, sound, toasts, integrations) |
| `shift+r` | reload the config |
| `?` | key help; `/` filters it |
| `q` | detach — everything keeps running |
| the prefix again | sends the prefix key to the program |

Unbound by default (bind them in the config): `previous_workspace`,
`next_workspace`, `previous_agent`, `next_agent`, `focus_agent` (1..9),
`switch_workspace` (1..9), `move_tab_previous`, `move_tab_next`,
`last_pane`, `clear_pane`, `resize_pane_left/down/up/right`.

**Copy mode** (`prefix+[`): `h/j/k/l`, `w/b/e`, `W/B/E`, `0 ^ $`, `g`/`G`,
`{`/`}`, `PageUp`/`PageDown`, `ctrl+u`/`ctrl+d`, `ctrl+f` (and `ctrl+b`
when the prefix is something else); `/` and `?` search forward / backward
(case-insensitive unless the query has upper case), `n`/`N` repeat; `v` or
`space` starts a selection, `V` selects lines, `y` or `enter` copies, `esc`
clears the selection or search, then leaves; `q` leaves. Output stays live.

**Board panes** (`prefix+shift+b`, see [Agent orchestration](agent-orchestration.md#kanban-board)):
the project's planned tickets and its orchestrated assignments in six
columns (Planned, Queued, Running, Done, Failed, Cancelled); a narrow pane
shows one column at a time. The finished columns show the newest ten cards.
The mouse wheel scrolls the column under the pointer, a card at a time; the
selection stays. Selecting a card scrolls its column to it. In a focused
board:

| Key | Card | Effect |
|---|---|---|
| arrows, `h/j/k/l` | any | select (a click selects too) |
| `n` | — | plan a ticket |
| `e` / `b` | planned | edit the title / the description |
| `J` / `K` | planned | move down / up |
| `H` | planned | hold the ticket back, or release it |
| `d` | planned | delete |
| `s` | running | stop its worker (its queued cards are cancelled) |
| `c` | queued | cancel this card; the worker runs on |
| `p` | queued, running | pause or resume the worker's queue |
| `R` | failed, cancelled | plan it again as a new ticket |
| `g` | with a live worker | go to the worker's pane |
| `a` | — | show all cards of a finished column, or the newest ten |
| `enter` / `esc` | any | open / close the full detail |
| `r` | — | reload |

The selected card's task, result and keys show below the columns.

**Text fields** (rename dialogs, filters, searches) take herdr's editing
keys: `ctrl+a/e`, `ctrl+b/f`, `alt+b/f`, `ctrl+h`/`ctrl+d`, `ctrl+u/k`,
`ctrl+w`, `alt+d`, `ctrl+y`.

**Mouse**: click panes, tabs, `+`, workspaces and agents; drag a split's
border to resize; drag in a pane to select text (copied on release; `shift`
selects even when the program uses the mouse); right-click for menus on
panes, tabs, workspaces and agents. Programs that use the mouse get clicks,
drags and the wheel. Paste is passed on as bracketed paste.

The pointer shows what the mouse does, like in the app: a resize arrow over
a split border (`ew-resize` / `ns-resize`), a hand over what a click opens
(`pointer`), a closed hand while a tab is dragged (`grabbing`), the arrow
elsewhere. `notmux tui` asks the outer terminal for these shapes with OSC 22
(CSS cursor names); the NotMux app, kitty, Ghostty and foot show them,
terminals without OSC 22 ignore the request. The NotMux app shows OSC 22
shapes of any program, and reports pointer motion without a button to
programs that ask for it (mode 1003).

## Config

`<config dir>/tui.toml` (`~/.notmux/tui.toml`), herdr's shape, names and
defaults:

```toml
[keys]
prefix = "ctrl+b"                       # or a list: ["ctrl+a", "ctrl+space"]
focus_pane_left = ["prefix+h", "ctrl+alt+h"]   # direct chords work too
zoom = ""                               # unbind

[[keys.command]]
key = "prefix+alt+g"
type = "popup"                          # popup | pane | shell | plugin_action | plugin_pane
command = "lazygit"                     # plugin types: "plugin.id.action" / "plugin.id.pane"
description = "run lazygit"             # shown in the key help
width = "80%"                           # cells or percent; default half
height = "80%"

[theme]
name = "catppuccin"                     # catppuccin-latte | terminal
[theme.custom]
accent = "#89b4fa"                      # any palette colour, #RGB or #RRGGBB

[ui]
sidebar_width = 26                      # 18–36
sidebar_start_collapsed = false
mouse_capture = true
copy_on_select = true
mouse_scroll_lines = 3
confirm_close = true
prompt_new_tab_name = true
prompt_new_workspace_name = false
pane_borders = "auto"                   # accepted, ignored (no frames, tab strips)
pane_scrollbars = true
hide_tab_bar_when_single_tab = false    # accepted, ignored (no tab bar)
tab_bar_position = "top"                # accepted, ignored (no tab bar)
status_indicators = "dots"              # dots | symbols (◐ working, × blocked, ✓ done)
show_agent_labels_on_pane_borders = false
show_focused_border = false             # NotMux extra (the app's setting): frame the
                                        # focused pane
flash_panes = true                      # NotMux extra: a pane whose agent finished or
                                        # needs input blinks its frame twice
bell = false                            # NotMux extra: terminal bell on notifications

[ui.toast]                              # notifications: an agent finished / needs input
delivery = "off"                        # herdr (a toast here) | terminal (OSC 9/777, works
                                        # over SSH) | system (terminal-notifier/osascript,
                                        # notify-send) | off
delay_seconds = 1
[ui.toast.herdr]
position = "bottom-right"               # top-left | top-right | bottom-left | bottom-right

[ui.sound]                              # played by this client, for background agents
enabled = true
path = "sounds/notify.mp3"              # optional; relative to the config dir
done_path = "sounds/done.mp3"
request_path = "sounds/request.mp3"
[ui.sound.agents]
claude = "on"                           # on | off | default (droid is off by default)

[ui.sidebar.agents]                     # herdr's sidebar rows (defaults shown)
row_gap = 0
rows = [
  ["state_icon", "machine", "workspace", "tab"],
  ["agent"],
]
[ui.sidebar.agents.rows_by_agent]
claude = [["state_icon", "agent", "state_text"], ["terminal_title_stripped"]]

[ui.sidebar.spaces]
rows = [
  ["state_icon", "workspace"],
  ["branch", "git_status"],
]

[terminal]
kitty_graphics = true

[experimental]
reveal_hidden_cursor_for_cjk_ime = false
cjk_ime_agents = ["claude", "pi", "codex"]
switch_ascii_input_source_in_prefix = false

[worktrees]
directory = "~/.notmux/worktrees"       # default: <config dir>/worktrees
```

**Sidebar tokens.** Agents: `state_icon`, `state_text`, `machine` (only with
several machines), `workspace`, `tab`, `pane` (a name you gave), `agent` (the
agent's name from `notmux agent start <name>` / `agent rename`, else its
kind), `terminal_title`, `terminal_title_stripped`, `$name`. Spaces: `state_icon`,
`state_text`, `workspace`, `branch`, `git_status`, `$name`. Values are joined
by ` · ` (one space after `state_icon`); missing values and empty rows
disappear. A token can be a table with `fg`, `bold`, `dim` and up to 16
`rules` (`equals`, `contains`, `starts_with`, `gt`, `lt`, optional
`ignore_case`, style overrides or `hide = true`); the first matching rule
wins. `$name` tokens show reported metadata:

```bash
notmux server report-metadata --token model=opus --token summary="reviewing auth"   # this terminal
notmux server report-metadata <terminal-id> --clear summary
notmux server report-metadata --workspace app --token ci=green
```

**Kitty graphics.** Images programs draw with the Kitty graphics protocol
(direct transmission, or files on this machine) are anchored where they
appeared, move with scrolling, are cropped at the pane's edges, sit under
dialogs, menus and popups, and are removed when their pane is not shown —
in outer terminals that support the protocol (kitty, Ghostty, WezTerm, …).

**IME and input sources.** `reveal_hidden_cursor_for_cjk_ime` shows the
hardware cursor where agents that hide it type, so candidate windows follow
the pane. `switch_ascii_input_source_in_prefix` switches to an ASCII layout
while prefix keys and the modes they open read keys (macOS; Windows: the
IME's alphanumeric mode), and back for terminals and text fields.

Key names: `ctrl`, `alt`, `shift`, `cmd` with letters, digits, `enter`,
`tab`, `esc`, `space`, `backspace`, arrows, `home`, `end`, `pageup`,
`pagedown`, `f1`–`f24`, and `minus`, `plus`, `comma`, `period`,
`ampersand`, `backtick`, `slash`, … `1..9` binds an indexed action.
Problems in the file are shown when the client starts or reloads; they never
stop it. The settings dialog (herdr's) has a tab per section: theme,
indicators, sound and toasts. `tab`/`←→` change the section, `↑↓` select
(a theme shows at once), `↵` applies, `esc` closes; a mouse click on a tab
or a choice works as well. Applying writes `theme.name`,
`ui.status_indicators`, `ui.sound.enabled` or `ui.toast.delivery` and keeps
the rest of the file, comments included; a theme applied closes the dialog,
`esc` brings back the theme it opened with. "integrations" lists every
agent notmux installs hooks for (claude, codex, notagent, notagent-lite,
opencode, pi, antigravity, cursor, kimi): installed, update available
(ours from another notmux), available (set up here, not installed) or not
found. The state comes from a trial run of the installer that writes
nothing; `↵ install` (shown only when an agent needs it) installs those and
reads the list again.

Custom commands get `NOTMUX_BIN_PATH`, `NOTMUX_ACTIVE_WORKSPACE`,
`NOTMUX_ACTIVE_TAB`, `NOTMUX_ACTIVE_TERMINAL_ID` and
`NOTMUX_ACTIVE_PANE_CWD`, and run in the focused pane's directory. A
**popup** floats over the layout and takes all input until its command
exits; a **pane** command opens a zoomed tab that closes with the command; a
**shell** command runs in the background.

## Layout and restore

The layout (workspaces, splits, stacks, ratios, focus, zoom, names) is saved
on the first connected server and comes back on the next `notmux tui`;
layouts saved before workspaces existed become one workspace, and the
further tabs of older layouts are stacked onto the first. After `notmux server
stop`, a server crash or a machine restart the terminals of the saved layout
are started again in their directories, behind their earlier output, and the
server resumes an agent conversation recorded by the agent hooks
(`claude --resume`, `codex resume`, …; following the "resume agent
sessions" setting). A
server upgrade (`notmux server upgrade`, or a newer client) does not
interrupt the client: it reconnects and continues.

## Design choices

- **The client emulates, the server moves bytes.** No rendering on the server,
  so the app, this client and future clients share one server.
- **New and restored terminals get a fresh environment.** Locally, from this
  client's current environment with the outer terminal's variables (an
  enclosing tmux, NotMux, herdr, the terminal emulator) removed. Over SSH, the
  remote server builds them from its own environment, cleaned the same way.
  Nothing is frozen into a long-lived process or saved on disk.
- **Two clients never fight over a terminal's size.** Every client tells the
  server the size of its view of a terminal; the server gives the terminal
  the size of the client the user works in (herdr's foreground client: the
  latest typing, paste, click or scroll; this client also claims it on any
  input in its own chrome, at most once a second). A client that leaves hands
  the size to the one active before it.
- **A listing never removes a terminal it could not know yet**: terminals
  this client started after a listing was asked for stay.
- **The terminal is always restored**, on detach, on errors and on panics.
- **Nothing waits forever**: connection, handshake and requests have
  deadlines; dropped connections are re-established, and a machine that stays
  unreachable is shown as disconnected while the others keep working.

## Named sessions

```bash
notmux tui --session work          # or NOTMUX_SESSION=work notmux tui
notmux session list                # default and named sessions, running or stopped
notmux session attach work
notmux session stop work
notmux server --session work list  # every server command takes --session
```

A named session is a separate server with its own terminals, socket and
saved state under `<config dir>/sessions/<name>`; the app always uses the
default one. The sidebar's last row shows the session's name.

## Plugins

Plugins follow herdr's plugin v1: a directory with a `notmux-plugin.toml`
manifest (`id`, `name`, `version`, `min_notmux_version`, `platforms`,
`[[build]]`, `[[startup]]`, `[[actions]]`, `[[events]]`, `[[panes]]`,
`[[link_handlers]]`; commands are argv lists run in the plugin directory).
The whole `notmux` CLI is the plugin API (`NOTMUX_BIN_PATH`).

```bash
notmux plugin link ~/src/my-plugin           # local development
notmux plugin install owner/repo/subdir      # clone from GitHub, preview, build, register
notmux plugin update [<id>…]                 # refetch; rebuild what changed
notmux plugin list | unlink <id> | uninstall <id> | enable <id> | disable <id>
notmux plugin config-dir <id>
notmux plugin action list [--plugin <id>]
notmux plugin action invoke <plugin.id.action>
notmux plugin pane open --plugin <id> --entrypoint <pane>
notmux plugin log list --plugin <id> [--tail]
```

- **Startup hooks** run when a server starts (also after an upgrade).
- **Event hooks** run on `pane.created`, `pane.exited`, `pane.closed`,
  `pane.agent_detected`, `agent.state_changed` (from the server, also
  without a client) and `worktree.created` (from this client), with
  `NOTMUX_PLUGIN_EVENT` and `NOTMUX_PLUGIN_EVENT_JSON`.
- **Actions** run from `notmux plugin action invoke` or a key
  (`type = "plugin_action"`); **panes** open as a popup, overlay (zoomed
  tab), zoomed tab, tab or split (`type = "plugin_pane"`).
- **Link handlers**: ctrl+click on a URL in a pane runs the first matching
  handler's action (`NOTMUX_PLUGIN_CLICKED_URL`); without one, http(s) links
  open in the browser.
- Commands get `NOTMUX_PLUGIN_ID`, `NOTMUX_PLUGIN_ROOT`,
  `NOTMUX_PLUGIN_CONFIG_DIR`, `NOTMUX_PLUGIN_STATE_DIR`,
  `NOTMUX_PLUGIN_CONTEXT_JSON` (workspace, tab, pane, cwd, agent, branch,
  machine, clicked URL) and the ids of the focused workspace, tab and pane;
  output goes to the plugin's log.

## Not like herdr

- herdr's online plugin marketplace (installing from GitHub works).
- Kitty Unicode placeholders, animation and shared-memory transmission.
- Workspace metadata is kept by name on the first server.
