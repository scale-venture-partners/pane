# Changelog

All notable changes are recorded here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Changed
- The agent page is now the whole conversation, not its last few messages: every message in full with who said it, opening at the latest, scrollable (keys, wheel, scrollbar, `ctrl-d`/`ctrl-u`, `]`/`[` between messages) and following new messages. A fixed header shows the state and links, and a reply bar says how to answer (`Enter`, `s` or a click); the reply editor shows the message being answered. `Enter` on the page replies to the agent shown, not to its PR's agent.

### Added
- Agents column: `d` marks a session done (it moves to Done and stops counting as waiting on you until it has new activity) and `*` pins it to a Pinned group at the top, for long-lived sessions. Pinned imported sessions stay listed past `import_days`. Both are remembered across restarts.

## [0.1.0] - 2026-11-29

First public version.

### Added
- Model judgments (`[judge]`, off by default, OpenAI provider, built to take others): generated session titles with `e` to rename (a typed name wins), inferred session links shown as guesses in Linked and in a focus, and a judged `kind` for issues. Answers are cached on disk by their inputs. See `docs/judge.md`.
- Issues column views (`v`): attention (default, with stale issues hidden and counted), team, state, priority and recent; and search terms in `/` (`state:`, `team:`, `repo:`, `label:`, `assignee:`, `priority:`, `is:`, `age:`, `kind:`, `-` to negate), with unknown terms named instead of matching nothing.
- Foldable groups in the issues and PRs columns: `-` folds the selected group, `=` opens all.
- `z` on an item with nothing linked says that no open PR, issue or session matched.
- Live dashboard of open PRs and issues, grouped by repo, refreshed in the background, with a first-load screen that shows sign-in and query progress.
- Stacked PRs are nested under the PR they target, with tree connectors.
- Per-item signals: CI state, review state, draft, label chips in GitHub's colors, and a marker for items that changed since you last looked.
- PR details: badges, branch, size and check progress bars, reviews, clickable checks, Markdown descriptions and comments, and a diff with a file summary, line numbers, tinted rows and `]`/`[` file jumping.
- Issue details with Markdown rendering and comments.
- Actions: open in browser, copy URL, comment, approve, merge, close, toggle draft. Writes ask for confirmation.
- Merged or closed items stay on screen, marked, until you navigate away.
- Agents: run any coding CLI (`claude`, `codex` and `pi` are built in; others via `[agents.<name>]`) in the background on a PR or issue, in a pane-managed git worktree. `r` repairs a PR, `t` works through CodeRabbit threads, `n` starts a run with any prompt (`@name` picks the backend), `s` answers an agent that ended with `needs input:`, `x` stops or dismisses one.
- Focus (`z`): narrows all four columns to the selected issue, agent or PR and what is linked to it. `Esc` or `z` again widens them.
- Linear `assignees` (by email) for keys that belong to a service account, and up to 1,000 issues per query.
- Linear as a second source of issues (`[linear]` table): assigned issues and/or whole teams, shown in the Issues column by identifier, linked to PRs by identifiers in titles, branches and descriptions and by Linear's GitHub attachments, with details, comments (`c`), mark done (`x`) and agents started from them.
- Four columns in the order of the work, issues → agents → PRs → details, with the selection linked across them: selecting an issue, an agent or a PR moves the other columns to the related rows, which are tinted, and the details open with a Linked block. Links come from GitHub's closing references and `#N` references in PR titles and descriptions, from what an agent was started from and opens, and for sessions started elsewhere from branches and from PR or issue links in their last reply. `g` searches across all three, or lists the links of the selection.
- Talk to agents: `Enter` on an agent, or on a PR or issue that has one, opens a message prompt (a follow-up run for runs pane started, a resumed session for ones it did not); `Tab` cycles agents, PRs and issues; `/` filters the agents column separately.
- Three always-open columns (agents, list, details) with `←`/`→` focus, `<` `>` and mouse-drag resizing that is remembered, and a prompt editor window with word wrapping, paste and a kept draft that can start one prompt on several backends at once.
- Custom session sources: `[sources.<name>]` runs a command that prints a JSON list of runs and shows them in the agents column, so any tool's runs can appear next to the built-in ones. With `spawn` the source is also an agent the prompt editor can start (no local checkout), and its runs can be messaged by a follow-up run or by `resume`.
- Sessions started outside pane are listed with its own runs: Claude Code (`claude agents --json`), Codex and pi (their session files), attached to a PR by branch.
- Agents column: runs grouped as Needs input, Ready for review, Running and Done. Moving through it moves the PR and issue pane to the agent's item; `g` jumps between an agent and its PR or issue, `p` to the next agent that needs input. Rows show an agent marker and details list every agent that touched the item. Runs are saved and re-attached after a restart.
- CodeRabbit: an orange `CR n` chip for PRs with unresolved CodeRabbit threads, a CodeRabbit section in PR details with clickable threads, and `t` to have an agent work through them.
- Refresh state in the bottom bar: age of the data, countdown to the next refresh, progress while refreshing, and a retry countdown after a failure. Footer hints give way to it on narrow terminals.
- Refreshes are flicker-free: the open PR's details and diff stay on screen (and keep their scroll position) while fresh ones load, and each frame is drawn as one synchronized update on terminals that support it.
- Targeted refreshes: after an action pane refreshes only that repo and PR (at ~3s and ~10s), and after a Claude run it refreshes the PR's checks and diff immediately and at ~3s, ~10s and ~30s, so restarted CI shows up promptly. Merges and closes show as `MERGED` or `CLOSED` at once and stay that way while GitHub's search catches up.
- Merge guard: `m` refuses to merge a PR into a non-default branch that no open PR has as its head (a stack whose parent was already merged), re-checked live at merge time, with a `MERGE BLOCKED` warning in the details. `allow_merge_into` lists exceptions such as `release/*`.
- Draft toggle (`w`) shown in the footer with its current meaning (`w draft` / `w ready`), and applied immediately so it can be flipped again without waiting for a refresh.
- Comment count (`✎ n`) on issue rows.
- Text filter (matches labels too), an "only mine" filter, mouse support.
- `--demo` mode with fictional data, and `--check` to list what would be shown.
- Optional config file for orgs, repos, refresh interval, merge method and the repair action.
