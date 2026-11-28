# Agents in pane

pane's job is to show you what needs your attention across pull requests, issues and the coding
agents working on them. This note describes how agents fit in. It is a plan plus a record of what
the first implementation does.

## The idea

An agent run, the PR it opened and the issue it came from are **one object seen from three
places**. Selecting any one of them selects the others.

- The **agents column** is an inbox grouped by what you must do: *Needs input*, *Ready for review*,
  *Running*, *Done*.
- Moving through the agents column moves the PR/issue pane to that agent's PR or issue, so the
  right side always shows the thing the agent is working on.
- PR and issue rows carry an agent badge, and their detail view lists every agent that touched
  them.
- `g` jumps across: from an agent to its PR, from a PR to its agent.

## Model-agnostic runners

pane does not know how any model works. A backend is a command that reads a prompt, does the work
in the current directory and prints a final message.

```toml
agent = "claude"                      # default backend

[agents.codex]
command = ["codex", "exec", "--approve-for-me", "-"]
[agents.pi]
command = ["pi", "-p", "{prompt}"]    # {prompt} is replaced; without it the prompt goes to stdin
```

Presets for `claude`, `codex` and `pi` are built in; `[agents.<name>]` adds or overrides one.
Press `n`, start the prompt with `@name` to pick a backend for that run.

Three conventions keep backends interchangeable:

1. **State comes from the prompt, not the backend.** pane asks every agent to end with one line
   starting `result:`, `needs input:` or `failed:`. pane parses that line, so no backend needs
   special output parsing.
2. **pane owns the worktree.** Each run gets a detached `git worktree` under pane's state
   directory, so isolation does not depend on a backend flag.
3. **PR links are found in the output.** Any `github.com/<owner>/<repo>/pull/<n>` URL the agent
   prints is attached to the run, next to the PR or issue the run started from.

Runs are saved as JSON under `$XDG_STATE_HOME/pane/agents/` (default `~/.local/state/pane/agents/`). After a restart pane reloads them,
re-attaches to processes that are still alive, and finalizes the rest from their logs.

## Layout

pane is always three columns: agents, the PR / issue list, and the details of the selected item.
`←` `→` move focus between them. The columns resize with `<` `>` or by dragging a border, and
the sizes are saved in `layout.json` next to the agent records. Below 90 columns only the focused
column is drawn.

## Sessions started outside pane

Every installed CLI's own sessions are shown next to pane's runs, refreshed every 45 seconds:

- Claude Code: `claude agents --json --all`.
- Codex: `rollout-*.jsonl` under `$CODEX_HOME/sessions` (default `~/.codex/sessions`). Codex's
  internal reviewer sessions are skipped.
- pi: session files under `$PI_CODING_AGENT_DIR/sessions` (default `~/.pi/agent/sessions`).

Age and staleness go by **last activity** (the last write to the session's transcript), not by
when the session started, and a session with no activity for `import_days` days is not shown at
all, whatever its state. Selecting one shows the end of its conversation. For Claude Code that is
read from the transcript under `~/.claude/projects` (or `$CLAUDE_CONFIG_DIR`).

Sessions whose directory is one of pane's own worktrees are skipped, since pane already has a
record of those. A session is attached to a PR when its directory is a checkout of the PR's
repository on the PR's head branch. These are read-only: pane cannot answer or stop them.

## Custom session sources

Any command that prints a JSON array can feed the agents column, so other tools can show their
runs without pane knowing about them:

```toml
[sources.runs]
command = ["my-cli", "runs", "--json"]
backend = "mine"       # shown on the rows; defaults to the table name
```

Each element is an object with `id`, `name`, `state` (`working`, `blocked`, `done`, `stopped` or
`failed`) and `startedAt` (milliseconds since the epoch), and optionally `updatedAt` (ms), `cwd`,
`repo` (`owner/name`), `branch`, `summary`, and `thread` (a list of `{"role": "user" | "assistant",
"text": ...}`). `repo` and `branch` attach a run to the PR whose head branch it is working on.
The command runs every 45 seconds with no shell; a non-zero exit is shown in the status bar.

A source can also start and message runs:

```toml
[sources.runs]
command = ["my-cli", "runs", "--json"]
backend = "mine"
spawn = ["my-cli", "run", "--repo", "{repo}", "--no-wait", "{prompt}"]
resume = ["my-cli", "send", "{session}", "{prompt}"]   # optional
```

`spawn` makes the source one of the agents the prompt editor offers. It runs in a temporary
directory, with no checkout or worktree, because the work happens elsewhere. `{prompt}` is the
task with the PR or issue as context; `{repo}` (`owner/name`), `{branch}` (a PR's head branch),
`{url}` and `{number}` are replaced too. Put them in separate arguments and read them as
positional parameters when going through a shell (`sh -c '...' {repo} {prompt}`), so none of them
can inject commands. Messaging one of its runs uses `resume` when there is one (`{session}` is the
run's id); without it pane runs `spawn` again with a follow-up prompt that carries the run's
task, its last report and your message. Pane's own record of such a run is hidden once the command
returns, because the source's list shows the run.

## Keys

| Key | Where | Meaning |
| --- | --- | --- |
| `←` `→` | anywhere | move focus between agents, list and details |
| `1` `2` `3` | anywhere | focus the PR list, the issue list, the agents |
| `Tab` `Shift+Tab` | anywhere | cycle agents → PRs → issues |
| `/` | list, agents | filter the focused column; each has its own filter |
| `<` `>` | anywhere | shrink / grow the focused column |
| `g` | anywhere | jump between an agent and its PR or issue |
| `p` | anywhere | next agent that needs input |
| `n` | PR, issue, agent | open the prompt editor for a new agent on the selected item |
| `Enter` | anywhere | talk: message the selected agent, or the agent on the selected PR or issue; with none, start one |
| `s` | agent, PR | message the agent here; never starts a new one |
| `x` | agent | stop a running agent, or dismiss a finished one |
| `r` `t` | PR | unchanged: repair, CodeRabbit |

Commands stay single letters and case-insensitive. `x` means "end this" in both panes: close the
PR, stop or dismiss the agent.

## The prompt editor

A window over the screen with word wrapping, so long prompts stay readable. `Enter` runs,
`\` + `Enter` or `Alt+Enter` adds a line, bracketed paste keeps pasted lines, `Esc` cancels and
keeps a draft. `Tab` cycles the backends (each alone, then all) and clicking a backend toggles it;
every chosen backend gets its own run in its own worktree. Two runs of the same backend on one item
are refused.

## Talking to an agent

`Enter` on an agent (or on a PR or issue that has one) opens the prompt editor addressed to it.

- **An agent pane started:** a message starts a new run for the same item whose prompt carries the
  original task, the agent's last report and your message. That needs no session resume, so it
  works on every backend.
- **A session pane did not start:** it is resumed in its own directory with your message.
  Claude Code uses `claude --bg --resume <session> <message>`, which continues the session in the
  background under the same id, so it leaves no run of its own and shows up as working at the next
  refresh. Codex uses `codex exec resume`, and pi uses `pi --session`, as pane-run runs. Override
  with `resume = [...]` in an `[agents.<name>]` table (`{session}` and `{prompt}` are replaced).
  A custom source has no resume command unless you configure one.
- **A running agent** cannot be messaged; wait for it to finish.

## Known gaps

- A run that outlived pane is finalized when pane reattaches, but its worktree is not cleaned up.
- A running agent's live output is not shown; read its log.
- Pull requests from forks fail at the worktree step, because the head branch is not on `origin`.
- There is no bulk dismiss for the Done group.
- Only the `claude` preset has been run end to end against a real CLI.

## Phase 2 (not built)

- A JSON-lines adapter protocol over stdio, or the Agent Client Protocol, for backends that can
  report structured state, stream output, resume sessions and ask questions mid-run.
- Giving backends a way to write their final message to a file pane names (codex has `--output-last-message`), so the log can stay a raw transcript.
- Posting an agent's summary as a PR comment.
