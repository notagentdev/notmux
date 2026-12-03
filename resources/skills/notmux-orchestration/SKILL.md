---
name: notmux-orchestration
description: Direct up to sixteen worker agents in NotMux panes, or work as one of them. Use when a task is large enough to split across independent workers, or when NOTMUX_RUN_ID is set in your environment.
---

# NotMux agent orchestration

NotMux runs one **root** (the orchestrator) and up to sixteen **workers** in
panes beside it. Every participant talks to NotMux with one command,
`notmux orchestrate`, over the local NotMux session server. Nothing is typed
into another agent's terminal; work and messages travel through NotMux.

Your identity comes from the environment NotMux set for your process:

- `NOTMUX_RUN_ID` — your run ID. `notmux orchestrate` reads it automatically.
- `NOTMUX_AGENT_ROLE` — `root` or `worker`.
- `NOTMUX_PARENT_RUN_ID` — the root's run ID (workers only).
- `NOTMUX_TASK_FILE` — the file with your current assignment (workers only).

An agent that was not launched by NotMux can become root from its own pane
with `notmux orchestrate register --harness <claude|codex|notagent|notagent-lite>`.

Rules NotMux enforces, so do not try to work around them:

- Only the root spawns, assigns, and registers. **Workers never start
  workers.** A worker that needs help sends a message to the root.
- A root has at most **16 live workers** and a fixed **start budget**;
  `notmux orchestrate list` shows both.
- A worker runs **one assignment at a time**; further assignments queue in
  order.
- Every result is reported once and never changes.
- Messages stay inside one root's group.

## Commands

`notmux orchestrate …` are **shell commands**: run them with your shell
(bash) tool exactly as written. They are not tools of your own, and there is
no tool named `notmux`, `finish` or `next`.

All commands print JSON on stdout. Errors go to stderr with exit status 1
and a stable `code` such as `root_only`, `capacity_exceeded`,
`budget_exhausted`, `already_finished`, `pane_not_found`, `pane_busy`.

| Command | Who | What |
|---|---|---|
| `notmux orchestrate register --harness <claude\|codex\|notagent\|notagent-lite> [--budget <n>]` | a pane that wants to become root | Bind this pane as root. Idempotent. |
| `notmux orchestrate lead --harness <h> [--budget <n>] [--cwd <dir>] [--name <text>]` | any pane that is not a worker | Open a new orchestrator pane. A worker is refused (`root_only`). |
| `notmux orchestrate spawn --name <name> --harness <h> --task <text> \| --task-file <file> [--cwd <dir>] [--pane <terminal-id> \| --target <pane> [--zone stack\|left\|right\|up\|down]] [-- <agent args…>]` | root | Start a worker with its first assignment. Prints the run and the task. `--pane` uses an existing idle shell pane and keeps the layout; `--target` puts the new pane onto (stack, the default) or beside that pane; for claude/codex, args after `--` (such as `--model …`, `--effort …`) are added to the launch. |
| `notmux orchestrate spawn --name <n> --harness generic --task <t> [--pane <terminal-id>] -- <program> [args…]` | root | Start any executable; its exit code is the result. |
| `notmux orchestrate assign --worker <run-id> --name <name> --task <text> \| --task-file <file>` | root | Queue another assignment on a running worker. |
| `notmux orchestrate list` | any | Every run of your group with process state, availability, and the root's budget. |
| `notmux orchestrate get <run-id>` | any | One run. |
| `notmux orchestrate task <task-id>` | any | One assignment with its result. |
| `notmux orchestrate tasks --worker <run-id> [--after <seq>]` | any | A worker's assignments in order. |
| `notmux orchestrate message --to <run-id> --body <text>` | any | Send a message inside the group. |
| `notmux orchestrate inbox [--unread] [--after <seq>] [--drain]` | any | Read your messages. `--drain` also acknowledges them. |
| `notmux orchestrate ack <message-id>` | any | Acknowledge a message. |
| `notmux orchestrate wait [--after <seq>] [--timeout <ms>]` | root | Block until something happened in the group (events with sequence numbers). |
| `notmux orchestrate next [--after <task-id>] [--timeout <ms>]` | worker | Block for the next assignment or pending messages. Without `--after`, an assignment you still hold is delivered again (so a lost answer cannot strand it); pass `--after <task-id>` while you hold it to wait for messages only. |
| `notmux orchestrate finish --task <task-id> --outcome succeeded\|failed --result <text> \| --result-file <file>` | worker (or root for any task) | Report the result of an assignment. |
| `notmux orchestrate finish --outcome succeeded\|failed --result <text>` | root | Close the orchestration; every worker is stopped. |
| `notmux orchestrate stop [<run-id>]` | root: one worker, or the whole group when no run is named; worker: itself | Stop and cancel open assignments. |

**Messages stay unread until you acknowledge them.** However a message
reaches you (from `next`, `inbox`, or pasted into your prompt by a hook),
run `notmux orchestrate ack <message-id>` once you have read it. NotMux
cannot tell whether a delivery reached you, so an unacknowledged message is
delivered again and again.

Task and result texts are limited (64 KiB task, 256 KiB result); a limit is
an error, never a truncation. Prefer `--task-file` and `--result-file` for
long texts.

## If you are the root

1. Decide the split. Independent, well-bounded pieces only; a worker cannot
   ask you questions while it works except by message, so put every
   constraint, acceptance criterion, and file boundary into the task text.
2. `notmux orchestrate spawn` one worker per piece (at most sixteen live at
   once). Give each worker its own working directory or clearly disjoint
   files; workers do not coordinate with each other unless you tell them to.
3. Loop: `notmux orchestrate wait --after <last sequence>` and react to
   events: `assignment_finished` → `notmux orchestrate task <task-id>` to
   read the result; `message_sent` addressed to you →
   `notmux orchestrate inbox --unread` and answer with
   `notmux orchestrate message`.
4. Queue follow-up work with `notmux orchestrate assign`. A worker that
   reported its assignment blocks in `next` and picks the queued one up
   immediately.
5. Integrate the results yourself. Workers never merge, push, or touch each
   other's files.
6. When everything is integrated,
   `notmux orchestrate finish --outcome … --result …` with a summary. That
   stops the workers.

A worker's result is its report; verify it (run the tests, read the diff)
before you build on it. Worker panes sit beside yours.

### Arranging panes

The server places each worker pane (right of yours, then below the previous
worker) and every client shows the same arrangement. To start a worker
elsewhere, give `spawn` a place: `--target <pane> [--zone stack|left|right|up|down]`
(default `stack`: a tab of the target's stack, e.g. `--target <worker
terminal>` to stack workers instead of opening more rows). To arrange
panes afterwards, use `notmux pane` (JSON output; a pane is a terminal id,
or `self`):

| Command | What |
|---|---|
| `notmux pane list` | Every pane with its project, run, name, whether it is shown, and its place (x, y, width, height as 0–1). |
| `notmux pane move <pane> --target <pane> --zone stack\|left\|right\|up\|down` | `stack` puts the pane onto the target as a tab; the other zones put it beside the target. |
| `notmux pane swap <pane> <other>` | Exchange two panes. |
| `notmux pane split <pane> --side right\|down [--ratio 0-1]` / `notmux pane tab <pane>` | A new shell beside / stacked onto a pane. |
| `notmux pane resize <pane> --side … [--amount 0-1]`, `notmux pane ratio <pane> <0-1>` | Sizes. |
| `notmux pane focus <pane>`, `notmux pane close <pane>` | Show and focus a pane; close it (kills its terminal). |
| `notmux pane current`, `notmux pane neighbor <pane> --side …`, `notmux pane edges <pane>` | This pane; the shown pane across a side; per side the project's edge or the neighbor. |
| `notmux pane rename <pane> <name>\|--clear`, `notmux pane zoom <pane> [--on\|--off]` | Name a pane for every client; zoom it over its project. |
| `notmux pane process-info <pane>` | pid, command, cwd, the program in the foreground, the agent and its state. |
| `notmux layout export` / `notmux layout apply --project ID` | The whole tree as JSON. |

Panes move only within their project. Stack overflow workers onto a worker
pane instead of opening more columns.

### The project's board

The project has a kanban board: tickets planned for later (by the user or by
you) in front of every assignment of the project (queued, running, done,
failed). Planned tickets are work you have to do: when
`notmux orchestrate wait` returns a `ticket_planned` event, or when you start,
read them with `notmux orchestrate board` (cards in column `planned`, in
order: the first one first). Skip cards with `"on_hold": true`; the user
holds them back, and you get a new `ticket_planned` event when one is
released. The user may also stop or cancel your workers' cards, pause a
worker's queue, or queue a ticket on a worker from the board; you see that as
the usual `worker_stopped` / `assignment_finished` events.

| Command | What |
|---|---|
| `notmux orchestrate board` | The board as JSON: `cards` (column, ticket_id, task_id, title, body, worker, state, result) and `runs`. |
| `notmux orchestrate ticket add --title <t> [--body <b>\|--body-file <f>] [--index <n>]` | Plan a ticket (for work you want to do later). |
| `notmux orchestrate ticket assign <ticket> --worker <run-id>` | Queue a planned ticket on a running worker. |
| `notmux orchestrate spawn --ticket <ticket> --harness <h> [--name <n>] [--cwd <dir>]` | Start a worker with the ticket as its first assignment (name defaults to the title). |
| `notmux orchestrate ticket edit <ticket> …`, `ticket move <ticket> --index <n>`, `ticket remove <ticket>` | Change, reorder or delete a planned ticket. |

A handed-out ticket becomes that assignment and no longer changes; its result
is the assignment's result. Workers cannot plan tickets.

## If you are a worker

1. Read `NOTMUX_TASK_FILE` completely. It is your only assignment.
2. Do exactly that assignment in your working directory. Do not start other
   agents, do not create worktrees or branches unless the task says so, do
   not push.
3. If the task is impossible or ambiguous, do the possible part and say what
   is missing in your result; for a blocking question send
   `notmux orchestrate message --to $NOTMUX_PARENT_RUN_ID --body …` and wait
   for the answer with `notmux orchestrate next --after <your task id>`
   (repeat it until messages arrive; `--after` keeps your own task from
   being handed to you again).
4. Report with `notmux orchestrate finish --task <task-id> --outcome
   succeeded|failed --result …`. The task ID is in the assignment file
   header and in `notmux orchestrate list`. Include: what you changed
   (files), how you verified it, what you did not do.
5. Then `notmux orchestrate next`. It blocks until the root assigns more
   work, returns pending messages, or tells you that you are stopped. When
   it returns a task, work on it and report the same way. When it says
   `stopped`, you are done.

Check `notmux orchestrate inbox --unread` when a step takes long; the root
may have sent constraints or a stop request.
