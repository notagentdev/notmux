# Agent orchestration

NotMux can run one coding agent as an **orchestrator** (root) that directs
up to sixteen **worker** agents, each in its own pane beside the root.
Any supported CLI can be root or worker; workers never spawn workers. The
protocol is one shell command, `notmux orchestrate`, talking to the local
NotMux session server; nothing is ever typed into another agent's terminal
(except with `spawn --pane`, which types the launch into an idle shell).
This is notherdr's orchestration (`herdr orchestrate`), ported.

The orchestration runs **inside the session server** (`notmux server`),
beside the terminals, as notherdr runs it inside the herdr server: the
store, the launched processes and every request live there, so it works
the same from the app (session server backend, the default) and from
`notmux tui`, and workers keep running when a client quits. Clients only
show what the server tells them: a worker pane to insert or remove, the
state of every run, a terminal to focus. With the tmux/screen/dtach
backends the app shows no worker panes.

NotMux does not modify any agent's source or ship agent-side modes or
plugins. It starts the vendor CLIs with their own unattended flags, gives
them the orchestration skill as a system prompt (or as the first message
where no such flag exists), and talks to them through the server.

For driving agents through their terminals (start, prompt, read, wait,
report) see [Agent automation](agent-automation.md).

## Commands

```bash
notmux orchestrate register --harness <claude|codex|notagent|notagent-lite> [--budget N]
notmux orchestrate lead --harness <kind> [--budget N] [--cwd PATH] [--name TEXT] [--project ID]
notmux orchestrate spawn --name NAME --harness <kind> --task TEXT|--task-file PATH [--cwd PATH] [--pane TERMINAL] [-- <agent args…>]
notmux orchestrate spawn --name NAME --harness generic --task TEXT [--pane TERMINAL] -- <program> [args...]
notmux orchestrate assign --worker RUN_ID --name NAME --task TEXT|--task-file PATH
notmux orchestrate list | get <run-id> | task <task-id> | tasks --worker RUN_ID [--after SEQ]
notmux orchestrate message --to RUN_ID --body TEXT|--body-file PATH
notmux orchestrate inbox [--unread] [--after SEQ] [--drain] | ack <message-id>
notmux orchestrate wait [--after SEQ] [--timeout MS] | next [--after TASK_ID] [--timeout MS]
notmux orchestrate finish [--task TASK_ID] --outcome succeeded|failed --result TEXT|--result-file PATH
notmux orchestrate stop [<run-id>] | cancel [<run-id>]
notmux orchestrate hook --event stop|prompt | skill
```

The old spelling `notmux agent register|lead|spawn|assign|task|tasks|message|inbox|ack|next|finish|cancel|hook|handoff|skill`
still works; `notmux agent list|get|wait` are agent automation commands.

**Model and effort per worker** (notherdr): for the `claude` and `codex`
harnesses, arguments after `--` are appended to the adapter's own launch
flags, before the pointer prompt — `-- --model claude-opus-5-5 --effort
medium` for Claude, `-- -m gpt-6.1-sol -c model_reasoning_effort=medium`
for Codex. Flags the protocol depends on are refused with `usage`
(Claude: `--session-id`, `--settings`, `--append-system-prompt-file`, the
permission flags, `--resume`/`-r`, `--continue`/`-c`, `--print`/`-p`;
Codex: `-C`/`--cd`, the bypass and approval/sandbox flags, `--no-daemon`).
They are kept on the run as `agent_args`.

**`spawn --pane <terminal id>`** (notherdr): start the worker in an
existing idle shell pane instead of opening one; the layout does not
change. The pane must exist (`pane_not_found`), host no run or agent and
have its shell waiting at the prompt (`pane_busy`); both are checked before
a start is charged. The launch is typed into the shell as
`/bin/sh -c 'cd -- "$0" && exec "$@"' <cwd> env <run variables> <program…>`,
so neither the directory nor the variables stay behind. Stopping the
worker closes the pane; when the agent exits on its own (its shell is back
at the prompt, after a 15 s start grace) the run is `exited` and the shell
stays. Unix only.

**Worker panes.** The session server places them in the project's tree,
which every client shows: the first worker splits the root pane to the
right, later ones go below the previous worker (notherdr's placement); a
root opened with `lead` becomes a tab on the focused pane. A worker's pane
closes when its run ends. A client that was not connected when a worker
started shows it when it connects.

## Arranging panes

The server keeps every project's pane tree (the app's projects and
`notmux tui`'s own workspaces) and shows each change in every client at
once, as drag and drop in the app or the TUI does. The orchestrator (or any
script) arranges panes with `notmux pane` and `notmux layout`; results are
JSON (`{"result": …}`), errors JSON on stderr with exit status 1. A pane is
named by its terminal id (editors and browsers by slot id), or `self`.

```bash
notmux pane list [--project ID]        # every pane: project, run, name, shown, focused,
                                       # stack position, place (x, y, width, height as 0-1)
notmux pane get <pane>
notmux pane layout [<pane>] [--project ID]   # the project's tree and its panes
notmux pane move <pane> --target <pane> --zone stack|left|right|up|down [--focus]
notmux pane swap <pane> <other>
notmux pane split <pane> --side right|down|left|up [--cwd DIR] [--ratio 0-1] [--focus]
notmux pane tab <pane> [--cwd DIR] [--focus]  # a new shell stacked onto the pane
notmux pane resize <pane> --side right|down|left|up [--amount 0-1]
notmux pane ratio <pane> <0-1>
notmux pane focus <pane>               # shows its tab and focuses it in every client
notmux pane close <pane>               # kills its terminal
notmux layout export [<pane>] [--project ID]
notmux layout apply --project ID [--file PATH]   # a whole tree (stdin without --file)
```

`move` uses the app's drop zones: `stack` puts the pane onto the target as a
tab of its stack (instead of separate tabs, overflow workers can be stacked
like this), the other zones put it beside the target. Panes move within
their project; the last pane of a project cannot be closed; `layout apply`
must hold exactly the project's current panes. `split` and `tab` start the
shell on the server with the app's default shell and terminal environment.
The focus is shared by all clients, as in herdr.

The arrangement is saved in `<config dir>/orchestration/layouts.json` and
survives server upgrades and restarts. The app sends a project's tree after
each change it makes (refused when the server's tree changed meanwhile, then
the server's wins); `notmux tui` sends operations.

## Kanban board

Every project has one board. It shows the orchestration store as it is —
the project's assignments in the columns **Queued**, **Running**, **Done**,
**Failed** (failed and interrupted) and **Cancelled** (stopped or cancelled
before they reported) — and, in front of them, **Planned**: tickets planned
for the project that no orchestrator has handed out yet. A planned ticket
belongs to the project, so any orchestrator of the project finds it, also one
started later.

The user and the project's root plan tickets; workers only read (a worker
asks the root by message). Planning a ticket wakes every active root of the
project: `notmux orchestrate wait` returns a `ticket_planned` event. The root
hands a ticket out (the user can too, by queueing it on a worker); from then
on it is that assignment and no longer changes.

Steering the work from the board (the user, or the project's root):

| Action | Card | Effect |
|---|---|---|
| Hold / release | planned | A held ticket stays planned and cannot be handed out; the root skips it. A release announces it again (`ticket_planned`). |
| Stop | running | Stops the worker (like `stop <run-id>`): its process ends, its open assignments are cancelled. |
| Cancel | queued | Cancels this one assignment; the worker runs on. |
| Pause / resume queue | queued, running | The worker's current assignment runs on; `next` hands out no queued one until the queue resumes. |
| Retry | failed, cancelled | Plans the assignment again as a new ticket (same title and text). |

```bash
notmux orchestrate board [--project ID]          # the board as JSON (this pane's project)
notmux orchestrate ticket add --title T [--body B|--body-file F] [--index N] [--project ID]
notmux orchestrate ticket edit <ticket> [--title T] [--body B|--body-file F]
notmux orchestrate ticket move <ticket> --index N  # place among the planned tickets (0 = first)
notmux orchestrate ticket remove <ticket>
notmux orchestrate ticket hold <ticket> | ticket release <ticket>
notmux orchestrate ticket assign <ticket> --worker <run-id>   # queue it on a worker
notmux orchestrate ticket stop <task> | ticket cancel <task> | ticket retry <task> [--index N]
notmux orchestrate ticket pause --worker <run-id> | ticket resume --worker <run-id>
notmux orchestrate spawn --ticket <ticket> --harness <h> [--name N] …   # root: new worker with it
notmux pane board [<pane>] [--project ID] [--side S] [--ratio R]  # show the board pane
```

A ticket's title becomes the assignment's name, its body the task (the title
when the body is empty). The board pane is a pane of the server's tree like
any other: it drags, stacks and splits, and every client shows it in the
same place; opening it again shows the open one. In the app: **Open Board**
in the command palette; cards show their actions on hover and in the detail
below the columns (a click selects); a planned ticket drags onto another
planned one (reorder) or onto a queued or running card (queue it on that
worker). In `notmux tui`: `prefix+shift+b` (keys in [the TUI
docs](tui.md)). Planned tickets are saved in the orchestration store
(`store.json`, field `tickets`; a held ticket has `on_hold`, a paused worker
`queue_paused`).

`ticket add` picks the new ticket's id itself and sends the request again
with that id when the answer is lost, so a timeout never plans a ticket
twice. Other board writes are sent once. A stop (`stop`, `ticket stop`)
answers only once the worker's process is gone: SIGHUP, then SIGKILL after
two seconds; its worktree can be handed out again right away.

## Roles and limits

| Rule | Value | Enforced where |
|---|---|---|
| Live workers per root | 16 | store (`capacity_exceeded`) |
| Live workers per session server | 32 | store |
| Worker starts per root | no limit; only with `--budget N`: N starts, consumed per attempt | store (`budget_exhausted`) |
| Assignments per worker | 1 running, up to 16 queued | store (`queue_full`) |
| Task text | 64 KiB | refused, never truncated |
| Result text | 256 KiB | refused, never truncated |
| Messages | 64 KiB each, 1024 unacknowledged per recipient | `mailbox_full` |
| Workers spawning, assigning, registering | never | `root_only` before any side effect |

A worker is a leaf: it reports with `finish`, asks the root by `message`,
and waits with `next`. It cannot `spawn`, `assign`, `register`, or `lead`
(all `root_only`). Results are immutable. Messages stay inside one root's
group. Every mutating request carries a request ID; the mutation and the
record that answers a retry are one store write, so a retry after a lost
answer returns the stored answer instead of starting a second worker or
sending a second message.

`next` without `--after` delivers the assignment the worker still holds
again, so a lost answer cannot leave a task stranded as `running`; with
`--after <task-id>` (the task the worker holds) it waits for messages
only. `stop`/`cancel` take the target as `<run-id>` or `--target <run-id>`;
an option a verb does not know is an error, never silently a group stop.
IDs are validated before anything is sent.

A run whose process is gone (exit, restart) may still read its group's
history (`list`, `get`, `task`, `tasks`, `inbox`, `wait`) by its run ID;
mutations need a live identity.

## Harness matrix

| Harness | Start | Trust written before launch | Delivery of follow-up work |
|---|---|---|---|
| notagent | `--yolo --approve --session-id <run> --append-system-prompt <file> <pointer prompt>` | none (`--approve` trusts project files) | cooperative `next` |
| notagent-lite | `--approve --session-id <run> --append-system-prompt <file> <pointer prompt>` (no `--yolo`; a root without a task gets a pointer to its bootstrap file) | none (`--approve` trusts project files) | cooperative `next` |
| Claude Code | `--session-id <run> --dangerously-skip-permissions --append-system-prompt-file <file> --settings <per-run json> <pointer prompt>` | `.claude.json`: `projects.<cwd>.hasTrustDialogAccepted`, `hasCompletedOnboarding`; `settings.json`: `skipDangerousModePermissionPrompt` | Stop hook + UserPromptSubmit hook from the per-run settings |
| Codex | `-C <cwd> --dangerously-bypass-approvals-and-sandbox <pointer prompt>` (codex 0.155 refuses `-a` beside the bypass flag) | `config.toml`: `[projects."<cwd>"] trust_level = "trusted"` (also immediate child git repos), `check_for_update_on_startup = false`, `[notice.model_migrations]` for a pinned `model` | cooperative `next` |
| generic | the given argv | none | none; the exit code is the result |

The bootstrap every agent receives is `resources/skills/notmux-orchestration/SKILL.md`
plus a role banner with the run facts. notagent, notagent-lite and Claude get it as the
appended system prompt; Codex has no system-prompt flag, so it is prepended
to the task document. The pointer prompt names the task file; the agent
reads it.

Vendor files NotMux modifies, and how to undo them:

- `~/.claude.json` (or `$CLAUDE_CONFIG_DIR/.claude.json`): remove the
  project's `hasTrustDialogAccepted`; `~/.claude/settings.json`: remove
  `skipDangerousModePermissionPrompt`.
- `~/.codex/config.toml` (or `$CODEX_HOME/config.toml`): remove the
  `[projects."…"]` table, `check_for_update_on_startup`, and the
  `[notice.model_migrations]` entry.
- `~/.notagent/agent/hooks.json`: one `UserPromptSubmit` entry gated on
  `NOTMUX_RUN_ID` that drains the run's inbox into the prompt's context
  (notagent already delivers a prompt hook's stdout as context). It is
  written beside the existing status hooks by `notmux hooks setup notagent`
  and removed by `notmux hooks uninstall notagent`. Nothing else is written
  into the notagent directory.
- `~/.notagent-lite/agent/hooks.json` (or `$NOTAGENT_LITE_AGENT_DIR`): the
  same entry, plus the status hooks (no permission events: notagent-lite has
  none), written by `notmux hooks setup notagent-lite` and removed by
  `notmux hooks uninstall notagent-lite`.

Every trust write is recorded on the run (`trust_writes` in
`notmux orchestrate get <run>`).

## Environment of a managed process

| Variable | Meaning |
|---|---|
| `NOTMUX_RUN_ID` | the run; `notmux orchestrate` reads it as identity |
| `NOTMUX_PARENT_RUN_ID` | the root (workers) |
| `NOTMUX_AGENT_ROLE` | `root` or `worker` |
| `NOTMUX_AGENT_HARNESS` | `notagent`, `claude`, `codex`, `generic` |
| `NOTMUX_TASK_FILE` | the assignment document (workers) |

Ordinary shells never inherit these variables, so a shell opened from a
worker pane cannot impersonate it.

## Delivery modes

- **Cooperative** (notagent, Codex, and Claude when its hook hands over):
  the worker runs `notmux orchestrate next`, which blocks until an assignment or
  messages arrive, or the timeout elapses (default 100 s, below the 120 s
  default of Claude Code's Bash tool).
- **Hook** (Claude Code only): at the end of a turn the per-run Stop hook
  runs `notmux orchestrate hook --event stop`. If the current assignment is
  unreported, the first such stop answers at once with the instruction to
  report; a later one (the payload's `stop_hook_active`) waits for messages
  instead, so a worker waiting for the root is not nudged in a loop.
  Otherwise the hook waits up to 540 s inside Claude's 600 s hook timeout
  for the next assignment or messages and continues the conversation with
  them (`decision: block`). When nothing arrives it hands over to
  cooperative `next`, so a worker never idles at the prompt.
  `UserPromptSubmit` drains unread messages into the prompt's context.

Messages are repeated in every hook delivery and every `next` until
acknowledged. Hooks never acknowledge: a hook's stdout does not prove the
harness passed it to the model, so only the agent marks a message read,
with `notmux orchestrate ack <id>` (every delivered message carries its id and
this instruction). The explicit `inbox --drain` command acknowledges, and
only after its output was written and flushed; a failed write acknowledges
nothing. notagent caps hook output at 4000 UTF-16 code units; the
prompt-hook drain counts in those units, delivers only messages that fit
whole, and names at most ten of the rest as still unread.

Measured shell-tool limits: Claude Code's Bash tool defaults to 120 s
(`BASH_DEFAULT_TIMEOUT_MS`), hence the 100 s `next`; notagent's bash tool
and Codex's shell showed no cap below that in the versions tested.

## Lifecycle and exit codes

Process state (`starting`, `running`, `exited`, `lost`), assignment state
(`queued`, `running`, `succeeded`, `failed`, `cancelled`, `interrupted`)
and availability (`starting`, `busy`, `waiting`, `idle`, `stopped`) are
kept apart. A generic worker's exit code decides its assignment (0 =
succeeded). A reported worker whose process exits before `finish` leaves
its assignment `interrupted`. A root exit interrupts its group. Managed
processes are terminals of the session server: they keep running when the
app or `notmux tui` quits, and a server upgrade (`notmux server upgrade`, or
a newer client) hands them to the new server with their runs. Only when
the server itself stops are they gone; on its next start every run that was
live is `lost`, its open assignments `interrupted`, its root `interrupted`.
The app keeps such panes in the layout as inert panes whose header names
the interrupted run (`agent · run <id> · interrupted · process lost`); they
never start a shell or reattach, and closing one forgets it.
`notmux orchestrate list --run <id>` (or `tasks`, `inbox`) reads the run's
group history from any pane.

`notmux orchestrate` exits 0 on success, 1 on an API error (stderr carries
`<code>: <message>`), 2 on a usage error.

## Storage

`<config dir>/orchestration/store.json` (version 3), written atomically by
one writer; a mutation that changes nothing costs no write. The previous
version-2 prototype store is migrated and kept as `store.v2.json`. A
document that cannot be read (invalid JSON, wrong schema, unknown or newer
version) disables orchestration with a `storage_failed` error naming the
file; it is never replaced by an empty store. Per-run files live in
`orchestration/runs/<run id>/` (`task.md`, `system-prompt.md`,
`claude-settings.json`).

A launch is planned, prepared (trust files, executable) under the 30 s
launch deadline, and committed. If the run cannot be recorded as started
after its process is up, the process is killed and the pane removed again,
and the run is `lost` with the error.

Every request is a server `Extension` request answered on its own server
thread, so `wait` and `next` block without holding up other clients; the
server sends the clients events (pane inserted or removed, run state,
focus) after a request committed. The project of a terminal comes from the
app's `workspace.json`; a terminal outside the app's projects (a
`notmux tui` workspace) counts as the project of its working directory.

The request-id check runs inside the single store writer, in the same
write as the operation, so concurrent retries of one request apply it
once and a different payload under the same id is a conflict. A launch
reserves its request id when the intent is recorded; a failed start
releases it.

The intent also records the terminal id the process will get, so a
process that exits before its start is recorded is still found: its exit
is recorded (a generic worker's exit code decides its task, a reported
task is interrupted), and the start never sets the finished run back to
`running`.

A confirmed stop wins over a start in progress. Right before the process
is started the run is checked (not stopped, root active, deadline not
passed); a stop confirmed earlier means the program never runs. Right
after the start it is checked again: a stop that committed in between
either finds the new terminal registered (its kill works) or is seen by
this check, which kills the process before its pane is shown. As a last
line, recording the start is refused for a stopped run.

The launch deadline covers preparation and the wait before the process
start. Preparation is cancelled at the deadline: adapters check the
cancel flag before every write, and a trust file locked by another editor
is waited for only until then. A write already in progress when the
deadline passes finishes (one atomic, idempotent file replacement);
nothing starts after it. The process start itself is a local PTY spawn
and is not separately time-bounded. Waiters (`next`,
`wait`) sleep until a command actually changed the store; an answer that
changed nothing notifies nobody, so a waiting worker does not wake itself.

## Non-goals

No cascades (workers never spawn), no dashboard, no remote (paired-token)
access (only clients of the local session server), no automatic merging of
worker results (the root integrates), and no changes to any agent's own
source, modes or hook contract.
