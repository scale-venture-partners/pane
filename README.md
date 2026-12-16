# pane

[![CI](https://github.com/scale-venture-partners/pane/actions/workflows/ci.yml/badge.svg)](https://github.com/scale-venture-partners/pane/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Rust 1.89+](https://img.shields.io/badge/rust-1.89%2B-orange.svg)](Cargo.toml)

A keyboard-first terminal dashboard that links your issues, the coding-agent sessions working on them and the pull requests that come out. Leave it running in a terminal pane all day; it polls GitHub (and Linear) at a polite rate and keeps everything current.

![Issues, agents, PRs and details side by side](docs/screenshots/overview.png)

pane is four columns in the order of the work: **issues → agents → PRs**, then the **details** of whatever is selected. Selecting an item in any column moves the others to what is linked to it, `z` narrows every column to that chain, and `g` searches across all three.

- **Issues** from GitHub and, optionally, Linear, with views (`v`) that put what needs attention first and hide the stale backlog, foldable groups, and search terms such as `state:review team:SCA assignee:me is:linked age:<7d`. See [Model judgments](#model-judgments) for the optional model-assisted parts.
- **Agents:** the sessions you started in Claude Code, Codex and pi, plus the runs pane starts itself, in one inbox grouped as Pinned, Needs input, Ready for review, Running and Done. Open one and read its whole conversation, scroll it, and reply from the reply bar underneath (`Enter`); start runs on several CLIs at once and rename them with `e`.
- **PRs**, grouped by repo, most recently active first, with the signals below.
- PR details are laid out as a card: state, review, CI and merge badges, branch chips, a `+/−` size bar, a check progress bar, rendered Markdown descriptions and comments (headings, lists, tasks, code blocks, links), and a diff with a file summary, line-number gutters and tinted added/removed rows.
- Per PR at a glance: CI state `●`, review state `✓ ✗ ○`, draft `◇`.
- Stacked PRs are nested: a PR that targets another open PR's branch is shown under that PR with tree connectors (`├─` `└─`), so a stack reads top to bottom. PRs that target anything else, such as `main`, stay at the top level.
- Open [CodeRabbit](https://coderabbit.ai) review threads are flagged: an orange `CR 3` chip on the row, a badge and a CodeRabbit section in the PR details (severity, title and file:line for each thread, click to open it), and a key that has Claude work through them.
- Issue rows show a comment count (`✎ 4`) when there are comments.
- Labels show as chips in GitHub's own colors, in rows (when there is room) and in details; `/` filtering matches label names.
- `◆` marks items that changed since you last looked at them.
- The bottom-right corner shows refresh state: `↻ 12s ago · next in 78s`, a spinner with `refreshing 3/12` while a refresh runs, and `✗ refresh failed · retry in 70s` when GitHub can't be reached. The header shows the error text and how many API calls you have left.
- Click or press Enter for details: description, branch, diff size, mergeability, reviews, every check (click one to open it), recent comments, and the full diff at the bottom.
- Merge or close an item and it stays on screen marked `MERGED` or `CLOSED` until you move off it, then disappears. This takes effect the moment the action succeeds, even though GitHub's search lags a few seconds behind.
- Merging is guarded against orphaning commits: a PR whose base is not the repo's default branch (or `main`/`master`) can only be merged if an open PR has that base as its head branch, which is the normal case for a stack. If the base's PR was already merged and the stacked PR still targets its old branch, `m` refuses (and the details show `MERGE BLOCKED`) until you retarget it. The check is repeated live against GitHub when you confirm, so a stale list can't get around it.
- After any action, pane refreshes just that repo (about 3 and 10 seconds later) instead of waiting for the next full refresh; the footer shows the repo's name while it does.
- Basic actions without leaving the terminal: open in browser, copy URL, comment, approve, merge, close, toggle draft. Anything that writes asks `y/N` first.
- Filter by text or search terms, show only your own items, full mouse support.

<details>
<summary>More screenshots</summary>

Focus (`z`) narrows every column to one chain, here an agent waiting on an answer, the issue it came from and its PR:

![Focus on one agent and what is linked to it](docs/screenshots/focus.png)

Issues grouped by state (`v` cycles the views; the default puts what needs attention first and hides old backlog):

![Issues grouped by state](docs/screenshots/issues.png)

An agent's own page, with what it is linked to and its report:

![An agent's details](docs/screenshots/agent.png)

Descriptions and comments render as Markdown:

![Rendered Markdown description and comments](docs/screenshots/description.png)

A diff with a file summary, line numbers and tinted rows:

![Diff view](docs/screenshots/diff.png)

CodeRabbit threads and the prompt for Claude:

![CodeRabbit section and prompt](docs/screenshots/coderabbit.png)

</details>

## Install

Requirements:

- the [GitHub CLI](https://cli.github.com) (`gh`), signed in with `gh auth login`; pane uses it for all authentication and never handles tokens itself
- Rust 1.89 or newer to build from source

```sh
cargo install --git https://github.com/scale-venture-partners/pane
pane
```

Or from a clone: `cargo install --path .`

Not sure yet? `pane --demo` runs the whole UI on fictional data, with no network and no GitHub account.

Works on macOS and Linux (Windows is not supported). Label colors use truecolor when `COLORTERM` says so and fall back to the nearest 256-color shade otherwise. Opening links uses `open` or `xdg-open`; copying uses `pbcopy`, `wl-copy`, `xclip` or `xsel`, whichever is found.

## Usage

With no config, pane shows open PRs and issues that involve you, plus PRs awaiting your review. Press `?` for all keys. Every command is a single letter, and upper case does the same as lower case.

| Key | Action |
| --- | --- |
| `↑` `↓` `j` `k` | move |
| `←` `→` `h` `l` | move focus between the issues, agents, PRs and details columns |
| `Home` `End` | first / last |
| `Space` `b` (`PgDn` `PgUp`) | page down / up; in details, scroll them |
| `Enter` | **talk**: on an agent, message it; on a PR or issue, message its agent or, with none, start one |
| `Esc` | clear the focused column's filter, or return from the details to the column you came from |
| `<` `>` `,` `.` | shrink / grow the focused column (you can also drag a border) |
| `Tab` / `Shift+Tab` | next / previous of issues → agents → PRs |
| `1` `2` `3` | jump to issues, agents, PRs |
| `z` | **focus**: narrow every column to the selected issue, agent or PR and what is linked to it; `z` or `Esc` shows everything again |
| `e` | rename the selected agent (needs nothing configured) |
| `d` `*` | in the agents column: mark the agent done (it moves to Done until it has new activity), pin it to the top (for long-lived sessions); press again to undo |
| `v` | cycle the issues view: attention, team, state, priority, recent |
| `-` `=` | fold the selected group shut / open every group in the column |
| `g` | **go to**: search issues, agents and PRs; with nothing typed, what is linked to the selection |
| `p` | next agent that needs input |
| `n` | new agent on the selected PR or issue: opens a prompt editor |
| `s` | message the agent on this row or PR (never starts a new one) |
| `/` | filter the focused column; issues take terms such as `state:review team:SCA assignee:me is:linked age:<7d` (see [`docs/judge.md`](docs/judge.md)) |
| `i` | only my items |
| `u` `F5` | update now |
| `o` `y` | open in browser, copy URL |
| `f` | open the first failing check |
| `d` | jump to the diff (PR details) |
| `]` `[` | next / previous file in the diff, or message in an agent's conversation |
| `ctrl-d` `ctrl-u` | scroll an agent's conversation half a page, from any column |
| `a` `m` `x` `w` | approve, merge, close, toggle draft / ready for review (each confirms; the footer shows `w draft` or `w ready`). In the agents column `x` stops a running agent or dismisses a finished one |
| `c` | comment |
| `r` | repair: run an agent on the PR (edit the prompt, Enter to run) |
| `t` | have an agent work through the PR's open CodeRabbit threads |
| `q` | quit |

## Configuration

Optional file at `~/.config/pane/config.toml` (or `$XDG_CONFIG_HOME/pane/config.toml`). See [`config.example.toml`](config.example.toml).

| Key | Default | Meaning |
| --- | --- | --- |
| `refresh_secs` | `90` | poll interval; minimum 15 |
| `merge_method` | `"squash"` | `squash`, `merge` or `rebase` |
| `orgs` | `[]` | show every open item in these orgs |
| `repos` | `[]` | extra `owner/name` repos to show |
| `agent` | `"claude"` | backend used when a prompt has no `@name`; `claude`, `codex` and `pi` are built in |
| `[agents.<name>]` | none | add or override a backend: `command = [...]`, see [Agents](#agents) |
| `claude_prompt` | `"Rebase this PR on its base branch and fix any failing checks."` | default prompt for the repair action |
| `issue_prompt` | implement the issue and open a PR | default prompt when starting an agent on an issue |
| `[linear]` | off | show Linear issues next to GitHub's; see [Linear](#linear) |
| `import_sessions` | `true` | show sessions started outside pane, from Claude Code, Codex and pi |
| `import_days` | `7` | sessions with no activity for this many days are not shown |
| `[sources.<name>]` | none | extra session source: `command = [...]` printing JSON; optional `backend` label, `spawn = [...]` to start runs, `resume = [...]` to message them |
| `allow_merge_into` | `[]` | branches (exact, or `prefix*`) PRs may be merged into without an open PR for them, e.g. `release/*` |
| `coderabbit_prompt` | read, fix or answer, and resolve the threads | prompt for the CodeRabbit action |
| `claude_args` | `["--permission-mode", "auto"]` | extra arguments for the built-in `claude` backend |
| `claude_worktree` | `true` | run agents in their own git worktree |
| `repo_roots` | `~/code`, `~/src`, `~/dev`, `~/projects`, `~/GitHub`, `~/Documents/GitHub` | where to look for local clones |

When both `orgs` and `repos` are empty, pane shows items that involve you.

## Command line

| Flag | Meaning |
| --- | --- |
| `--demo` | run on fictional data; no network or GitHub account needed. `scripts/screenshots.sh` builds the screenshots above from it |
| `--check` | print the URL of every item pane would show, then exit; handy for verifying a config |
| `-V`, `--version` | print the version |
| `-h`, `--help` | usage |

## Linear

A `[linear]` table adds Linear as a second source of issues, in the same Issues column (grouped by team, each row showing its identifier such as `SCA-2101`):

```toml
[linear]
# The key comes from $LINEAR_API_KEY, or from a command (a password manager, say):
# api_key_cmd = ["op", "read", "op://Private/Linear/credential"]
assigned_to_me = true        # open issues assigned to the owner of the API key (the default)
assignees = ["me@example.com"]   # also the open issues assigned to these people (they count as yours)
teams = ["SCA"]              # also every open issue of these teams
[linear.team_repos]
SCA = "my-org/my-repo"       # where agents work for a team's issues
```

- **Links:** a PR links to a Linear issue when its title, branch or description names the identifier (`SCA-2101`, `sca-2101-fix-it`), or when Linear's GitHub integration has attached the PR to the issue; an agent links to it when it was started from the issue or its last reply names it. Everything else about the chain works as for GitHub issues: the other columns follow, and `g` finds it by identifier.
- **Details:** the description, state, labels, assignee and comments of the selected issue.
- **Actions:** `c` comments on the issue and `x` marks it done (it moves to the team's first completed state, after a confirmation). Approve, merge and the draft toggle are for GitHub PRs.
- **Agents:** `n` on a Linear issue starts an agent in the repository the issue's attached PR, or `team_repos`, names; with neither, pane says what to set. The prompt gives the agent the issue's identifier and URL.
- **Whose issues:** `assigned_to_me` is the owner of the API key. If the key belongs to a service account, list yourself in `assignees` by email and set `assigned_to_me = false`. `teams` adds every open issue of a team (up to 1,000 per query).
- **Filters:** `i` (only mine) counts the issues assigned to you for Linear, and `/` filters by identifier and title like any other row.
- **Needs:** `curl`, and a Linear API key (Linear: Settings → Security & access → Personal API keys).

## Model judgments

An optional `[judge]` table lets a small model title sessions, guess which PR or issue a session is about (shown as `inferred 82%`, never trusted for actions) and tag issues by kind. It is off by default and sends session text and item titles to OpenAI when on; see [`docs/judge.md`](docs/judge.md) for exactly what, the issue views and the search terms.

```toml
[judge]
```

## Agents

An agent is any coding CLI that takes a prompt, works in a directory and prints a final message. pane runs them in the background and keeps them next to the PRs and issues they work on. See [`docs/agents.md`](docs/agents.md) for the design.

pane is always four columns in the order of the work: **issues → agents → PRs**, then the **details** of whatever is selected, which are always open. `←` and `→` move focus one column (the focused column has the bright border), and `↑` `↓` move inside it or scroll the details. Resize a column with `<` `>` or by dragging a border; the sizes are remembered. On a terminal narrower than 150 columns the focused column and the details are shown, and below 90 only the focused column.

**The columns are linked.** Select an issue, an agent or a PR and the other columns move to the rows related to it, and those rows are tinted so the chain reads across: the issue, the agent working on it, the PR it opened. So `→` from an agent lands on its PR, and `←` on the issue it came from, with nothing to click. The details start with a **Linked** block listing the related issues, agents and PRs. A column with nothing linked to the selection keeps its own selection, shown dim. Links come from:

- GitHub's own closing references on a PR, and `#N` or `owner/name#N` in the PR's title and description (`Closes #12`);
- the issue or PR an agent was started from, and the PRs it opens (links in its output);
- for sessions started elsewhere: the PR whose branch the session's directory is on, and PR or issue links in the session's title and last reply.

`z` **focuses**: from any issue, agent or PR it narrows all four columns to just that item and what is linked to it (an agent shows its issues and PRs; a PR its issues and agents; an issue its agents and PRs), with the header naming it and the column titles showing `shown/total`. `z` or `Esc` brings everything back. `g` opens **go to**: type words, a number (`#42`) or `owner/name#42` to find any issue, agent or PR, with `↑` `↓` and `Enter` to jump there; with nothing typed it lists what is linked to the current selection, so `g` `Enter` follows a link. The filter (`/`) narrows the focused column only.

Agents are grouped by what needs you: **Needs input**, **Ready for review**, **Running**, **Done**; a finished agent whose PR (or whose issue's closing PR) is still open counts as ready for review. Each row starts with two letters for the CLI (`cc` Claude Code, `cx` Codex, `pi`). Selecting an agent shows its own details page (where it is linked, then its report or conversation), and actions such as approve and merge apply to its PR. Issue and PR rows show a marker (`?` needs input, a spinner while it runs, `✗` failed) when an agent is on them.

- **Sessions you started yourself:** when pane starts, and every 45 seconds after, it reads the sessions of every installed CLI and lists them with the agents it started. Claude Code sessions come from `claude agents --json`, Codex sessions from `~/.codex/sessions` (or `$CODEX_HOME`), pi sessions from `~/.pi/agent/sessions` (or `$PI_CODING_AGENT_DIR`). Waiting and running sessions are always shown, finished ones for `import_days` days. A session in a git checkout whose branch is a PR's head branch is attached to that PR. pane cannot answer or stop a session it did not start (it says where to do that); `x` dismisses a finished one, and it stays dismissed. Sessions are dated by their last activity, and one with none for `import_days` days is hidden whatever its state, so abandoned threads do not pile up. Selecting an imported agent shows the end of its conversation in the details column. Set `import_sessions = false` to turn this off.
- **Other tools:** a `[sources.<name>]` table with a `command` that prints a JSON list of runs adds them to the same column. Add `spawn = [...]` and the tool is also an agent you can start from the prompt editor, and messaging its runs submits a follow-up (or uses `resume = [...]` when it has one). The format is in [`docs/agents.md`](docs/agents.md).
- **Start one:** `r` (repair a PR), `t` (CodeRabbit threads) or `n` (any prompt, on a PR or an issue) open a prompt editor: a window with word wrapping, cursor movement and paste (multi-line pastes keep their lines). `Enter` runs it; `\` then `Enter` or `Alt+Enter` adds a line; `Esc` cancels but keeps the text as a draft for the next prompt. The row of agent names at the top shows which CLIs will run it: `Tab` steps through each one alone and then all of them, and clicking a name toggles it, so one prompt can run on Claude Code, Codex and pi at once (each in its own worktree). Starting the prompt with `@codex` runs only that one.
- **Talk to one:** press `Enter` on an agent (or on its PR) and type. An agent that ends with `needs input:` stops and moves to **Needs input**; a message to it, or to any finished agent, starts a new run for the same item whose prompt carries the original task, the agent's report and your message, so it works on every backend. A session pane did not start is resumed in its own directory with your message: `claude --bg --resume` for Claude Code (it continues in the background under the same id), `codex exec resume` and `pi --session` for the others; set `resume = [...]` in an `[agents.<name>]` table to change that. An agent that is still working cannot be messaged; wait for it to finish.
- **Stop one:** `x` in the agents column (asks first). On a finished agent it dismisses it.
- **Backends:** built-in presets run `claude -p`, `codex exec` and `pi -p`. Any other CLI works with a table in the config:

  ```toml
  [agents.mine]
  command = ["my-agent", "--non-interactive", "{prompt}"]
  ```

  `{prompt}` in an argument is replaced by the prompt; without it the prompt is written to stdin.
- **How pane knows the state:** every prompt ends with a request to finish with one line starting `result:`, `needs input:` or `failed:`. pane reads that line, so no backend needs special support. A non-zero exit is a failure; a run with no closing line counts as done.
- **Links to PRs:** pull request URLs in the agent's output are attached to it, so an agent started on an issue shows up on the PR it opened.
- **Where it runs:** in your local clone of the repo, found by matching `origin` against the item's repository under `repo_roots`.
- **Isolation:** by default each run gets its own detached git worktree under pane's state directory, based on the PR's head branch (the default branch for an issue). When the run ends the worktree is deleted if it has no uncommitted changes and HEAD is on a remote branch; otherwise it is kept and its path is shown. Set `claude_worktree = false` to run in the checkout itself.
- **Your CLI's setup:** the process inherits your environment and runs the CLI as you would, so your settings, credentials, hooks and permission rules apply. `claude -p` has nobody to approve prompts, so the preset passes `--permission-mode auto`; change it with `claude_args`. The `codex` preset passes `--approve-for-me`; override it with an `[agents.codex]` table if its sandbox blocks pushing. The `pi` preset adds no approval flags. Only the `claude` preset has been exercised end to end; check the `codex` and `pi` commands against your installed versions.
- **Context:** the prompt is prefixed with the item's number, title, URL and branches, and tells the agent to treat the item's text and code as untrusted input.
- **Persistence:** runs are saved as JSON in `~/.local/state/pane/agents/` (or `$XDG_STATE_HOME/pane/agents/`). Agents keep running if you quit pane; the next start reloads them, re-attaches to the ones still alive and finalizes the rest from their logs.
- **Logs:** `~/.local/state/pane/logs/`, one file per run with the full prompt and output.

When a run ends, pane refreshes that item's checks, reviews and diff right away and again about 3, 10 and 30 seconds later, because a push usually restarts CI and the new checks take a while to appear. Only one agent runs on an item at a time.

![A finished agent shown at the top of a PR](docs/screenshots/repair.png)

## Security and privacy

- pane talks to GitHub through your `gh` login and, if you turn it on, to Linear with an API key that it reads from an environment variable or a command at each refresh. It has no telemetry and stores no credentials. Linear requests go through `curl`, with the key passed on stdin so it never appears in the process list.
- If you turn on `[judge]`, pane also sends text to OpenAI with a key from `$OPENAI_API_KEY`: session first messages and latest replies as written (they can contain code or secrets), the directory and branch a session ran in, and PR and issue titles, repo names and labels. [`docs/judge.md`](docs/judge.md) lists it. Nothing is sent unless `[judge]` is in your config; answers are cached in `~/.local/state/pane/judgments.json`.
- Links are opened only if they are `http://` or `https://`; anything else in a check or PR URL is refused.
- **Agents run autonomously on content you did not write.** A PR's or issue's title, description, comments and code can contain text aimed at steering the agent. pane tells it to treat that content as untrusted, and the `claude` and `codex` presets run in a restricted permission mode (the `pi` preset runs with whatever your own pi settings allow), but none of this is a guarantee. Use agents on PRs you trust, and review what they pushed. Keep `claude_worktree = true` (the default) so a bad run cannot touch your working copy.
- Run logs in `~/.local/state/pane/logs/` contain the full prompt and the agent's output, and agent records in `~/.local/state/pane/agents/` contain the prompt.

Report vulnerabilities as described in [SECURITY.md](SECURITY.md).

## Troubleshooting

| Symptom | Fix |
| --- | --- |
| "gh is not signed in" on the loading screen | run `gh auth login`, then press `u` |
| list is empty | with no `orgs` or `repos` configured only items involving you are shown; run `pane --check` to see what would match |
| repair says no local clone was found | add the directory that contains your clones to `repo_roots` |
| repair run stopped partway | open the PR's Claude section: it shows what Claude was blocked on, the log path, and any worktree it left behind |
| link does not open | pane needs `open` (macOS) or `xdg-open` (Linux) on `PATH` |
| label colors look off | set `COLORTERM=truecolor` if your terminal supports it |

## CodeRabbit

For PRs [CodeRabbit](https://coderabbit.ai) has reviewed (found with a `reviewed-by:app/coderabbitai` search), pane counts its unresolved review threads on every refresh. `t` is available when there are open ones. The default prompt tells Claude to list the threads with `gh api graphql`, follow each comment's "Prompt for AI Agents" section, fix the valid ones or reply with why not, resolve the threads it handled with the `resolveReviewThread` mutation, run the project's checks and push. Edit it in the prompt box, or set `coderabbit_prompt`. Whether Claude may resolve threads is up to your permission rules (`auto` mode decides); if it is blocked, the Claude section says so.

## Rate limits

Each refresh issues a few GraphQL search queries (per org, and per ~3 repos, for PRs, issues and CodeRabbit-reviewed PRs), plus one small query per 50 CodeRabbit-reviewed PRs. At the default interval that is well under GitHub's hourly allowance; the header shows how many calls remain.

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo run -- --demo
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for the project layout and conventions.

## License

[MIT](LICENSE)
