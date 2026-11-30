# Agent automation

Control a recognized coding agent in a pane from scripts or from another
agent: start it in a shell, prompt it, read it, wait for its lifecycle, and
let it report its own result. This is notherdr's `herdr agent …`, ported;
it runs in the session server, so it works the same from the app (session
server backend) and from `notmux tui`. For a root agent that directs
workers through assignments and results instead of typed prompts, see
[Agent orchestration](agent-orchestration.md).

## Agents and targets

An agent is the recognized coding agent currently running in a terminal:
one of the 22 kinds with a screen-detection manifest, herdr's (`amp`,
`antigravity`, `claude`, `cline`, `codex`, `copilot`, `cursor`, `devin`,
`droid`, `gemini`, `grok`, `hermes`, `kilo`, `kimi`, `kiro`, `letta`,
`maki`, `muse`, `opencode`, `pi`, `qodercli`, `qwen`; see
`crates/notmux-terminal/src/agent_manifests/`). As in herdr, a known agent
no rule matches reads as idle, and for pi, kimi, opencode, kilo, omp,
mastracode, notagent and notagent-lite the state their hooks report wins
over the screen. Commands take a **target**: a unique live agent
name, or the terminal id that currently hosts the agent (`agent list` shows
both). Names match `[a-z][a-z0-9_-]{0,31}` and are unique among live agents;
a name is freed when its agent leaves the pane or the pane closes.

## Commands

```bash
notmux agent list
notmux agent get <target>
notmux agent read <target> [--source visible|recent|recent-unwrapped|detection|agent-output] [--lines N]
notmux agent send-keys <target> <key> [key ...]
notmux agent prompt <target> <text> [--wait] [--until STATUS]... [--timeout MS] [--ready-timeout MS] [--confirm]
notmux agent rename <target> <name>|--clear
notmux agent focus <target>
notmux agent wait <target> [--until STATUS]... [--timeout MS]
notmux agent wait <target>... --for report|idle|error|blocked|exited|any [--for ...] [--timeout MS] [--after-seq N] [--lines N]
notmux agent report <target|self> --state done|blocked|failed [--summary TEXT] [--artifact PATH]...
notmux agent attach <target>
notmux agent start <name> --kind KIND --pane TERMINAL [--timeout MS] [--wait-ready] [--trust-folder] [--auto-continue N] [--auto-continue-delay MS] [-- <agent-args...>]
notmux agent explain [--terminal ID]
notmux events --follow --json
```

Results print as JSON (`{"result": …}`); `read` prints the text itself.
Errors print `{"error": {"code", "message"}}` on stderr with exit status 1;
invalid syntax exits with status 2. Codes: `agent_not_found`,
`agent_name_taken`, `invalid_agent_name`, `agent_not_ready`,
`agent_blocked`, `agent_prompt_stalled`, `agent_prompt_unconfirmed`,
`agent_not_running`, `pane_not_found`, `pane_busy`, `timeout`.

## Status and activity

`agent_status` is `working`, `blocked` (an approval or question dialog),
`idle`, `done` or `unknown`. `done` is `idle` not yet seen: it follows a
turn and lasts until `agent focus` or the next prompt. Each agent also
carries `activity`, which refines the status: `starting`, `ready` (started
with `agent start` and not prompted yet), `working`, `waiting_background`
(at the prompt while a background shell still runs — Claude's footer
counter), `blocked_dialog` (with the dialog text in `activity_detail`),
`error_capacity` and `error_disconnected` (Codex's capacity and reconnect
lines; `error_retries` counts errors since the last prompt), `idle`,
`reported_done`, `reported_blocked`, `reported_failed`, `unknown`. The
server reads every agent once a second.

## Start and prompt

`agent start` types the kind's executable (herdr's: `agy` for antigravity,
`cursor-agent` for cursor, `kiro-cli` for kiro, else the kind) with the
arguments after `--` into an existing idle shell pane (the shell itself in
front, nothing running) and returns once the expected agent is detected
there and idle, at the earliest 3 seconds after the launch (herdr's settle
delay); it never changes the layout. A startup dialog fails it with
`agent_not_ready` and the dialog text. `--timeout` (default 30000) must be
greater than 3000 and at most 300000 ms. `--trust-folder` first writes the
agent's own per-folder trust record for the pane's directory (Claude:
`hasTrustDialogAccepted` in `.claude.json`; Codex: `trust_level =
"trusted"` in `config.toml`) and lists them at `.result.trust_writes`.
`--auto-continue N [--auto-continue-delay MS]` submits `continue` when the
agent stays on a capacity or disconnect error, after a back-off that
starts at 20000 ms and doubles per attempt, at most N times
(`.auto_continue.used`). The arguments are kept as `launch_args`.

`agent prompt` submits the text plus a delayed Enter, in bracketed paste
when the agent enabled it. A `blocked` agent gets `agent_blocked` without
any input; answer the dialog with `agent send-keys` (`esc`, `enter`, `up`,
`ctrl+c`, …). An agent that is not ready yet is retried for
`--ready-timeout` ms (default 30000). The prompt starts a new turn: the old
report is cleared. `--confirm` fails with `agent_prompt_unconfirmed` unless
the agent reacts or shows the prompt within ten seconds. `--wait` waits
until the status is one of `--until` (default `idle`, `done`, `blocked`);
from a settled state the agent must show activity within five seconds, or
`agent_prompt_stalled`. A timeout does not prove that nothing was sent:
read the agent before retrying.

## Reports, waits and events

Screen text and `idle` are weak evidence that an agent finished. Have it
report instead: from its shell tool it runs `notmux agent report self
--state done|blocked|failed --summary "<one line>" [--artifact PATH]...`
(`self` is the pane's `NOTMUX_TERMINAL_ID`; relative artifacts resolve
against the agent's working directory). The report is stored on the agent
(`.report`, with a server-wide increasing `seq`) and published as an
`agent.reported` event.

`agent wait <name>... --for EVENT` returns on the first match among several
agents with `.result.event`, `.result.agent`, `.result.report` and the last
output lines at `.result.output` (`--lines N`, default 20). Events are
`report`, `idle`, `error`, `blocked`, `exited` (the agent left its pane)
and `any`. A report already present matches at once; `--after-seq N`
ignores reports up to a sequence already handled.

`notmux events --follow --json` streams `agent.reported`,
`agent.activity_changed`, `pane.agent_detected`, `pane.exited` and
`pane.closed` as JSON lines (without `--json`, `notmux events` shows the
app's event log as before).

## Reading

`visible` and `detection` are the screen as the server's emulator sees it;
`recent` is the last rendered rows with scrollback (80 without `--lines`),
`recent-unwrapped` joins soft-wrapped rows, and `agent-output` is
`recent-unwrapped` without the lines that echo prompts sent through
`agent prompt` and without a ruled input box at the bottom (Claude
Code's), so a marker named in a prompt cannot match. Reads are text; ANSI
reads and alternate-screen history scrolling are not available.

## Recipe

```bash
notmux agent start reviewer --kind claude --pane "$pane" --trust-folder --auto-continue 3 -- --model claude-opus-5-5
notmux agent prompt reviewer "Review the diff. When finished, run: notmux agent report self --state done --summary '<one line>'" --confirm
notmux agent wait reviewer --for report --for error --for exited --timeout 3600000
```
