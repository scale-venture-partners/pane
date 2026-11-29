# Agents in pane

pane's job is to show you what needs your attention across pull requests, issues and the coding
agents working on them. This note describes how agents fit in. It is a plan plus a record of what
the implementation does. Model-assisted titles, links and issue search are in [`judge.md`](judge.md).

## The idea

An issue, the agent session working on it and the PR that comes out of it are **one chain seen
from three columns**. Selecting any link of the chain moves the other columns onto the rest of it.

- Four columns in the order of the work: issues, agents, PRs, details. The details always show
  what is selected: an issue, a PR, or an agent's own page.
- The **agents column** is an inbox grouped by what you must do: *Pinned* (sessions you pinned),
  *Needs input*, *Ready for review*, *Running*, *Done*.
- Rows linked to the selection are tinted in every column, and the details open with a **Linked**
  block. `←` `→` just move focus, because the neighbouring column is already on the related row.
- `g` is a search across all three (words, `#42`, `owner/name#42`); with nothing typed it lists the
  links of the selection.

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

pane is four columns: issues, agents, PRs and the details. `←` `→` move focus between them. The
columns resize with `<` `>` or by dragging a border, and the widths are saved in `layout.json` next
to the agent records. From 150 columns all four are drawn; from 90 the focused column and the
details; below that only the focused column.

## Links

The link graph decides what moves when you select something:

| From | To | How it is known |
| --- | --- | --- |
| PR | issue | GitHub's closing references; `#N` or `owner/name#N` in the PR's title and description; the issue an agent working on the PR started from |
| issue | PR | the reverse of the above, and PRs an agent started from the issue opened |
| agent | issue, PR | the item it was started from; PR links in its output; for a session started elsewhere, the PR whose head branch its directory is on, and PR or issue links in its title and last reply |
| agent | issue, PR | **inferred**: with `[judge]` on, a model matches a session that has none of the above to an open PR or issue; shown as `inferred 82%`, and see [`judge.md`](judge.md) |

Inferred links appear in Linked and in a focus but never decide an agent's group, a row's badge or the target of an action. Only open PRs and issues that pane lists are linked. Each column keeps its own selection, so a
column with nothing linked to the new selection stays where it was and is shown dim.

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
| `←` `→` | anywhere | move focus between issues, agents, PRs and details |
| `1` `2` `3` | anywhere | jump to issues, agents, PRs |
| `Tab` `Shift+Tab` | anywhere | next / previous of issues → agents → PRs |
| `/` | list, agents | filter the focused column; each has its own filter |
| `<` `>` | anywhere | shrink / grow the focused column |
| `e` | agent | rename it (a typed name beats a generated title) |
| `v` | anywhere | cycle the issues view: attention, team, state, priority, recent |
| `-` `=` | issues, PRs | fold the selected group / open every group |
| `z` | anywhere | focus: show only the selection and what is linked to it; again (or `Esc`) to widen |
| `g` | anywhere | go to: search issues, agents and PRs; empty shows the selection's links |
| `p` | anywhere | next agent that needs input |
| `n` | PR, issue, agent | open the prompt editor for a new agent on the selected item |
| `Enter` | anywhere | talk: message the selected agent, or the agent on the selected PR or issue; with none, start one |
| `s` | agent, PR | message the agent here; never starts a new one |
| `x` | agent | stop a running agent, or dismiss a finished one |
| `d` | agent | mark it done: it moves to Done and stops counting as waiting on you, until the session has new activity; again to undo. A running session cannot be marked |
| `*` | agent | pin it to the top of the column, whatever its state; again to unpin |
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

## The agent page

Selecting an agent fills the details column with its conversation:

- A fixed top: its title and state, the CLI, repo and branch, and what it is linked to.
- **The whole conversation**, every message in full and in order, with who said it (`you`, or the
  CLI) and a `3/12` count. Sessions from Claude Code, Codex and pi are read from their transcript
  in the background when you select them (the list itself keeps only the end), and again when the
  session has new activity. Runs pane started show the prompt and the final reply.
- It **opens at the latest message** and follows new ones while you stay at the bottom; scroll up
  and it stays where you are. The title says how much is below (`↓ 48 more`) and a scrollbar
  shows where you are. `↑` `↓` `PgUp` `PgDn` `Home` `End` scroll when the page has focus,
  `ctrl-d` `ctrl-u` from any column, and the mouse wheel anywhere over it. `]` and `[` jump to the
  next and previous message.
- **A reply bar** under it that says whether you can answer: *waiting for your answer, press
  Enter* when the agent asked a question, *Reply to claude, press Enter* otherwise, and the
  reason when you cannot (it is still working, or pane cannot message that session). `Enter`,
  `s` or a click on the bar opens the editor with the message you are answering above it, so you
  can write the reply while looking at the question.

## Pinning and marking done

For sessions that live for days. Both are kept per session id in `marks.json` next to the other
state, so they cover imported sessions and pane's own runs alike.

- **Pinned** sessions form a *Pinned* group above everything else and keep their own state mark, so
  a pinned session that asks a question still shows `?` and `p` still finds it. Pinned imported
  sessions are kept past `import_days`, which otherwise hides finished sessions that have been idle
  that long.
- **Done** is for a session you have dealt with but that stays open: it moves to *Done* and no
  longer counts in the header's `?`. The mark lapses when the session has any new activity (a new
  reply, a new run), so a revived session comes back on its own. Done marks are forgotten after 90
  days.
- `x` still dismisses a session for good; pins and done marks only reorder.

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
