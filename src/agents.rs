//! The agent model: one record per run, saved as JSON so runs survive a restart of pane.

use crate::gh::{Item, Kind};
use crate::runner::{self, Report};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Running,
    NeedsInput,
    Done,
    Failed,
}

/// The PR or issue a run was started from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    pub item_id: String,
    pub repo: String,
    pub repo_full: String,
    pub number: u64,
    pub is_pr: bool,
    pub url: String,
}

impl Origin {
    /// `repo#12`, or just the repo when the run is not tied to a PR or issue.
    pub fn label(&self) -> String {
        if self.number > 0 {
            format!("{}#{}", self.repo, self.number)
        } else {
            self.repo.clone()
        }
    }

    pub fn of(item: &Item) -> Self {
        let linear = item.source == crate::gh::Source::Linear;
        Self {
            item_id: item.id.clone(),
            repo: if linear {
                item.ident.clone()
            } else {
                item.repo.clone()
            },
            repo_full: item.repo_full.clone(),
            number: if linear { 0 } else { item.number },
            is_pr: item.kind == Kind::Pr,
            url: item.url.clone(),
        }
    }
}

/// One message of a session's conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turn {
    /// `user` or `assistant`.
    pub role: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agent {
    pub id: String,
    pub backend: String,
    pub prompt: String,
    pub origin: Origin,
    pub state: State,
    /// Unix seconds.
    pub started_at: u64,
    pub finished_at: Option<u64>,
    pub error: Option<String>,
    /// The agent's closing `result:` / `needs input:` / `failed:` text.
    pub report: Option<String>,
    /// The agent's whole final message.
    pub summary: Option<String>,
    pub log: PathBuf,
    pub pid: Option<u32>,
    pub kept_worktree: Option<PathBuf>,
    /// URLs of pull requests the agent mentioned.
    pub prs: Vec<String>,
    /// Hidden from the agents column.
    pub archived: bool,
    /// The user asked for it to stop.
    #[serde(default)]
    pub stopped: bool,
    /// Started outside pane and read from the CLI's own session store.
    #[serde(default)]
    pub external: bool,
    /// The git branch the session's directory was on, for matching it to a PR.
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    /// The end of an imported session's conversation, oldest first.
    #[serde(default)]
    pub thread: Vec<Turn>,
    /// The CLI's own id for an imported session, used to message it.
    #[serde(default)]
    pub session: Option<String>,
    /// A run that only hands a message to another session; it is hidden once it succeeds.
    #[serde(default)]
    pub transient: bool,
    /// Pull requests and issues the agent's own text refers to, as `owner/name#N`.
    #[serde(default)]
    pub refs: Vec<String>,
    /// A name the user typed, or one a model wrote; shown in place of the headline.
    #[serde(skip)]
    pub title: Option<String>,
    /// The user pinned it to the top; set from the saved marks.
    #[serde(skip)]
    pub pinned: bool,
    /// The user marked it done and it has had no activity since; set from the saved marks.
    #[serde(skip)]
    pub marked_done: bool,
}

/// Where an agent sits in the inbox, most urgent first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    /// Sessions the user pinned, whatever their state.
    Pinned,
    NeedsInput,
    Ready,
    Running,
    Done,
}

impl Group {
    pub fn title(self) -> &'static str {
        match self {
            Group::Pinned => "Pinned",
            Group::NeedsInput => "Needs input",
            Group::Ready => "Ready for review",
            Group::Running => "Running",
            Group::Done => "Done",
        }
    }
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// An id unique across runs and across panes running at once.
pub fn new_id() -> String {
    format!(
        "{}-{}-{}",
        now_secs(),
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

impl Agent {
    pub fn new(
        id: String,
        backend: String,
        prompt: String,
        origin: Origin,
        log: PathBuf,
        started_at: u64,
    ) -> Self {
        Self {
            id,
            backend,
            prompt,
            origin,
            state: State::Running,
            started_at,
            finished_at: None,
            error: None,
            report: None,
            summary: None,
            log,
            pid: None,
            kept_worktree: None,
            prs: vec![],
            archived: false,
            stopped: false,
            external: false,
            branch: None,
            cwd: None,
            thread: vec![],
            session: None,
            transient: false,
            refs: vec![],
            title: None,
            pinned: false,
            marked_done: false,
        }
    }

    pub fn is_running(&self) -> bool {
        self.state == State::Running
    }

    /// When the agent last did anything: when it ended, else when it started. For an imported
    /// session this is the last write to its transcript.
    pub fn activity(&self) -> u64 {
        self.finished_at.unwrap_or(self.started_at)
    }

    /// Seconds since `activity`.
    pub fn age_secs(&self, now: u64) -> u64 {
        now.saturating_sub(self.activity())
    }

    /// One line for a list row: what the agent said, or what went wrong, or what it was asked.
    pub fn headline(&self) -> String {
        if let Some(t) = &self.title {
            return t.clone();
        }
        let first_line = || {
            self.summary
                .as_deref()
                .and_then(|t| t.lines().find(|l| !l.trim().is_empty()))
                .map(str::to_string)
        };
        let text = match self.state {
            State::Running => self.prompt.clone(),
            State::Failed => self
                .error
                .clone()
                .or_else(|| self.report.clone())
                .or_else(first_line)
                .unwrap_or_else(|| self.prompt.clone()),
            _ => self
                .report
                .clone()
                .or_else(first_line)
                .unwrap_or_else(|| self.prompt.clone()),
        };
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Records how the run ended, reading the log for the agent's reply and any PR links.
    /// `code` is `None` when the exit status is unknown (a run that outlived pane).
    pub fn finish(&mut self, code: Option<i32>, kept_worktree: Option<PathBuf>, now: u64) {
        let log = std::fs::read_to_string(&self.log).ok();
        self.summary = log.as_deref().and_then(runner::extract_summary);
        if let Some(out) = log
            .as_deref()
            .and_then(|t| t.split("--- output ---\n").nth(1))
        {
            for url in runner::pr_links(out) {
                if !self.prs.contains(&url) {
                    self.prs.push(url);
                }
            }
        }
        let report = self.summary.as_deref().and_then(runner::parse_report);
        self.report = report.as_ref().map(|(_, t)| t.clone());
        self.error = None;
        self.state = match (code, report.map(|(k, _)| k)) {
            _ if self.stopped => {
                self.error = Some("stopped".into());
                State::Failed
            }
            (Some(c), r) if c != 0 => {
                let last = self
                    .summary
                    .as_deref()
                    .filter(|_| r.is_none())
                    .and_then(|t| t.lines().rev().find(|l| !l.trim().is_empty()));
                self.error = Some(match last {
                    Some(l) => format!("exited with code {c}: {}", l.trim()),
                    None => format!("exited with code {c}"),
                });
                State::Failed
            }
            (_, Some(Report::NeedsInput)) => State::NeedsInput,
            (_, Some(Report::Failed)) => {
                self.error = self.report.clone();
                State::Failed
            }
            (_, Some(Report::Result)) => State::Done,
            (Some(_), None) => State::Done,
            (None, None) if self.summary.is_some() => State::Done,
            (None, None) => {
                self.error = Some("stopped without a report".into());
                State::Failed
            }
        };
        self.pid = None;
        self.kept_worktree = kept_worktree;
        self.finished_at = Some(now);
    }

    /// Marks a run that could not start.
    pub fn fail(&mut self, error: String, now: u64) {
        self.state = State::Failed;
        self.error = Some(error);
        self.pid = None;
        self.finished_at = Some(now);
    }

    /// Whether `url` is the origin or one of the PRs this agent mentioned.
    pub fn touches(&self, item_id: &str, url: &str) -> bool {
        self.origin.item_id == item_id || self.prs.iter().any(|p| p == url)
    }

    /// Waiting on the user: asking a question or failed, and not marked done.
    pub fn needs_attention(&self) -> bool {
        !self.marked_done && matches!(self.state, State::NeedsInput | State::Failed)
    }

    /// `has_open_pr`: a PR this agent started from, opened or is working in is still open.
    pub fn group(&self, has_open_pr: bool) -> Group {
        if self.pinned {
            return Group::Pinned;
        }
        if self.marked_done && self.state != State::Running {
            return Group::Done;
        }
        match self.state {
            State::NeedsInput | State::Failed => Group::NeedsInput,
            State::Running => Group::Running,
            State::Done if has_open_pr => Group::Ready,
            State::Done => Group::Done,
        }
    }
}

fn file_for(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.json"))
}

pub fn save_in(dir: &Path, agent: &Agent) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{}.json.tmp", agent.id));
    std::fs::write(&tmp, serde_json::to_vec_pretty(agent)?)?;
    std::fs::rename(&tmp, file_for(dir, &agent.id))
}

pub fn save(agent: &Agent) -> std::io::Result<()> {
    save_in(&runner::agents_dir(), agent)
}

/// Every saved agent, oldest first. Unreadable files are skipped.
pub fn load_from(dir: &Path) -> Vec<Agent> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return vec![];
    };
    let mut out: Vec<Agent> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok())
        .collect();
    out.sort_by_key(|a| a.started_at);
    out
}

pub fn load_all() -> Vec<Agent> {
    load_from(&runner::agents_dir())
}

/// Whether a process with this id exists.
pub fn pid_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Asks the agent's process group to stop. The group id equals the pid because the runner starts
/// each backend as its own group leader.
pub fn stop(pid: u32) {
    let _ = std::process::Command::new("kill")
        .args(["-TERM", "--", &format!("-{pid}")])
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin() -> Origin {
        Origin {
            item_id: "PR_1".into(),
            repo: "r".into(),
            repo_full: "o/r".into(),
            number: 7,
            is_pr: true,
            url: "https://github.com/o/r/pull/7".into(),
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pane-agents-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn finished_with(output: &str, code: Option<i32>) -> Agent {
        let dir = scratch(&format!("fin{}", COUNTER.fetch_add(1, Ordering::Relaxed)));
        let log = dir.join("a.log");
        std::fs::write(
            &log,
            format!(
                "$ x\n\n--- prompt ---\nhttps://github.com/o/r/pull/1\n--- output ---\n{output}"
            ),
        )
        .unwrap();
        let mut a = Agent::new(
            "a".into(),
            "claude".into(),
            "do it".into(),
            origin(),
            log,
            10,
        );
        a.finish(code, None, 20);
        a
    }

    #[test]
    fn a_result_line_means_done() {
        let a = finished_with("Fixed it.\n\nresult: rebased and pushed", Some(0));
        assert_eq!(a.state, State::Done);
        assert_eq!(a.report.as_deref(), Some("rebased and pushed"));
        assert_eq!(a.finished_at, Some(20));
    }

    #[test]
    fn a_needs_input_line_blocks_even_on_exit_zero() {
        let a = finished_with("I found two.\n\nneeds input: which one?", Some(0));
        assert_eq!(a.state, State::NeedsInput);
        assert_eq!(a.report.as_deref(), Some("which one?"));
    }

    #[test]
    fn a_failed_line_or_a_bad_exit_code_means_failed() {
        let a = finished_with("failed: no write access", Some(0));
        assert_eq!(a.state, State::Failed);
        assert_eq!(a.error.as_deref(), Some("no write access"));
        let b = finished_with("result: ok", Some(2));
        assert_eq!(b.state, State::Failed);
        assert_eq!(b.error.as_deref(), Some("exited with code 2"));
        let c = finished_with("starting\nERROR: model not found\n", Some(1));
        assert_eq!(
            c.error.as_deref(),
            Some("exited with code 1: ERROR: model not found"),
            "a crash with no report shows the last line of output"
        );
    }

    #[test]
    fn no_closing_line_is_done_on_a_clean_exit() {
        assert_eq!(finished_with("All good.", Some(0)).state, State::Done);
    }

    #[test]
    fn a_run_that_outlived_pane_without_output_is_failed() {
        let a = finished_with("", None);
        assert_eq!(a.state, State::Failed);
        assert!(a.error.unwrap().contains("without a report"));
        assert_eq!(finished_with("done.\nresult: ok", None).state, State::Done);
    }

    #[test]
    fn pr_links_come_from_the_output_and_not_the_prompt() {
        let a = finished_with(
            "Opened https://github.com/o/r/pull/99.\nresult: ok",
            Some(0),
        );
        assert_eq!(a.prs, ["https://github.com/o/r/pull/99"]);
    }

    #[test]
    fn groups_follow_urgency() {
        let mut a = finished_with("result: ok", Some(0));
        assert_eq!(a.group(true), Group::Ready);
        assert_eq!(a.group(false), Group::Done);
        a.state = State::Failed;
        assert_eq!(a.group(true), Group::NeedsInput);
        a.state = State::Running;
        assert_eq!(a.group(false), Group::Running);
        assert!(Group::NeedsInput < Group::Ready && Group::Ready < Group::Running);
        assert!(Group::Pinned < Group::NeedsInput);
        a.pinned = true;
        assert_eq!(a.group(false), Group::Pinned, "a pin beats the state");
        a.pinned = false;
        a.state = State::NeedsInput;
        a.marked_done = true;
        assert_eq!(a.group(true), Group::Done, "a done mark beats the state");
        assert!(!a.needs_attention());
        a.state = State::Running;
        assert_eq!(
            a.group(false),
            Group::Running,
            "a running agent is never done"
        );
    }

    #[test]
    fn headline_prefers_the_report_then_the_prompt() {
        let mut a = Agent::new(
            "a".into(),
            "c".into(),
            "do\nit  now".into(),
            origin(),
            "x".into(),
            1,
        );
        assert_eq!(a.headline(), "do it now");
        a.report = Some("all done".into());
        a.state = State::Done;
        assert_eq!(a.headline(), "all done");
        a.report = None;
        a.summary = Some("\nFirst line.\nSecond.".into());
        assert_eq!(a.headline(), "First line.");
    }

    #[test]
    fn agents_round_trip_through_disk() {
        let dir = scratch("disk");
        let mut a = Agent::new(
            "a1".into(),
            "pi".into(),
            "p".into(),
            origin(),
            "l".into(),
            5,
        );
        a.prs.push("https://github.com/o/r/pull/3".into());
        save_in(&dir, &a).unwrap();
        std::fs::write(dir.join("junk.json"), "not json").unwrap();
        let loaded = load_from(&dir);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "a1");
        assert_eq!(loaded[0].backend, "pi");
        assert_eq!(loaded[0].prs, a.prs);
        assert!(loaded[0].is_running());
    }

    #[test]
    fn touches_matches_the_origin_or_a_linked_pr() {
        let mut a = Agent::new("a".into(), "c".into(), "p".into(), origin(), "l".into(), 1);
        assert!(a.touches("PR_1", "x"));
        assert!(!a.touches("PR_2", "https://github.com/o/r/pull/9"));
        a.prs.push("https://github.com/o/r/pull/9".into());
        assert!(a.touches("PR_2", "https://github.com/o/r/pull/9"));
    }

    #[test]
    fn a_stopped_run_is_failed_whatever_it_printed() {
        let dir = scratch("stopped");
        let log = dir.join("a.log");
        std::fs::write(&log, "--- output ---\nresult: ok").unwrap();
        let mut a = Agent::new("a".into(), "c".into(), "p".into(), origin(), log, 1);
        a.stopped = true;
        a.finish(Some(-1), None, 9);
        assert_eq!(a.state, State::Failed);
        assert_eq!(a.error.as_deref(), Some("stopped"));
    }

    #[test]
    fn pid_checks() {
        assert!(pid_alive(std::process::id()));
        assert!(!pid_alive(u32::MAX - 1));
    }
}
