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

## Keys

| Key | Where | Meaning |
| --- | --- | --- |
| `1` `2` `3` | anywhere | focus PRs, issues, agents; `Tab` cycles |
| `g` | anywhere | jump between an agent and its PR or issue |
| `p` | anywhere | next agent that needs input |
| `n` | PR, issue, agent | new agent on the selected item (`@backend` prefix picks one) |
| `s` | agent, PR | answer an agent that needs input |
| `x` | agent | stop a running agent, or dismiss a finished one |
| `r` `t` | PR | unchanged: repair, CodeRabbit |

Commands stay single letters and case-insensitive. `x` means "end this" in both panes: close the
PR, stop or dismiss the agent.

## Answering an agent

An agent that ends with `needs input:` stops. Pressing `s` starts a new run for the same item
whose prompt carries the original task, the agent's last report and your answer. That works on
every backend because it needs no session resume.

## Known gaps

- A run that outlived pane is finalized when pane reattaches, but its worktree is not cleaned up.
- A running agent's live output is not shown; read its log.
- Pull requests from forks fail at the worktree step, because the head branch is not on `origin`.
- There is no bulk dismiss for the Done group.
- Only the `claude` preset has been run end to end against a real CLI.

## Phase 2 (not built)

- A JSON-lines adapter protocol over stdio, or the Agent Client Protocol, for backends that can
  report structured state, stream output, resume sessions and ask questions mid-run.
- Importing sessions that were started outside pane.
- Giving backends a way to write their final message to a file pane names (codex has `--output-last-message`), so the log can stay a raw transcript.
- Posting an agent's summary as a PR comment.
