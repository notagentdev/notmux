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
- **Tab**: a layout inside a workspace (`agents`, `logs`, `server`, …).
- **Pane**: a real terminal on one of the machines. Panes can be split right
  or down, swapped, resized, zoomed, renamed and closed.
- **Agent states** (herdr's): `●` yellow working, `●` red blocked (needs
  you), `●` teal done (finished while you did not look), `○` green idle
  (seen), `·` unknown. Done turns idle once the pane was visible. States come
  from the server, so they work for remote machines too.

## Screen

- **Sidebar** (26 columns, `prefix+b`): **Spaces** above — each workspace
  with its state and, for local directories, its git branch and ahead/behind
  counts (refreshed every 1.5 s); **Agents** below — every agent with machine
  (when several), workspace, tab, name and state. Agents not shown in any tab
  are listed as "not open". Click a workspace to switch, an agent to go to
  it; right-click for a menu.
- **Tab bar**: the active workspace's tabs with their state, `+` for a new
  tab, and on the right disconnected machines, the workspace and the mode
  (PREFIX, NAVIGATE, RESIZE, COPY).
- **Panes**: a tab with one pane shows it without frame; split tabs give
  every pane a frame with its name in the top border, the focused one in the
  accent colour. `@host` when several machines are connected; `↑n` while
  scrolled back.
- **Toasts**: messages and notifications at the top right.

## Keys

The defaults are herdr's. Prefix: **`ctrl+b`**, then:

| Key | Action |
|---|---|
| `c` | new tab (on the focused terminal's machine, in its directory) |
| `v` / `minus` | split right / down |
| `h` `j` `k` `l` | focus the pane to the left / below / above / right |
| `shift+h/j/k/l` | swap with that pane |
| `tab` / `shift+tab` | next / previous pane |
| `z` | zoom the focused pane |
| `x` | close pane (asks) |
| `r` | resize mode: `h/j/k/l` or arrows, `esc` ends |
| `[` | copy mode |
| `e` | open the pane's scrollback in `$EDITOR` (popup) |
| `n` / `p`, `1`–`9` | next / previous tab, tab n |
| `shift+t` / `shift+x` | rename / close tab |
| `shift+p` | rename pane |
| `shift+n` | new workspace |
| `shift+g` | new git worktree workspace (asks for the branch) |
| `shift+w` / `shift+d` | rename / close workspace |
| `w` | workspace navigation: `up`/`down` pick, `enter` switch, `1`–`9` jump, `h/j/k/l` move focus, `esc` leave |
| `g` | go to: every agent and terminal by workspace; `/` search (name, agent, tab, workspace, branch, path), `b w i d` filter blocked / working / idle / done, `a` all, `left`/`right` previous / next workspace, `enter` go |
| `o` | go to the latest notification (an agent that finished or needs input) |
| `b` | toggle the sidebar |
| `s` | settings (theme, sidebar, reload config) |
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

**Text fields** (rename dialogs, filters, searches) take herdr's editing
keys: `ctrl+a/e`, `ctrl+b/f`, `alt+b/f`, `ctrl+h`/`ctrl+d`, `ctrl+u/k`,
`ctrl+w`, `alt+d`, `ctrl+y`.

**Mouse**: click panes, tabs, `+`, workspaces and agents; drag a split's
border to resize; drag in a pane to select text (copied on release; `shift`
selects even when the program uses the mouse); right-click for menus on
panes, tabs, workspaces and agents. Programs that use the mouse get clicks,
drags and the wheel. Paste is passed on as bracketed paste.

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
pane_borders = "auto"                   # auto (when split) | always | never
pane_scrollbars = true
hide_tab_bar_when_single_tab = false
tab_bar_position = "top"                # top | bottom
status_indicators = "dots"              # dots | symbols (◐ working, × blocked, ✓ done)
show_agent_labels_on_pane_borders = false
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
several machines), `workspace`, `tab`, `pane` (a name you gave), `agent`,
`terminal_title`, `terminal_title_stripped`, `$name`. Spaces: `state_icon`,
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
stop it. Choosing a theme in settings writes `theme.name` and keeps the rest
of the file.

Custom commands get `NOTMUX_BIN_PATH`, `NOTMUX_ACTIVE_WORKSPACE`,
`NOTMUX_ACTIVE_TAB`, `NOTMUX_ACTIVE_TERMINAL_ID` and
`NOTMUX_ACTIVE_PANE_CWD`, and run in the focused pane's directory. A
**popup** floats over the layout and takes all input until its command
exits; a **pane** command opens a zoomed tab that closes with the command; a
**shell** command runs in the background.

## Layout and restore

The layout (workspaces, tabs, splits, ratios, focus, zoom, names) is saved on
the first connected server and comes back on the next `notmux tui`; layouts
saved before workspaces existed become one workspace. After a server crash or
a machine restart the terminals of the saved layout are started again in
their directories, behind their earlier output, and an agent conversation
recorded by the agent hooks is resumed (`claude --resume`, `codex resume`, …;
local terminals, following the app's "resume agent sessions" setting). A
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
- **Two clients never fight over a terminal's size.** A client resizes a
  terminal when its own view of it changes; a resize by another client is
  followed, not undone.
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
default one. The tab bar shows the session's name.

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
