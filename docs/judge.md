# Model judgments

pane can ask a small model three kinds of question. It is off unless the config has a `[judge]`
table, and every answer is saved so unchanged inputs are never sent twice.

| What | Model call | Where it shows |
| --- | --- | --- |
| **Session titles** | a few words naming the session | the agents column, in place of the first message |
| **Inferred links** | which open PR or issue a session is about | the Linked block and `z`, marked `inferred 82%` |
| **Issue kind** | bug, feature, chore, epic or question | the `kind:` search term |

## Turn it on

```toml
[judge]
# provider = "openai"            # the only one built in
# api_key_env = "OPENAI_API_KEY"
# decide_model = "gpt-6-luna"    # yes/no and pick-one questions
# write_model = "gpt-5.4-nano"   # titles
# max_queued = 40               # judgments queued or running at once
```

The key is read from the environment variable and sent to curl on stdin, so it never appears in the
process list. A missing key stops pane at startup with the variable's name; there is no silent
fallback to running without it. A failed call is shown once in the status line and retried after
ten minutes (sooner if its inputs change). The footer shows the calls made and tokens used.

## What is sent

To the provider, and only when `[judge]` is present:

- **Titles:** the repo, the session's first message and its latest reply, cut to about 700 and 400
  characters.
- **Links:** the same session text, the directory name and branch it ran in, and for each of up to
  12 candidate PRs or issues its number, title and repo. Candidates are chosen locally first.
- **Kinds:** an issue's repo, title and label names.

pane adds no diffs, comments, descriptions or credentials of its own, but session text goes out as
written: if a first message or reply contains code, a diff or a pasted secret, so does the
request.

## Titles

`e` on an agent opens a one-line name editor. A name you type always wins, then the generated title,
then the original text. Saving an empty name goes back to the generated one. Typed names are kept
in `~/.local/state/pane/renames.json`. A title is generated once per session, from its first
message, and does not change as the conversation grows.

## Inferred links

A session with no certain link (nothing in its text, branch or origin names a PR or issue) is
matched against the open PRs and issues that share its repo or words. The model may answer
*none*, and often should: most sessions are about work that has already merged.

An answer counts only when the chosen item has at least 60% probability and *none* has under 30%.
Inferred links:

- appear in the Linked block and in a focus (`z`), marked with their probability;
- never put a session in *Ready for review*, never add a row badge, and never pick the target of an
  action such as merge, because only certain links do that.

## Issue views and search

`v` cycles the issues column through:

- **attention** (the default): a score from what is started, urgent, linked to a PR, has an agent
  waiting on it, and was touched recently, with a small bump for yours. Rows fall under *Needs a
  look*, *Active* and *Everything else*. Issues that are not started, have no link and were
  untouched for 30 days are hidden, yours included, and the column title counts them.
- **team**, **state**, **priority**, **recent**: grouped or flat, showing every issue.

`/` accepts words and these terms; `-` in front of a term negates it:

| Term | Matches |
| --- | --- |
| `state:review` | state or stage name contains the text |
| `team:SCA`, `repo:svp-mcp` | Linear team key, repo name |
| `label:bug` | a label containing the text |
| `assignee:me`, `assignee:name` | yours, or assignee containing the text |
| `priority:urgent` | `urgent`, `high`, `medium`, `low`, `none` |
| `is:linked`, `is:mine`, `is:stale`, `is:draft` | linked to a PR or agent, yours, stale, draft |
| `age:<7d`, `age:>30d` | updated within, or longer ago than (`m`, `h`, `d`, `w`) |
| `kind:bug` | the judged kind (only for issues that have one) |

`-` folds the selected row's group shut (its header stays, with a `▸` and the count) and moves to the next row; `=` opens every group in the column. Cycling the view opens them again.

A term pane does not understand is named under the filter line instead of silently matching
nothing. While a search is typed the stale issues are searched too.

## Adding a provider

`src/judge.rs` has a `Provider` enum with two calls: `decide` (answer yes/no and pick-one questions
about a text) and `write` (short text). A provider is a new variant that maps them onto its API.
Refusals must be errors, never low probabilities.
