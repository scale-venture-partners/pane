mod dispatch;
mod facets;
mod inference;
mod judging;
mod marking;
pub mod nav;
mod thread;
mod titles;

pub use dispatch::Target;
pub use nav::{Links, ListPane};

use crate::agents::Agent;
use crate::config::Config;
use crate::gh::{self, ActionReq, Detail, Item, Op, Snapshot};
use crate::runner;
use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect};
use ratatui::widgets::ListState;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc::UnboundedSender, Notify};

const DETAIL_STALE: Duration = Duration::from_secs(45);
/// Delays, after an action, at which the affected repo and PR are refreshed.
const ACTION_REFRESH_AT: &[Duration] = &[Duration::from_secs(3), Duration::from_secs(10)];
/// After a Claude run: it usually pushed, which restarts CI, and the new checks take a while to
/// show up, so look again later too.
const CLAUDE_REFRESH_AT: &[Duration] = &[
    Duration::from_secs(3),
    Duration::from_secs(10),
    Duration::from_secs(30),
];

/// Messages are short-lived and sent one at a time, so variant size does not matter.
#[allow(clippy::large_enum_variant)]
pub enum Msg {
    Term(Event),
    Tick,
    Loading,
    Progress(usize, usize),
    List(Result<Snapshot, String>),
    Viewer(Result<String, String>),
    Detail(String, Result<Detail, String>),
    Diff(String, Result<String, String>),
    /// What an action ran on, and its result.
    ActionDone(Acted, Result<String, String>),
    /// A targeted refresh of one repo is about to fetch.
    RepoRefreshing(String),
    RepoList(String, Result<Snapshot, String>),
    /// Re-fetch one item's details (checks, reviews, diff) if it is on screen.
    RefreshDetail(String),
    /// An agent's process started.
    AgentStarted(String, u32),
    AgentDone(String, Result<runner::Outcome, String>),
    /// A run that outlived pane has ended.
    AgentGone(String),
    /// A fresh read of the sessions started outside pane, and what could not be read.
    Sessions(Vec<Agent>, Vec<String>),
    /// A fresh read of the Linear issues.
    Linear(Result<Vec<Item>, String>),
    /// A model judgment finished.
    Judged(crate::judgments::Done),
    /// The whole conversation of an agent was read: its id, the activity it was read at, the turns.
    Thread(String, u64, Vec<crate::agents::Turn>),
}

/// Which of the three columns has the keyboard.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pane {
    Issues,
    Agents,
    Prs,
    Detail,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Prs,
    Issues,
}

pub enum Mode {
    Normal,
    Filter,
    Comment,
    Confirm(Op),
    /// The prompt editor for a new agent run, or for an answer to one.
    Compose(Box<dispatch::Compose>),
    /// Confirming a stop of the agent with this id.
    StopAgent(String),
    /// The go-to search across issues, agents and PRs.
    Goto(Box<nav::Goto>),
    /// Typing a new name for the agent with this id.
    Rename(String),
    Help,
}

/// The target of a finished action.
#[derive(Debug, Clone)]
pub struct Acted {
    pub repo_full: String,
    pub item_id: String,
    /// Set when the action ended the item's life: `MERGED` or `CLOSED`.
    pub ends_as: Option<&'static str>,
    /// Set when the action changed the draft state: the new value.
    pub draft: Option<bool>,
}

/// How long a locally known merge or close is trusted over GitHub's search index.
const CLOSED_TRUST: Duration = Duration::from_secs(120);
/// How long a merged or closed selected item lingers before the list moves on without you.
const GHOST_TTL: Duration = Duration::from_secs(60);

pub struct Status {
    pub text: String,
    pub error: bool,
    pub at: Instant,
}

pub struct App {
    pub cfg: Config,
    pub viewer: Option<String>,
    pub viewer_err: Option<String>,
    /// Fake data, no network: see `pane --demo`.
    pub demo: bool,
    pub progress: Option<(usize, usize)>,
    pub frame: usize,
    pub prs: Vec<Item>,
    pub issues: Vec<Item>,
    pub tab: Tab,
    /// The PR or issue the details and actions refer to.
    pub selected: Option<String>,
    /// Each item column's own selection, by item id; `lists` is indexed issues, PRs.
    pub sel_issue: Option<String>,
    pub sel_pr: Option<String>,
    pub lists: [ListPane; 2],
    /// The list column last focused; the details follow it while they have focus.
    pub last_list: Pane,
    /// The details show the selected agent, not an item.
    pub show_agent: bool,
    /// Rows in each column linked to what is selected.
    pub links: Links,
    /// Whether each column (issues, agents, PRs) shows a selection linked to the subject.
    pub aligned: [bool; 3],
    pub detail_open: bool,
    pub detail_scroll: u16,
    pub details: HashMap<String, Detail>,
    pub detail_err: HashMap<String, String>,
    pub diffs: HashMap<String, (Instant, String)>,
    pub diff_err: HashMap<String, String>,
    inflight: HashSet<String>,
    diff_inflight: HashSet<String>,
    pub check_hits: Vec<(Rect, String)>,
    pub diff_row: u16,
    pub file_rows: Vec<u16>,
    /// The selected item after it left the open list; kept on screen until you move off it.
    pub ghost: Option<Item>,
    ghost_since: Option<Instant>,
    pub agents: Vec<Agent>,
    pub pane: Pane,
    /// Filters of the issue and PR columns, and of the agents column.
    pub filters: [String; 2],
    pub agent_filter: String,
    /// While set, every column shows only the chain around one issue, agent or PR.
    pub focus: Option<nav::Focus>,
    /// Wakes the session importer, e.g. after a message was sent to a session.
    pub sessions_refresh: Arc<Notify>,
    /// The last prompt that was cancelled with text in it, offered again next time.
    pub draft: Option<String>,
    pub compose_chips: Vec<(Rect, usize)>,
    /// Imported sessions the user dismissed, by id.
    dismissed: HashSet<String>,
    import_error: Option<String>,
    linear_error: Option<String>,
    judging: Option<judging::Judging>,
    /// Whole conversations read for agents, by agent id.
    threads: HashMap<String, thread::Loaded>,
    thread_loading: HashSet<String>,
    transcript_cache: Option<thread::TranscriptCache>,
    /// The agent whose page was drawn last, and how far its page could scroll then; a page the
    /// user left at the bottom follows new messages.
    pub agent_page: Option<String>,
    pub agent_max_scroll: u16,
    /// Where the reply bar was drawn, for clicks.
    pub reply_area: Rect,
    /// Where each message of the agent on screen starts, for `[` and `]`.
    pub turn_rows: Vec<u16>,
    /// Pins and done marks, by agent id.
    marks: crate::marks::Marks,
    /// Pinned ids, shared with the background session import.
    pub pinned_shared: Arc<std::sync::Mutex<HashSet<String>>>,
    /// Sessions a model matched to a PR or issue, by agent id.
    inferred: HashMap<String, inference::Inferred>,
    /// Model-judged kind of each issue, by item id.
    facets: HashMap<String, &'static str>,
    /// How the issues column groups and orders its rows.
    pub issue_view: crate::triage::View,
    /// Group keys folded shut, for the issues and PRs columns.
    folded: [HashSet<String>; 2],
    /// Items that have a link, or an agent waiting on them; see `recompute_linked`.
    linked_ids: HashSet<String>,
    waiting_ids: HashSet<String>,
    /// Names the user typed for agents, by agent id.
    renames: std::collections::BTreeMap<String, String>,
    /// Column widths in percent: issues, agents, PRs, details.
    pub weights: [u16; 4],
    pub detail_area: Rect,
    pub body_area: Rect,
    /// The borders between columns, for dragging.
    pub divs: [Rect; 3],
    drag: Option<usize>,
    pub agent_sel: Option<String>,
    pub agent_state: ListState,
    pub agent_row_ids: Vec<Option<String>>,
    pub agent_area: Rect,
    /// All four columns fit; on a narrow terminal only the focused one and the details are shown.
    pub all_columns: bool,
    /// Save agent records to disk; off in tests and demo mode.
    pub persist_agents: bool,
    pub fresh: HashSet<String>,
    seen: HashMap<String, chrono::DateTime<chrono::Utc>>,
    pub last_ok: Option<Instant>,
    /// When the most recent fetch began; the next scheduled one is `refresh_secs` later.
    pub last_fetch_started: Option<Instant>,
    /// Repos with a targeted refresh fetching right now.
    pub repo_refreshing: HashSet<String>,
    /// Items merged or closed from here, by id: label, repo and when. GitHub's search index lags
    /// behind, so these stay out of the list (or ghosted) even if a refresh still returns them.
    closed: HashMap<String, (String, String, Instant)>,
    pub fetch_error: Option<String>,
    pub loading: bool,
    pub rate: Option<u64>,
    pub status: Option<Status>,
    pub mode: Mode,
    pub input: String,
    pub mine: bool,
    pub quit: bool,
    tx: UnboundedSender<Msg>,
    refresh: Arc<Notify>,
}

pub fn group_order(items: &[Item]) -> Vec<usize> {
    let groups: Vec<String> = items.iter().map(Item::group).collect();
    let mut latest: HashMap<&str, chrono::DateTime<chrono::Utc>> = HashMap::new();
    for (i, g) in items.iter().zip(&groups) {
        let e = latest.entry(g.as_str()).or_insert(i.updated_at);
        if i.updated_at > *e {
            *e = i.updated_at;
        }
    }
    let mut idx: Vec<usize> = (0..items.len()).collect();
    idx.sort_by(|&a, &b| {
        let (x, y) = (&items[a], &items[b]);
        latest[groups[b].as_str()]
            .cmp(&latest[groups[a].as_str()])
            .then_with(|| groups[a].cmp(&groups[b]))
            .then_with(|| y.updated_at.cmp(&x.updated_at))
    });
    idx
}

impl App {
    pub fn new(cfg: Config, tx: UnboundedSender<Msg>, refresh: Arc<Notify>) -> Self {
        Self {
            cfg,
            viewer: None,
            viewer_err: None,
            demo: false,
            progress: None,
            frame: 0,
            prs: vec![],
            issues: vec![],
            tab: Tab::Prs,
            selected: None,
            sel_issue: None,
            sel_pr: None,
            lists: [ListPane::default(), ListPane::default()],
            last_list: Pane::Prs,
            show_agent: false,
            links: Links::default(),
            aligned: [false; 3],
            detail_open: true,
            detail_scroll: 0,
            details: HashMap::new(),
            detail_err: HashMap::new(),
            diffs: HashMap::new(),
            diff_err: HashMap::new(),
            inflight: HashSet::new(),
            diff_inflight: HashSet::new(),
            check_hits: vec![],
            diff_row: 0,
            file_rows: vec![],
            ghost: None,
            ghost_since: None,
            agents: vec![],
            pane: Pane::Prs,
            filters: [String::new(), String::new()],
            agent_filter: String::new(),
            focus: None,
            sessions_refresh: Arc::new(Notify::new()),
            draft: None,
            compose_chips: vec![],
            dismissed: HashSet::new(),
            import_error: None,
            linear_error: None,
            judging: None,
            threads: HashMap::new(),
            thread_loading: HashSet::new(),
            transcript_cache: None,
            agent_page: None,
            agent_max_scroll: 0,
            reply_area: Rect::default(),
            turn_rows: vec![],
            marks: crate::marks::Marks::default(),
            pinned_shared: Arc::new(std::sync::Mutex::new(HashSet::new())),
            inferred: HashMap::new(),
            facets: HashMap::new(),
            issue_view: crate::triage::View::default(),
            folded: [HashSet::new(), HashSet::new()],
            linked_ids: HashSet::new(),
            waiting_ids: HashSet::new(),
            renames: std::collections::BTreeMap::new(),
            weights: [20, 22, 24, 34],
            detail_area: Rect::default(),
            body_area: Rect::default(),
            divs: [Rect::default(); 3],
            drag: None,
            agent_sel: None,
            agent_state: ListState::default(),
            agent_row_ids: vec![],
            agent_area: Rect::default(),
            all_columns: false,
            persist_agents: false,
            fresh: HashSet::new(),
            seen: HashMap::new(),
            last_ok: None,
            last_fetch_started: None,
            repo_refreshing: HashSet::new(),
            closed: HashMap::new(),
            fetch_error: None,
            loading: true,
            rate: None,
            status: None,
            mode: Mode::Normal,
            input: String::new(),
            mine: false,
            quit: false,
            tx,
            refresh,
        }
    }

    pub fn load_demo(&mut self) {
        let snap = crate::demo::snapshot();
        let mut details = crate::demo::details(&snap);
        let diffs = crate::demo::diffs(&snap, &mut details);
        self.demo = true;
        self.viewer = Some("mira-k".into());
        self.rate = snap.rate_remaining;
        self.agents = crate::demo::agents(&snap.prs, &snap.issues);
        self.prs = snap.prs;
        self.issues = snap.issues;
        self.details = details;
        let now = Instant::now();
        self.diffs = diffs.into_iter().map(|(k, v)| (k, (now, v))).collect();
        self.last_ok = Some(now);
        self.loading = false;
        self.recompute_linked();
        self.demo_guess();
        if let Some(id) = self
            .agents
            .iter()
            .find(|a| a.state == crate::agents::State::Done)
            .map(|a| a.id.clone())
        {
            self.marks.toggle_pin(&id);
            self.apply_marks();
        }
        self.ensure_selection();
    }

    /// Gives the first session with no certain link a generated title and an inferred PR in its
    /// repo, so the demo shows what `[judge]` adds.
    fn demo_guess(&mut self) {
        let unlinked = self.agents.iter().find(|a| {
            let l = self.certain_links_of_agent(a);
            l.prs.is_empty() && l.issues.is_empty()
        });
        let Some(a) = unlinked else {
            return;
        };
        let pr = self
            .prs
            .iter()
            .find(|p| p.gone.is_none() && p.repo_full == a.origin.repo_full);
        if let Some(p) = pr {
            let id = a.id.clone();
            let item_id = p.id.clone();
            self.inferred
                .insert(id, inference::Inferred { item_id, p: 0.82 });
        }
    }

    pub fn running_count(&self) -> usize {
        self.agents.iter().filter(|a| a.is_running()).count()
    }

    /// Why `item` must not be merged yet, or `None` if it may be. A PR into the default branch
    /// (or an allowed one) is fine; a PR into any other branch needs an open PR whose head is
    /// that branch, otherwise merging would orphan the commits (the usual cause: a stack whose
    /// parent was already merged into the default branch).
    pub fn merge_block_reason(&self, item: &Item) -> Option<String> {
        if item.kind != gh::Kind::Pr || item.base.is_empty() || self.base_is_safe(item) {
            return None;
        }
        let parent_open = self.prs.iter().any(|p| {
            p.repo_full == item.repo_full
                && p.head == item.base
                && p.gone.is_none()
                && p.id != item.id
        });
        (!parent_open).then(|| gh::merge_refusal(&item.base, &item.default_branch))
    }

    /// The base is a default branch (`main`, `master`, or the repo's own) or allowed by config.
    fn base_is_safe(&self, item: &Item) -> bool {
        item.base == "main"
            || item.base == "master"
            || (!item.default_branch.is_empty() && item.base == item.default_branch)
            || self.cfg.allows_merge_into(&item.base)
    }

    /// Time until the next scheduled refresh; `None` when none is scheduled (demo mode, or the
    /// first fetch has not started).
    pub fn next_refresh_in(&self) -> Option<Duration> {
        if self.demo {
            return None;
        }
        let due = self.last_fetch_started? + Duration::from_secs(self.cfg.refresh_secs);
        Some(due.saturating_duration_since(Instant::now()))
    }

    pub fn spinner(&self) -> &'static str {
        const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        FRAMES[self.frame % FRAMES.len()]
    }

    pub fn ghost_selected(&self) -> bool {
        match (&self.ghost, &self.selected) {
            (Some(g), Some(id)) => &g.id == id,
            _ => false,
        }
    }

    /// Marks cached details and diffs out of date without removing them, so the pane keeps
    /// showing the old content (and the scroll position) until the refetch lands.
    fn mark_stale(&mut self, only: Option<&str>) {
        let Some(old) = Instant::now().checked_sub(DETAIL_STALE + Duration::from_secs(1)) else {
            return;
        };
        for (id, d) in self.details.iter_mut() {
            if only.is_none_or(|o| o == id) {
                d.fetched = old;
            }
        }
        for (id, (t, _)) in self.diffs.iter_mut() {
            if only.is_none_or(|o| o == id) {
                *t = old;
            }
        }
    }

    /// Drops a lingering ghost after `GHOST_TTL` so an idle pane doesn't show a merged item forever.
    fn expire_ghost(&mut self) {
        let expired = self.ghost_since.is_some_and(|t| t.elapsed() > GHOST_TTL);
        if expired && self.ghost_selected() {
            self.drop_ghost_unless(None);
            self.ensure_selection();
        }
    }

    fn drop_ghost_unless(&mut self, keep: Option<&str>) {
        let Some(g) = &self.ghost else { return };
        if keep == Some(g.id.as_str()) {
            return;
        }
        let id = g.id.clone();
        self.ghost = None;
        self.ghost_since = None;
        self.prs.retain(|i| i.id != id);
        self.issues.retain(|i| i.id != id);
    }

    fn spawn_detail(&mut self, item: &Item) {
        if self.demo {
            return;
        }
        if !self.inflight.insert(item.id.clone()) {
            return;
        }
        let (tx, item) = (self.tx.clone(), item.clone());
        let linear = self
            .cfg
            .linear
            .clone()
            .filter(|_| item.source == gh::Source::Linear);
        tokio::spawn(async move {
            let r = match &linear {
                Some(cfg) => crate::linear::fetch_detail(cfg, &item).await,
                None => gh::fetch_detail(&item).await,
            }
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Detail(item.id, r));
        });
    }

    fn ensure_detail(&mut self) {
        if !self.detail_open && !self.ghost_selected() {
            return;
        }
        let Some(item) = self.selected_item() else {
            return;
        };
        let stale = self
            .details
            .get(&item.id)
            .is_none_or(|d| d.fetched.elapsed() > DETAIL_STALE);
        if stale {
            self.spawn_detail(&item);
        }
        let diff_stale = self
            .diffs
            .get(&item.id)
            .is_none_or(|(t, _)| t.elapsed() > DETAIL_STALE);
        if !self.demo
            && self.detail_open
            && item.kind == gh::Kind::Pr
            && diff_stale
            && self.diff_inflight.insert(item.id.clone())
        {
            let tx = self.tx.clone();
            tokio::spawn(async move {
                let r = gh::fetch_diff(&item).await.map_err(|e| format!("{e:#}"));
                let _ = tx.send(Msg::Diff(item.id, r));
            });
        }
    }

    fn label_ghost(&mut self, id: &str, state: &str) {
        if self.ghost.as_ref().is_none_or(|g| g.id != id) {
            return;
        }
        let label = if state == "OPEN" { "UNLISTED" } else { state }.to_string();
        for i in self.prs.iter_mut().chain(self.issues.iter_mut()) {
            if i.id == id {
                i.gone = Some(label.clone());
            }
        }
        if let Some(g) = self.ghost.as_mut() {
            g.gone = Some(label);
        }
    }

    pub fn check_url_at(&self, pos: Position) -> Option<String> {
        self.check_hits
            .iter()
            .find(|(r, _)| r.contains(pos))
            .map(|(_, u)| u.clone())
    }

    fn set_status(&mut self, text: impl Into<String>, error: bool) {
        self.status = Some(Status {
            text: text.into(),
            error,
            at: Instant::now(),
        });
    }

    /// Grows or shrinks the focused column by taking from, or giving to, its right neighbour
    /// (the details give to the PR column).
    fn resize(&mut self, grow: bool) {
        let i = self.pane.index();
        let partner = if i < 3 { i + 1 } else { 2 };
        self.shift_weight(i, partner, if grow { 3 } else { -3 });
        self.save_layout();
    }

    /// Moves `by` percent of width from column `to` to column `from`, keeping both usable.
    fn shift_weight(&mut self, from: usize, to: usize, by: i32) {
        const MIN: i32 = 8;
        let (a, b) = (i32::from(self.weights[from]), i32::from(self.weights[to]));
        let a2 = (a + by).clamp(MIN, a + b - MIN);
        self.weights[from] = a2 as u16;
        self.weights[to] = (a + b - a2) as u16;
    }

    fn layout_file() -> std::path::PathBuf {
        runner::state_dir().join("layout.json")
    }

    pub fn load_layout(&mut self) {
        let Ok(text) = std::fs::read_to_string(Self::layout_file()) else {
            return;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
            return;
        };
        if let Some(view) = v["view"].as_str().and_then(crate::triage::View::from_name) {
            self.issue_view = view;
        }
        let Some(w) = v["weights"].as_array() else {
            return;
        };
        let w: Vec<u64> = w.iter().filter_map(serde_json::Value::as_u64).collect();
        if w.len() == 4 && w.iter().sum::<u64>() == 100 && w.iter().all(|x| *x >= 8) {
            self.weights = [w[0] as u16, w[1] as u16, w[2] as u16, w[3] as u16];
        }
    }

    fn save_layout(&self) {
        if !self.persist_agents {
            return;
        }
        let v = serde_json::json!({ "weights": self.weights, "view": self.issue_view.name() });
        let file = Self::layout_file();
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(file, v.to_string());
    }

    /// Issue references in a PR's description count as links to those issues.
    fn add_body_refs(&mut self, id: &str, body: &str) {
        let Some(pr) = self
            .prs
            .iter_mut()
            .find(|p| p.id == id && p.kind == gh::Kind::Pr)
        else {
            return;
        };
        let refs = gh::extract_refs(body, &pr.repo_full)
            .into_iter()
            .chain(gh::linear_idents(body));
        for r in refs {
            if !pr.closes.contains(&r) {
                pr.closes.push(r);
            }
        }
    }

    /// Returns whether the screen needs redrawing.
    pub fn update(&mut self, msg: Msg) -> bool {
        let tick = matches!(msg, Msg::Tick);
        let relinks = !matches!(
            msg,
            Msg::Term(_)
                | Msg::Tick
                | Msg::Loading
                | Msg::Progress(..)
                | Msg::Viewer(_)
                | Msg::Detail(..)
                | Msg::Diff(..)
                | Msg::Thread(..)
        );
        match msg {
            Msg::Term(Event::Key(k)) if k.kind == KeyEventKind::Press => self.on_key(k),
            Msg::Term(Event::Mouse(m)) => self.on_mouse(m),
            Msg::Term(Event::Paste(text)) => self.on_paste(text),
            Msg::Term(_) | Msg::Tick => {
                self.frame = self.frame.wrapping_add(1);
                self.expire_ghost();
                if self
                    .status
                    .as_ref()
                    .is_some_and(|s| s.at.elapsed() > Duration::from_secs(8))
                {
                    self.status = None;
                }
            }
            Msg::Loading => {
                self.loading = true;
                self.last_fetch_started = Some(Instant::now());
                self.progress = None;
            }
            Msg::Progress(done, total) => self.progress = Some((done, total)),
            Msg::List(r) => self.on_list(r),
            Msg::Viewer(Ok(v)) => self.viewer = Some(v),
            Msg::Viewer(Err(e)) => self.viewer_err = Some(e),
            Msg::Detail(id, r) => {
                self.inflight.remove(&id);
                match r {
                    Ok(d) => {
                        self.detail_err.remove(&id);
                        self.add_body_refs(&id, &d.body);
                        self.label_ghost(&id, &d.state);
                        self.details.insert(id, d);
                    }
                    Err(e) => {
                        if self.details.contains_key(&id) {
                            self.set_status(format!("couldn't refresh details: {e}"), true);
                        }
                        self.detail_err.insert(id, e);
                    }
                }
            }
            Msg::Diff(id, r) => {
                self.diff_inflight.remove(&id);
                match r {
                    Ok(d) => {
                        self.diff_err.remove(&id);
                        self.diffs.insert(id, (Instant::now(), d));
                    }
                    Err(e) => {
                        if self.diffs.contains_key(&id) {
                            self.set_status(format!("couldn't refresh the diff: {e}"), true);
                        }
                        self.diff_err.insert(id, e);
                    }
                }
            }
            Msg::RepoRefreshing(repo) => {
                self.repo_refreshing.insert(repo);
            }
            Msg::RepoList(repo, r) => self.on_repo_list(repo, r),
            Msg::RefreshDetail(id) => {
                self.mark_stale(Some(&id));
                if self.selected.as_deref() == Some(id.as_str()) {
                    self.ensure_detail();
                }
            }
            Msg::ActionDone(acted, Ok(out)) => {
                self.mark_stale(None);
                self.set_status(
                    if out.is_empty() {
                        "done".to_string()
                    } else {
                        out
                    },
                    false,
                );
                if let Some(label) = acted.ends_as {
                    self.mark_closed(&acted, label);
                }
                if let Some(draft) = acted.draft {
                    if let Some(i) = self.prs.iter_mut().find(|i| i.id == acted.item_id) {
                        i.draft = draft;
                    }
                }
                self.ensure_detail();
                if acted.repo_full.is_empty() {
                    self.refresh.notify_one();
                } else {
                    self.schedule_refreshes(acted.repo_full, acted.item_id, ACTION_REFRESH_AT);
                }
            }
            Msg::ActionDone(_, Err(e)) => self.set_status(e, true),
            Msg::AgentStarted(id, pid) => self.on_agent_started(id, pid),
            Msg::AgentDone(id, r) => self.on_agent_done(id, r),
            Msg::AgentGone(id) => self.on_agent_gone(id),
            Msg::Sessions(list, errors) => self.on_sessions(list, errors),
            Msg::Linear(r) => self.on_linear(r),
            Msg::Judged(d) => self.on_judged(d),
            Msg::Thread(id, stamp, turns) => self.on_thread(id, stamp, turns),
        }
        if relinks {
            self.recompute_linked();
            self.refresh_inferred();
            self.refresh_facets();
        }
        !tick || self.tick_needs_redraw()
    }

    /// Ticks drive the spinner and the "updated Ns ago" label; skip redraws when nothing moves.
    fn tick_needs_redraw(&self) -> bool {
        self.last_ok.is_none()
            || self.loading
            || !self.inflight.is_empty()
            || !self.diff_inflight.is_empty()
            || self.running_count() > 0
            || self.frame.is_multiple_of(10)
    }

    fn on_list(&mut self, r: Result<Snapshot, String>) {
        self.loading = false;
        match r {
            Ok(snap) => {
                self.apply_snapshot(snap, None);
                self.last_ok = Some(Instant::now());
                self.fetch_error = None;
            }
            Err(e) => self.fetch_error = Some(e),
        }
    }

    fn on_repo_list(&mut self, repo_full: String, r: Result<Snapshot, String>) {
        self.repo_refreshing.remove(&repo_full);
        match r {
            Ok(snap) => self.apply_snapshot(snap, Some(&repo_full)),
            Err(e) => self.set_status(format!("couldn't refresh {repo_full}: {e}"), true),
        }
    }

    /// Turns the item an action just merged or closed into the lingering ghost right away,
    /// without waiting for GitHub's search to stop listing it.
    fn mark_closed(&mut self, acted: &Acted, label: &str) {
        self.closed.insert(
            acted.item_id.clone(),
            (label.to_string(), acted.repo_full.clone(), Instant::now()),
        );
        for list in [&mut self.prs, &mut self.issues] {
            if let Some(i) = list.iter_mut().find(|i| i.id == acted.item_id) {
                i.gone = Some(label.to_string());
                if self.selected.as_deref() == Some(acted.item_id.as_str()) {
                    self.ghost = Some(i.clone());
                    self.ghost_since = Some(Instant::now());
                }
            }
        }
        self.mark_stale(Some(&acted.item_id));
    }

    /// Applies locally known merges and closes to a freshly assembled list: the selected one
    /// stays as a labelled ghost, the rest are hidden. An entry is forgotten once GitHub stops
    /// listing the item, or after `CLOSED_TRUST`.
    fn apply_closed(&mut self, listed_in_scope: &HashSet<String>, only_repo: Option<&str>) {
        self.closed.retain(|id, (_, repo, at)| {
            let in_scope = only_repo.is_none_or(|r| r == repo);
            let fresh_enough = at.elapsed() < CLOSED_TRUST;
            let still_listed = !in_scope || listed_in_scope.contains(id);
            fresh_enough && still_listed
        });
        let selected = self.selected.clone();
        let closed = &self.closed;
        for list in [&mut self.prs, &mut self.issues] {
            list.retain_mut(|i| match closed.get(&i.id) {
                Some((label, _, _)) if selected.as_deref() == Some(i.id.as_str()) => {
                    i.gone = Some(label.clone());
                    true
                }
                Some(_) => false,
                None => true,
            });
        }
    }

    /// Replaces the lists with `snap`, or, given a repo, only that repo's items.
    fn apply_snapshot(&mut self, snap: Snapshot, only_repo: Option<&str>) {
        let first = self.last_ok.is_none() && only_repo.is_none();
        for i in snap.prs.iter().chain(snap.issues.iter()) {
            let changed = self.seen.get(&i.id).is_none_or(|t| *t != i.updated_at);
            let being_viewed = self.selected.as_deref() == Some(i.id.as_str());
            if changed && !first && !being_viewed {
                self.fresh.insert(i.id.clone());
            }
            self.seen.insert(i.id.clone(), i.updated_at);
        }
        let prev = self.selected_item();
        let listed: HashSet<String> = snap
            .prs
            .iter()
            .chain(snap.issues.iter())
            .map(|i| i.id.clone())
            .collect();
        match only_repo {
            None => {
                let linear: Vec<Item> = self
                    .issues
                    .iter()
                    .filter(|i| i.source == gh::Source::Linear)
                    .cloned()
                    .collect();
                self.prs = snap.prs;
                self.issues = snap.issues;
                self.issues.extend(linear);
            }
            Some(repo) => {
                for (list, new) in [(&mut self.prs, snap.prs), (&mut self.issues, snap.issues)] {
                    list.retain(|i| i.source == gh::Source::Linear || i.repo_full != repo);
                    list.extend(new);
                }
            }
        }
        self.apply_closed(&listed, only_repo);
        self.keep_ghost(prev);
        if snap.rate_remaining.is_some() {
            self.rate = snap.rate_remaining;
        }
        self.ensure_selection();
        if let Some(id) = self.selected.clone() {
            self.mark_stale(Some(&id));
        }
        self.ensure_detail();
    }

    /// Refreshes `repo_full`, and the details of `item_id`, at each of `delays` after something
    /// changed. GitHub's search index and CI lag behind writes by seconds, so one refresh is
    /// not enough.
    fn schedule_refreshes(
        &mut self,
        repo_full: String,
        item_id: String,
        delays: &'static [Duration],
    ) {
        if self.demo {
            return;
        }
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let mut waited = Duration::ZERO;
            for at in delays {
                tokio::time::sleep(*at - waited).await;
                waited = *at;
                if tx.send(Msg::RefreshDetail(item_id.clone())).is_err()
                    || tx.send(Msg::RepoRefreshing(repo_full.clone())).is_err()
                {
                    return;
                }
                let r = gh::fetch_repo(&repo_full)
                    .await
                    .map_err(|e| format!("{e:#}"));
                if tx.send(Msg::RepoList(repo_full.clone(), r)).is_err() {
                    return;
                }
            }
        });
    }

    /// Keeps the selected item on screen if the refresh dropped it from the open list.
    fn keep_ghost(&mut self, prev: Option<Item>) {
        let since = self.ghost.take().and_then(|g| {
            let same = prev.as_ref().is_some_and(|p| p.id == g.id);
            same.then_some(self.ghost_since).flatten()
        });
        self.ghost_since = None;
        let Some(mut item) = prev else { return };
        if let Some(listed) = self
            .prs
            .iter()
            .chain(self.issues.iter())
            .find(|i| i.id == item.id)
        {
            if listed.gone.is_some() {
                self.ghost = Some(listed.clone());
                self.ghost_since = Some(since.unwrap_or_else(Instant::now));
            }
            return;
        }
        let first_time = item.gone.is_none();
        item.gone.get_or_insert_with(|| "…".to_string());
        match item.kind {
            gh::Kind::Pr => self.prs.push(item.clone()),
            gh::Kind::Issue => self.issues.push(item.clone()),
        }
        self.ghost = Some(item.clone());
        self.ghost_since = Some(since.unwrap_or_else(Instant::now));
        if first_time {
            self.mark_stale(Some(&item.id));
        }
    }

    fn on_mouse(&mut self, m: MouseEvent) {
        if matches!(self.mode, Mode::Compose(_)) {
            self.on_mouse_compose(m);
            return;
        }
        if !matches!(self.mode, Mode::Normal) {
            return;
        }
        let pos = Position {
            x: m.column,
            y: m.row,
        };
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => self.on_click(pos),
            MouseEventKind::Drag(MouseButton::Left) => self.on_drag(pos),
            MouseEventKind::Up(MouseButton::Left) => {
                if self.drag.take().is_some() {
                    self.save_layout();
                }
            }
            MouseEventKind::ScrollDown => self.scroll(pos, 3),
            MouseEventKind::ScrollUp => self.scroll(pos, -3),
            _ => {}
        }
    }

    fn on_click(&mut self, pos: Position) {
        if self.all_columns {
            if let Some(d) = self.divs.iter().position(|r| r.contains(pos)) {
                self.drag = Some(d);
                return;
            }
        }
        if let Some(url) = self.check_url_at(pos) {
            self.open_link(&url);
        } else if self.on_agent_page() && self.reply_area.contains(pos) {
            self.talk();
        } else if self.agent_area.contains(pos) {
            let row = self.agent_state.offset() + (pos.y - self.agent_area.y) as usize;
            if let Some(Some(id)) = self.agent_row_ids.get(row).cloned() {
                self.jump_to(Pane::Agents, &id);
            }
        } else if let Some(tab) = [Tab::Issues, Tab::Prs]
            .into_iter()
            .find(|t| self.lists[nav::tab_idx(*t)].area.contains(pos))
        {
            let l = &self.lists[nav::tab_idx(tab)];
            let row = l.state.offset() + (pos.y - l.area.y) as usize;
            if let Some(Some(id)) = l.row_ids.get(row).cloned() {
                let pane = if tab == Tab::Issues {
                    Pane::Issues
                } else {
                    Pane::Prs
                };
                self.jump_to(pane, &id);
            }
        } else if self.detail_area.contains(pos) {
            self.set_pane(Pane::Detail);
        }
    }

    fn on_drag(&mut self, pos: Position) {
        let Some(d) = self.drag else {
            return;
        };
        let total = i32::from(self.body_area.width.max(1));
        let before: i32 = self.weights[..d].iter().map(|w| i32::from(*w)).sum();
        let x = i32::from(pos.x.saturating_sub(self.body_area.x)) + 1;
        let want = x * 100 / total - before;
        let by = want - i32::from(self.weights[d]);
        self.shift_weight(d, d + 1, by);
    }

    fn scroll(&mut self, pos: Position, delta: i32) {
        let step = delta.signum() as isize;
        if self.detail_area.contains(pos) {
            self.detail_scroll = (self.detail_scroll as i32 + delta).max(0) as u16;
        } else if self.agent_area.contains(pos) {
            self.move_agent_selection(step);
        } else if self.lists[0].area.contains(pos) {
            self.move_in(Tab::Issues, step);
        } else if self.lists[1].area.contains(pos) {
            self.move_in(Tab::Prs, step);
        } else if !self.all_columns {
            self.move_focused(step);
        }
    }

    fn open_detail(&mut self) {
        if self.selected.is_some() {
            self.detail_scroll = 0;
            self.ensure_detail();
        }
    }

    fn on_key(&mut self, k: KeyEvent) {
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        match &self.mode {
            Mode::Normal => self.on_key_normal(k),
            Mode::Filter => self.on_key_filter(k),
            Mode::Comment => self.on_key_comment(k),
            Mode::Confirm(_) => self.on_key_confirm(k),
            Mode::Compose(_) => self.on_key_compose(k),
            Mode::StopAgent(_) => self.on_key_stop(k),
            Mode::Goto(_) => self.on_key_goto(k),
            Mode::Rename(_) => self.on_key_rename(k),
            Mode::Help => self.mode = Mode::Normal,
        }
    }

    /// The filter of the focused column (of the list the details show, when they have focus).
    pub fn active_filter(&self) -> &str {
        match self.subject_pane() {
            Pane::Issues => &self.filters[0],
            Pane::Prs => &self.filters[1],
            _ => &self.agent_filter,
        }
    }

    fn active_filter_mut(&mut self) -> &mut String {
        match self.subject_pane() {
            Pane::Issues => &mut self.filters[0],
            Pane::Prs => &mut self.filters[1],
            _ => &mut self.agent_filter,
        }
    }

    fn on_key_filter(&mut self, k: KeyEvent) {
        let f = self.active_filter_mut();
        match k.code {
            KeyCode::Enter => self.mode = Mode::Normal,
            KeyCode::Esc => {
                f.clear();
                self.mode = Mode::Normal;
            }
            KeyCode::Backspace => {
                f.pop();
            }
            KeyCode::Char(c) => f.push(c),
            _ => {}
        }
        self.ensure_selection();
    }

    fn on_key_comment(&mut self, k: KeyEvent) {
        match k.code {
            KeyCode::Esc => {
                self.input.clear();
                self.mode = Mode::Normal;
            }
            KeyCode::Enter => {
                let body = std::mem::take(&mut self.input);
                self.mode = Mode::Normal;
                if !body.trim().is_empty() {
                    self.run(Op::Comment(body));
                }
            }
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::Char(c) => self.input.push(c),
            _ => {}
        }
    }

    fn on_key_rename(&mut self, k: KeyEvent) {
        let Mode::Rename(id) = &self.mode else {
            return;
        };
        let id = id.clone();
        match k.code {
            KeyCode::Esc => {
                self.input.clear();
                self.mode = Mode::Normal;
            }
            KeyCode::Enter => self.finish_rename(id),
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::Char(c) => self.input.push(c),
            _ => {}
        }
    }

    fn on_key_confirm(&mut self, k: KeyEvent) {
        let Mode::Confirm(op) = std::mem::replace(&mut self.mode, Mode::Normal) else {
            return;
        };
        if matches!(k.code, KeyCode::Char('y') | KeyCode::Char('Y')) {
            self.run(op);
        }
    }

    fn run(&mut self, op: Op) {
        if self.demo {
            self.set_status("demo mode: actions are disabled", true);
            return;
        }
        let Some(item) = self.selected_item() else {
            return;
        };
        if item.source == gh::Source::Linear {
            self.run_linear(op, item);
            return;
        }
        let acted = Acted {
            repo_full: item.repo_full.clone(),
            item_id: item.id.clone(),
            ends_as: match &op {
                Op::Merge(_) => Some("MERGED"),
                Op::Close => Some("CLOSED"),
                _ => None,
            },
            draft: match &op {
                Op::Draft => Some(true),
                Op::Ready => Some(false),
                _ => None,
            },
        };
        let merge_guard =
            (matches!(op, Op::Merge(_)) && !item.base.is_empty() && !self.base_is_safe(&item))
                .then(|| gh::MergeGuard {
                    base: item.base.clone(),
                    default_branch: item.default_branch.clone(),
                });
        let req = ActionReq {
            kind: item.kind,
            repo_full: item.repo_full.clone(),
            number: item.number,
            op,
            merge_guard,
        };
        self.set_status(format!("running on {}…", item.short()), false);
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let r = gh::run_action(&req).await.map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::ActionDone(acted, r));
        });
    }

    /// Comment on or close a Linear issue; GitHub's other actions do not apply to it.
    fn run_linear(&mut self, op: Op, item: Item) {
        let Some(cfg) = self.cfg.linear.clone() else {
            return;
        };
        let ends_as = matches!(op, Op::Close).then_some("CLOSED");
        let acted = Acted {
            repo_full: String::new(),
            item_id: item.id.clone(),
            ends_as,
            draft: None,
        };
        let tx = self.tx.clone();
        self.set_status(format!("running on {}…", item.short()), false);
        tokio::spawn(async move {
            let r = match op {
                Op::Comment(body) => crate::linear::comment(&cfg, &item, &body).await,
                Op::Close => crate::linear::close(&cfg, &item).await,
                _ => Err(anyhow::anyhow!("that action is for GitHub pull requests")),
            }
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::ActionDone(acted, r));
        });
    }

    /// Replaces the Linear issues with a fresh read; GitHub's stay as they are.
    fn on_linear(&mut self, r: Result<Vec<Item>, String>) {
        match r {
            Ok(items) => {
                self.linear_error = None;
                self.issues.retain(|i| i.source != gh::Source::Linear);
                self.issues.extend(items);
                self.ensure_selection();
            }
            Err(e) => {
                if self.linear_error.as_ref() != Some(&e) {
                    self.set_status(e.clone(), true);
                }
                self.linear_error = Some(e);
            }
        }
    }

    fn confirm(&mut self, op: Op) {
        if self.ghost_selected() {
            self.set_status("no longer open: nothing to do", true);
            return;
        }
        if self.selected.is_some() {
            self.mode = Mode::Confirm(op);
        }
    }

    fn on_key_normal(&mut self, k: KeyEvent) {
        let is_pr = self.tab == Tab::Prs;
        let page = (self.lists[nav::tab_idx(self.tab)].area.height as isize).max(4) - 2;
        // Commands are case-insensitive so Caps Lock or Shift never changes what a key does.
        let code = match k.code {
            KeyCode::Char(c) if c.is_ascii_alphabetic() => KeyCode::Char(c.to_ascii_lowercase()),
            other => other,
        };
        if k.modifiers.contains(KeyModifiers::CONTROL) && self.on_agent_page() {
            let half = i32::from(self.detail_area.height / 2).max(3);
            match code {
                KeyCode::Char('d') => return self.scroll_page(half),
                KeyCode::Char('u') => return self.scroll_page(-half),
                _ => {}
            }
        }
        match code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('?') => self.mode = Mode::Help,
            KeyCode::Tab => self.cycle_focus(true),
            KeyCode::BackTab => self.cycle_focus(false),
            KeyCode::Char('1') => self.set_pane(Pane::Issues),
            KeyCode::Char('2') => self.set_pane(Pane::Agents),
            KeyCode::Char('3') => self.set_pane(Pane::Prs),
            KeyCode::Char('j') | KeyCode::Down => self.move_focused(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_focused(-1),
            KeyCode::Home => self.move_focused(isize::MIN / 2),
            KeyCode::End => self.move_focused(isize::MAX / 2),
            KeyCode::PageDown | KeyCode::Char(' ') => {
                if self.pane == Pane::Detail {
                    self.scroll_page(10);
                } else {
                    self.move_focused(page);
                }
            }
            KeyCode::PageUp | KeyCode::Char('b') => {
                if self.pane == Pane::Detail {
                    self.scroll_page(-10);
                } else {
                    self.move_focused(-page);
                }
            }
            KeyCode::Enter => self.talk(),
            KeyCode::Right | KeyCode::Char('l') => self.move_pane(1),
            KeyCode::Left | KeyCode::Char('h') => self.move_pane(-1),
            KeyCode::Esc => {
                if !self.active_filter().is_empty() {
                    self.active_filter_mut().clear();
                    self.ensure_selection();
                } else if self.focus.is_some() {
                    self.toggle_focus();
                } else if self.pane == Pane::Detail {
                    self.set_pane(self.last_list);
                }
            }
            KeyCode::Char('<') | KeyCode::Char(',') => self.resize(false),
            KeyCode::Char('>') | KeyCode::Char('.') => self.resize(true),
            KeyCode::Char('u') | KeyCode::F(5) if !self.demo => {
                self.loading = true;
                self.refresh.notify_one();
            }
            KeyCode::Char('/') => self.mode = Mode::Filter,
            KeyCode::Char('i') => {
                if self.viewer.is_none() && !self.mine {
                    self.set_status("still looking up your GitHub login", true);
                } else {
                    self.mine = !self.mine;
                    self.ensure_selection();
                }
            }
            KeyCode::Char('o') => {
                if let Some(i) = self.selected_item() {
                    self.open_link(&i.url);
                }
            }
            KeyCode::Char('y') => {
                if let Some(i) = self.selected_item() {
                    match copy(&i.url) {
                        Ok(()) => self.set_status("copied URL", false),
                        Err(e) => self.set_status(format!("copy failed: {e}"), true),
                    }
                }
            }
            KeyCode::Char('f') => self.open_failing_check(),
            KeyCode::Char('d') if self.pane == Pane::Agents => self.toggle_done(),
            KeyCode::Char(']') if self.on_agent_page() => self.jump_turn(true),
            KeyCode::Char('[') if self.on_agent_page() => self.jump_turn(false),
            KeyCode::Char('d') if is_pr && self.detail_open => self.detail_scroll = self.diff_row,
            KeyCode::Char(']') if is_pr && self.detail_open => {
                if let Some(r) = self.file_rows.iter().find(|r| **r > self.detail_scroll) {
                    self.detail_scroll = *r;
                }
            }
            KeyCode::Char('[') if is_pr && self.detail_open => {
                if let Some(r) = self
                    .file_rows
                    .iter()
                    .rev()
                    .find(|r| **r < self.detail_scroll)
                {
                    self.detail_scroll = *r;
                }
            }
            KeyCode::Char('c') => {
                if self.ghost_selected() {
                    self.set_status("no longer open: nothing to do", true);
                } else if self.selected.is_some() {
                    self.input.clear();
                    self.mode = Mode::Comment;
                }
            }
            KeyCode::Char('r') if is_pr => self.edit_agent_prompt(self.cfg.claude_prompt.clone()),
            KeyCode::Char('t') if is_pr => {
                let open = self
                    .selected_item()
                    .and_then(|i| i.rabbit)
                    .is_some_and(|r| r.unresolved > 0);
                if open {
                    self.edit_agent_prompt(self.cfg.coderabbit_prompt.clone());
                } else {
                    self.set_status("no unresolved CodeRabbit comments on this PR", true);
                }
            }
            KeyCode::Char('x') if self.pane == Pane::Agents => self.end_agent(),
            KeyCode::Char('x') => self.confirm(Op::Close),
            KeyCode::Char('e') if self.pane == Pane::Agents => self.start_rename(),
            KeyCode::Char('*') if self.pane == Pane::Agents => self.toggle_pin(),
            KeyCode::Char('v') => self.cycle_view(),
            KeyCode::Char('-') => self.fold_group(),
            KeyCode::Char('=') => self.unfold_all(),
            KeyCode::Char('g') => self.open_goto(),
            KeyCode::Char('z') => self.toggle_focus(),
            KeyCode::Char('p') => self.jump_pending(),
            KeyCode::Char('s') => self.message_only(),
            KeyCode::Char('n') => {
                let prefill = match self.dispatch_item() {
                    Some(i) if i.kind == gh::Kind::Issue => self.cfg.issue_prompt.clone(),
                    _ => String::new(),
                };
                self.edit_agent_prompt(prefill);
            }
            KeyCode::Char('a') if is_pr => self.confirm(Op::Approve),
            KeyCode::Char('m') if is_pr => {
                let blocked = self
                    .selected_item()
                    .filter(|i| i.gone.is_none())
                    .and_then(|i| self.merge_block_reason(&i));
                match blocked {
                    Some(reason) => self.set_status(reason, true),
                    None => {
                        let m = self.cfg.merge_method.clone();
                        self.confirm(Op::Merge(m))
                    }
                }
            }
            KeyCode::Char('w') if is_pr => {
                let op = match self.selected_item() {
                    Some(i) if i.draft => Op::Ready,
                    _ => Op::Draft,
                };
                self.confirm(op)
            }
            _ => {}
        }
    }

    fn on_paste(&mut self, text: String) {
        match &mut self.mode {
            Mode::Compose(c) => c.area.insert_str(&text),
            Mode::Filter => {
                let t = text.replace(['\n', '\r'], " ");
                self.active_filter_mut().push_str(&t);
                self.ensure_selection();
            }
            Mode::Comment | Mode::Rename(_) => self.input.push_str(&text.replace('\r', "")),
            _ => {}
        }
    }

    /// Moves the selection in whichever pane has focus; in the details it scrolls.
    fn move_focused(&mut self, delta: isize) {
        match self.pane {
            Pane::Issues => self.move_in(Tab::Issues, delta),
            Pane::Prs => self.move_in(Tab::Prs, delta),
            Pane::Agents => self.move_agent_selection(delta),
            Pane::Detail => {
                self.detail_scroll = if delta < -1000 {
                    0
                } else if delta > 1000 {
                    u16::MAX
                } else {
                    (i32::from(self.detail_scroll) + delta as i32).clamp(0, i32::from(u16::MAX))
                        as u16
                };
            }
        }
    }

    fn open_link(&mut self, url: &str) {
        if let Err(e) = open_url(url) {
            self.set_status(e, true);
        }
    }

    fn open_failing_check(&mut self) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        let Some(d) = self.details.get(&id) else {
            self.set_status("open the PR first (Enter) to load checks", true);
            return;
        };
        let pick = d
            .checks
            .iter()
            .find(|c| c.ci == gh::Ci::Failure && c.url.is_some())
            .or_else(|| {
                d.checks
                    .iter()
                    .find(|c| c.ci == gh::Ci::Pending && c.url.is_some())
            });
        match pick.and_then(|c| c.url.clone()) {
            Some(u) => self.open_link(&u),
            None => self.set_status("no failing or pending check with a URL", false),
        }
    }
}

/// Only web links are opened: check and PR URLs come from GitHub's API and must not be able
/// to launch other URL schemes through the system opener.
pub fn is_web_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

fn open_url(url: &str) -> Result<(), String> {
    if !is_web_url(url) {
        return Err(format!("refusing to open a non-web link: {url}"));
    }
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    Command::new(opener)
        .arg(url.trim())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("could not open the link with {opener}: {e}"))
}

const CLIPBOARDS: &[(&str, &[&str])] = &[
    ("pbcopy", &[]),
    ("wl-copy", &[]),
    ("xclip", &["-selection", "clipboard"]),
    ("xsel", &["--clipboard", "--input"]),
];

fn copy(text: &str) -> std::io::Result<()> {
    for (prog, args) in CLIPBOARDS {
        let spawned = Command::new(prog)
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = spawned else { continue };
        if let Some(stdin) = child.stdin.as_mut() {
            stdin.write_all(text.as_bytes())?;
        }
        drop(child.stdin.take());
        child.wait()?;
        return Ok(());
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "no clipboard tool found (pbcopy, wl-copy, xclip, xsel)",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{Origin, State};

    fn start(app: &mut App, input: &str) {
        let (backend, task) = app.split_backend(input);
        if task.is_empty() {
            app.set_status("write a task for the agent", true);
        } else {
            app.start_agents(task, vec![backend]);
        }
    }

    fn busy(app: &App, item_id: &str) -> bool {
        app.agents
            .iter()
            .any(|a| a.is_running() && a.origin.item_id == item_id)
    }

    fn compose_text(app: &App) -> String {
        match &app.mode {
            Mode::Compose(c) => c.area.text(),
            _ => panic!("the prompt editor is not open"),
        }
    }

    use crate::gh::{Ci, Kind};
    use chrono::{TimeZone, Utc};

    fn item(repo: &str, n: u64, day: u32) -> Item {
        Item {
            id: format!("{repo}{n}"),
            kind: Kind::Pr,
            number: n,
            title: format!("title {n}"),
            url: format!("https://github.com/o/{repo}/pull/{n}"),
            repo: repo.into(),
            repo_full: format!("o/{repo}"),
            author: "will".into(),
            updated_at: Utc.with_ymd_and_hms(2026, 11, day, 0, 0, 0).unwrap(),
            draft: false,
            review: None,
            ci: Ci::None,
            gone: None,
            labels: vec![],
            head: String::new(),
            base: String::new(),
            comments: 0,
            default_branch: "main".into(),
            rabbit: None,
            closes: vec![],
            source: crate::gh::Source::Github,
            ident: String::new(),
            mine: false,
            triage: Default::default(),
        }
    }

    #[test]
    fn groups_by_most_recent_repo_then_item() {
        let items = vec![
            item("a", 1, 1),
            item("b", 2, 5),
            item("a", 3, 9),
            item("b", 4, 6),
        ];
        let order: Vec<u64> = group_order(&items)
            .into_iter()
            .map(|i| items[i].number)
            .collect();
        assert_eq!(order, [3, 1, 4, 2]);
    }

    #[test]
    fn filter_matches_all_words() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Config::default(), tx, Arc::new(Notify::new()));
        let i = item("tool", 12, 1);
        app.filters[1] = "tool title".into();
        assert!(app.matches(Tab::Prs, &i));
        app.filters[1] = "tool nope".into();
        assert!(!app.matches(Tab::Prs, &i));
    }

    #[test]
    fn filter_matches_label_names() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Config::default(), tx, Arc::new(Notify::new()));
        let mut i = item("tool", 1, 1);
        i.labels = vec![crate::gh::Label {
            name: "needs-review".into(),
            rgb: (0, 0, 0),
        }];
        app.filters[1] = "needs-review".into();
        assert!(app.matches(Tab::Prs, &i));
        app.filters[1] = "blocked".into();
        assert!(!app.matches(Tab::Prs, &i));
    }

    #[test]
    fn mine_filter_needs_viewer() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Config::default(), tx, Arc::new(Notify::new()));
        let i = item("a", 1, 1);
        app.mine = true;
        assert!(!app.matches(Tab::Prs, &i));
        app.viewer = Some("will".into());
        assert!(app.matches(Tab::Prs, &i));
    }

    fn loaded_app() -> App {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Config::default(), tx, Arc::new(Notify::new()));
        let snap = Snapshot {
            prs: vec![item("a", 1, 1), item("a", 2, 2), item("b", 3, 3)],
            issues: vec![],
            rate_remaining: None,
        };
        app.update(Msg::List(Ok(snap)));
        app
    }

    fn press(app: &mut App, code: KeyCode) {
        app.update(Msg::Term(Event::Key(KeyEvent::new(
            code,
            KeyModifiers::NONE,
        ))));
    }

    #[tokio::test]
    async fn first_item_selected_after_load() {
        let app = loaded_app();
        assert_eq!(app.selected.as_deref(), Some("b3"));
    }

    #[tokio::test]
    async fn j_k_move_and_clamp() {
        let mut app = loaded_app();
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.selected.as_deref(), Some("a2"));
        press(&mut app, KeyCode::End);
        assert_eq!(app.selected.as_deref(), Some("a1"));
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.selected.as_deref(), Some("a1"));
        press(&mut app, KeyCode::Home);
        assert_eq!(app.selected.as_deref(), Some("b3"));
    }

    #[tokio::test]
    async fn enter_on_an_item_without_agents_starts_one_and_l_opens_the_details() {
        let mut app = loaded_app();
        press(&mut app, KeyCode::Enter);
        assert!(matches!(&app.mode, Mode::Compose(c) if c.target == Target::New));
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('l'));
        assert_eq!(app.pane, Pane::Detail);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.pane, Pane::Prs);
        assert!(app.detail_open, "the details never close");
    }

    #[tokio::test]
    async fn tab_moves_to_the_next_column_even_when_it_is_empty() {
        let mut app = loaded_app();
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.pane, Pane::Issues);
        assert_eq!(app.selected, None, "there are no issues to select");
    }

    #[tokio::test]
    async fn writes_require_confirmation() {
        let mut app = loaded_app();
        press(&mut app, KeyCode::Char('m'));
        assert!(matches!(app.mode, Mode::Confirm(Op::Merge(_))));
        press(&mut app, KeyCode::Char('n'));
        assert!(matches!(app.mode, Mode::Normal));
        assert!(app.status.is_none());
    }

    #[tokio::test]
    async fn approve_ignored_on_issues_tab() {
        let mut app = loaded_app();
        press(&mut app, KeyCode::Char('1'));
        press(&mut app, KeyCode::Char('a'));
        assert!(matches!(app.mode, Mode::Normal));
    }

    #[tokio::test]
    async fn filter_narrows_and_esc_restores() {
        let mut app = loaded_app();
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Char('b'));
        assert_eq!(app.visible_of(Tab::Prs).len(), 1);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.visible_of(Tab::Prs).len(), 3);
    }

    #[tokio::test]
    async fn changed_items_are_marked_fresh_after_first_load() {
        let mut app = loaded_app();
        assert!(app.fresh.is_empty());
        let mut changed = item("a", 1, 20);
        changed.id = "a1".into();
        app.update(Msg::List(Ok(Snapshot {
            prs: vec![changed, item("a", 2, 2), item("b", 3, 3)],
            issues: vec![],
            rate_remaining: None,
        })));
        assert!(app.fresh.contains("a1"));
        assert!(!app.fresh.contains("a2"));
    }

    #[tokio::test]
    async fn failed_refresh_keeps_old_data() {
        let mut app = loaded_app();
        app.update(Msg::List(Err("boom".into())));
        assert_eq!(app.prs.len(), 3);
        assert_eq!(app.fetch_error.as_deref(), Some("boom"));
    }

    #[tokio::test]
    async fn merged_selected_item_stays_until_navigating_away() {
        let mut app = loaded_app();
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.selected.as_deref(), Some("a2"));
        let snap = Snapshot {
            prs: vec![item("a", 1, 1), item("b", 3, 3)],
            issues: vec![],
            rate_remaining: None,
        };
        app.update(Msg::List(Ok(snap)));
        assert_eq!(app.selected.as_deref(), Some("a2"));
        assert!(app.ghost_selected());
        assert_eq!(app.visible_of(Tab::Prs).len(), 3);
        app.label_ghost("a2", "MERGED");
        let shown = app.selected_item().unwrap();
        assert_eq!(shown.gone.as_deref(), Some("MERGED"));

        let again = Snapshot {
            prs: vec![item("a", 1, 1), item("b", 3, 3)],
            issues: vec![],
            rate_remaining: None,
        };
        app.update(Msg::List(Ok(again)));
        assert!(app.ghost_selected());
        assert_eq!(app.selected_item().unwrap().gone.as_deref(), Some("MERGED"));

        press(&mut app, KeyCode::Char('k'));
        assert!(app.ghost.is_none());
        assert_eq!(app.visible_of(Tab::Prs).len(), 2);
    }

    #[tokio::test]
    async fn ghost_expires_when_left_idle() {
        let mut app = loaded_app();
        press(&mut app, KeyCode::Char('j'));
        app.update(Msg::List(Ok(Snapshot {
            prs: vec![item("a", 1, 1), item("b", 3, 3)],
            issues: vec![],
            rate_remaining: None,
        })));
        assert!(app.ghost_selected());
        app.update(Msg::Tick);
        assert!(app.ghost_selected());

        app.ghost_since = Instant::now().checked_sub(GHOST_TTL + Duration::from_secs(1));
        app.update(Msg::Tick);
        assert!(app.ghost.is_none());
        assert_eq!(app.visible_of(Tab::Prs).len(), 2);
        assert!(app.selected.is_some());
    }

    #[tokio::test]
    async fn ghost_is_dropped_on_tab_switch() {
        let mut app = loaded_app();
        app.update(Msg::List(Ok(Snapshot {
            prs: vec![item("a", 1, 1), item("a", 2, 2)],
            issues: vec![],
            rate_remaining: None,
        })));
        assert!(app.ghost_selected());
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Tab);
        assert!(app.ghost.is_none());
        assert_eq!(app.prs.len(), 2);
    }

    #[tokio::test]
    async fn writes_blocked_on_ghost() {
        let mut app = loaded_app();
        app.update(Msg::List(Ok(Snapshot {
            prs: vec![item("a", 1, 1), item("a", 2, 2)],
            issues: vec![],
            rate_remaining: None,
        })));
        press(&mut app, KeyCode::Char('m'));
        assert!(matches!(app.mode, Mode::Normal));
        assert!(app.status.as_ref().is_some_and(|s| s.error));
    }

    #[tokio::test]
    async fn reopened_item_is_no_longer_a_ghost() {
        let mut app = loaded_app();
        let without = Snapshot {
            prs: vec![item("a", 1, 1), item("a", 2, 2)],
            issues: vec![],
            rate_remaining: None,
        };
        app.update(Msg::List(Ok(without)));
        assert!(app.ghost.is_some());
        let back = Snapshot {
            prs: vec![item("a", 1, 1), item("a", 2, 2), item("b", 3, 3)],
            issues: vec![],
            rate_remaining: None,
        };
        app.update(Msg::List(Ok(back)));
        assert!(app.ghost.is_none());
    }

    #[tokio::test]
    async fn claude_key_prefills_prompt_and_esc_cancels() {
        let mut app = loaded_app();
        press(&mut app, KeyCode::Char('r'));
        assert!(matches!(app.mode, Mode::Compose(_)));
        assert_eq!(compose_text(&app), Config::default().claude_prompt);
        press(&mut app, KeyCode::Esc);
        assert!(matches!(app.mode, Mode::Normal));
        assert!(app.agents.is_empty());
    }

    #[tokio::test]
    async fn claude_prompt_is_editable() {
        let mut app = loaded_app();
        press(&mut app, KeyCode::Char('r'));
        for _ in 0..compose_text(&app).chars().count() {
            press(&mut app, KeyCode::Backspace);
        }
        press(&mut app, KeyCode::Char('h'));
        press(&mut app, KeyCode::Char('i'));
        assert_eq!(compose_text(&app), "hi");
    }

    #[tokio::test]
    async fn claude_is_pr_only_and_blocked_in_demo_and_on_ghosts() {
        let mut app = loaded_app();
        press(&mut app, KeyCode::Char('1'));
        press(&mut app, KeyCode::Char('r'));
        assert!(matches!(app.mode, Mode::Normal));

        let mut app = loaded_app();
        app.demo = true;
        press(&mut app, KeyCode::Char('r'));
        assert!(
            matches!(app.mode, Mode::Compose(_)),
            "demo mode still shows the prompt editor"
        );
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.mode, Mode::Normal));
        assert!(app.status.as_ref().is_some_and(|s| s.error));
        assert!(app.agents.is_empty());

        let mut app = loaded_app();
        app.update(Msg::List(Ok(Snapshot {
            prs: vec![item("a", 1, 1), item("a", 2, 2)],
            issues: vec![],
            rate_remaining: None,
        })));
        assert!(app.ghost_selected());
        press(&mut app, KeyCode::Char('r'));
        assert!(matches!(app.mode, Mode::Normal));
    }

    fn no_checkout_app() -> (App, tokio::sync::mpsc::UnboundedReceiver<Msg>) {
        let cfg = Config {
            repo_roots: vec![],
            ..Config::default()
        };
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(cfg, tx, Arc::new(Notify::new()));
        app.update(Msg::List(Ok(Snapshot {
            prs: vec![item("a", 1, 1), item("a", 2, 2)],
            issues: vec![],
            rate_remaining: None,
        })));
        (app, rx)
    }

    #[tokio::test]
    async fn starting_an_agent_records_one_run_per_item() {
        let (mut app, mut rx) = no_checkout_app();
        start(&mut app, "do it");
        assert!(app.detail_open, "the run is shown in the PR view");
        assert_eq!(app.running_count(), 1);
        assert!(busy(&app, "a2"));
        assert_eq!(app.agents[0].prompt, "do it");
        assert_eq!(app.agents[0].backend, "claude");

        start(&mut app, "again");
        assert_eq!(app.agents.len(), 1, "second start is refused");
        assert!(app.status.as_ref().is_some_and(|s| s.error));

        let Some(Msg::AgentDone(id, r)) = rx.recv().await else {
            panic!("no completion")
        };
        assert_eq!(id, app.agents[0].id);
        assert!(
            r.is_err(),
            "no repo_roots, so the checkout lookup must fail"
        );
        app.update(Msg::AgentDone(id, r));
        assert!(!busy(&app, "a2"));
        assert_eq!(app.agents[0].state, State::Failed);
        assert!(app.agents[0].finished_at.is_some());
    }

    #[tokio::test]
    async fn an_at_prefix_picks_the_backend_and_unknown_ones_are_refused() {
        let (mut app, _rx) = no_checkout_app();
        assert_eq!(
            app.split_backend("@codex fix it"),
            ("codex".into(), "fix it".into())
        );
        assert_eq!(
            app.split_backend("fix it"),
            ("claude".into(), "fix it".into())
        );
        start(&mut app, "@pi go");
        assert_eq!(app.agents[0].backend, "pi");
        assert_eq!(app.agents[0].prompt, "go");
        press(&mut app, KeyCode::Char('j'));
        start(&mut app, "@nope go");
        assert_eq!(app.agents.len(), 1);
        let status = app.status.as_ref().unwrap();
        assert!(status.error && status.text.contains("known: claude, codex, pi"));
        start(&mut app, "@pi");
        assert_eq!(app.agents.len(), 1, "an empty task is refused");
    }

    fn outcome(code: i32) -> runner::Outcome {
        runner::Outcome {
            code,
            kept_worktree: None,
        }
    }

    fn log_with(name: &str, output: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("pane-app-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("a.log");
        std::fs::write(&log, format!("--- prompt ---\np\n--- output ---\n{output}")).unwrap();
        log
    }

    fn running_agent(id: &str, item_id: &str, log: std::path::PathBuf) -> Agent {
        let origin = Origin {
            item_id: item_id.into(),
            repo: "a".into(),
            repo_full: "o/a".into(),
            number: 1,
            is_pr: true,
            url: format!("https://github.com/o/a/pull/{}", &item_id[1..]),
        };
        Agent::new(id.into(), "claude".into(), "p".into(), origin, log, 100)
    }

    #[tokio::test]
    async fn different_items_can_run_at_once_and_a_finished_one_can_rerun() {
        let (mut app, _rx) = no_checkout_app();
        start(&mut app, "first");
        press(&mut app, KeyCode::Char('j'));
        start(&mut app, "second");
        assert_eq!(app.running_count(), 2);

        let first = app.agents[0].id.clone();
        app.update(Msg::AgentDone(first, Ok(outcome(0))));
        assert_eq!(app.running_count(), 1);
        press(&mut app, KeyCode::Char('k'));
        start(&mut app, "third");
        assert_eq!(
            app.agents.len(),
            3,
            "a new run is added next to the old one"
        );
        assert_eq!(app.agents[2].prompt, "third");
        assert_eq!(app.agents_for(&app.selected_item().unwrap()).len(), 2);
    }

    #[tokio::test]
    async fn completion_states_set_status_and_store_results() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Config::default(), tx, Arc::new(Notify::new()));
        app.agents.push(running_agent(
            "x",
            "a1",
            log_with("x", "All checks fixed.\nDetails follow."),
        ));
        app.agents
            .push(running_agent("y", "a2", log_with("y", "partial")));
        app.update(Msg::AgentDone("x".into(), Ok(outcome(0))));
        assert!(app.status.as_ref().is_some_and(|s| !s.error
            && s.text.contains("All checks fixed.")
            && !s.text.contains("Details")));
        assert_eq!(app.agents[0].state, State::Done);
        assert_eq!(
            app.agents[0].summary.as_deref(),
            Some("All checks fixed.\nDetails follow.")
        );
        app.update(Msg::AgentDone(
            "y".into(),
            Ok(runner::Outcome {
                code: 2,
                kept_worktree: Some("/tmp/wt".into()),
            }),
        ));
        assert!(app
            .status
            .as_ref()
            .is_some_and(|s| s.error && s.text.contains("exited with code 2")));
        assert_eq!(app.agents[1].state, State::Failed);
        assert_eq!(
            app.agents[1].kept_worktree.as_deref(),
            Some(std::path::Path::new("/tmp/wt"))
        );
    }

    fn agent_on(id: &str, item_id: &str, state: State, started: u64) -> Agent {
        let mut a = running_agent(id, item_id, "/tmp/none.log".into());
        a.state = state;
        a.started_at = started;
        a.report = Some(format!("report {id}"));
        a.summary = Some(format!("summary {id}"));
        a
    }

    /// a1 has an agent that needs input, a2 a running one, b3 a finished one.
    fn app_with_agents() -> App {
        let mut app = loaded_app();
        app.all_columns = true;
        app.agents
            .push(agent_on("n1", "a1", State::NeedsInput, 100));
        app.agents.push(agent_on("r2", "a2", State::Running, 200));
        let mut done = agent_on("d3", "b3", State::Done, 300);
        done.origin.url = "https://github.com/o/b/pull/3".into();
        done.origin.repo = "b".into();
        done.origin.repo_full = "o/b".into();
        done.origin.number = 3;
        app.agents.push(done);
        app
    }

    #[tokio::test]
    async fn agents_are_grouped_by_urgency_and_dismissed_ones_are_hidden() {
        let mut app = app_with_agents();
        app.agents.push(agent_on("old", "a1", State::Done, 50));
        app.agents[3].archived = true;
        let groups = app.agent_groups();
        let kinds: Vec<_> = groups.iter().map(|(g, _)| *g).collect();
        assert_eq!(
            kinds,
            [
                crate::agents::Group::NeedsInput,
                crate::agents::Group::Ready,
                crate::agents::Group::Running
            ]
        );
        assert_eq!(app.agent_count(), 3);
        assert_eq!(app.attention_count(), 1);
    }

    #[tokio::test]
    async fn moving_through_agents_moves_the_pr_pane_to_their_item() {
        let mut app = app_with_agents();
        press(&mut app, KeyCode::Char('2'));
        assert_eq!(app.pane, Pane::Agents);
        assert_eq!(app.agent_sel.as_deref(), Some("n1"));
        assert_eq!(app.selected.as_deref(), Some("a1"));
        assert!(app.detail_open, "the item opens beside the agents");
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.agent_sel.as_deref(), Some("d3"));
        assert_eq!(app.selected.as_deref(), Some("b3"));
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.selected.as_deref(), Some("a2"));
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.agent_sel.as_deref(), Some("r2"), "clamps at the end");
        press(&mut app, KeyCode::Char('3'));
        assert_ne!(app.pane, Pane::Agents);
    }

    #[tokio::test]
    async fn left_and_right_move_between_issues_agents_prs_and_details() {
        let mut app = app_with_agents();
        assert_eq!(app.pane, Pane::Prs);
        assert!(app.detail_open, "the details are always open");
        press(&mut app, KeyCode::Right);
        assert_eq!(app.pane, Pane::Detail);
        press(&mut app, KeyCode::Right);
        assert_eq!(app.pane, Pane::Detail, "details are the right edge");
        press(&mut app, KeyCode::Left);
        assert_eq!(app.pane, Pane::Prs);
        press(&mut app, KeyCode::Left);
        assert_eq!(app.pane, Pane::Agents);
        press(&mut app, KeyCode::Left);
        assert_eq!(app.pane, Pane::Issues);
        press(&mut app, KeyCode::Left);
        assert_eq!(app.pane, Pane::Issues, "issues are the left edge");
    }

    #[tokio::test]
    async fn right_from_an_agent_lands_on_its_pr_because_the_columns_stay_linked() {
        let mut app = app_with_agents();
        press(&mut app, KeyCode::Char('2'));
        assert_eq!(app.agent_sel.as_deref(), Some("n1"));
        assert_eq!(
            app.sel_pr.as_deref(),
            Some("a1"),
            "aligned when the agent was selected"
        );
        press(&mut app, KeyCode::Right);
        assert_eq!(app.pane, Pane::Prs);
        assert_eq!(app.selected.as_deref(), Some("a1"));
        press(&mut app, KeyCode::Left);
        assert_eq!(
            app.agent_sel.as_deref(),
            Some("n1"),
            "and back to the same agent"
        );
    }

    #[tokio::test]
    async fn in_the_details_up_and_down_scroll_instead_of_moving_the_selection() {
        let mut app = app_with_agents();
        let before = app.selected.clone();
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Down);
        assert_eq!(app.detail_scroll, 3);
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.detail_scroll, 2);
        press(&mut app, KeyCode::Home);
        assert_eq!(app.detail_scroll, 0);
        assert_eq!(app.selected, before);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.pane, Pane::Prs, "esc returns to the list");
    }

    #[tokio::test]
    async fn resize_keys_move_width_between_the_focused_column_and_its_neighbour() {
        let mut app = loaded_app();
        assert_eq!(app.weights, [20, 22, 24, 34]);
        press(&mut app, KeyCode::Char('2'));
        press(&mut app, KeyCode::Char('.'));
        assert_eq!(
            app.weights,
            [20, 25, 21, 34],
            "agents take from the PR column"
        );
        press(&mut app, KeyCode::Char(','));
        press(&mut app, KeyCode::Char(','));
        assert_eq!(app.weights, [20, 19, 27, 34]);
        press(&mut app, KeyCode::Char('3'));
        press(&mut app, KeyCode::Char('>'));
        assert_eq!(
            app.weights,
            [20, 19, 30, 31],
            "the PR column takes from the details"
        );
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Char('>'));
        assert_eq!(
            app.weights,
            [20, 19, 27, 34],
            "growing the details takes from the PRs"
        );
        for _ in 0..30 {
            press(&mut app, KeyCode::Char('>'));
        }
        assert_eq!(app.weights[2], 8, "a column never gets narrower than 8%");
        assert_eq!(app.weights.iter().sum::<u16>(), 100);
    }

    #[tokio::test]
    async fn dragging_a_border_resizes_and_a_drag_elsewhere_does_not() {
        let mut app = loaded_app();
        app.all_columns = true;
        app.body_area = Rect::new(0, 1, 200, 40);
        app.divs = [
            Rect::new(39, 1, 2, 40),
            Rect::new(83, 1, 2, 40),
            Rect::new(131, 1, 2, 40),
        ];
        let mouse = |kind, x| {
            Msg::Term(Event::Mouse(MouseEvent {
                kind,
                column: x,
                row: 5,
                modifiers: KeyModifiers::NONE,
            }))
        };
        app.update(mouse(MouseEventKind::Down(MouseButton::Left), 40));
        app.update(mouse(MouseEventKind::Drag(MouseButton::Left), 60));
        app.update(mouse(MouseEventKind::Up(MouseButton::Left), 60));
        assert_eq!(app.weights, [30, 12, 24, 34]);
        app.update(mouse(MouseEventKind::Down(MouseButton::Left), 132));
        app.update(mouse(MouseEventKind::Drag(MouseButton::Left), 150));
        app.update(mouse(MouseEventKind::Up(MouseButton::Left), 150));
        assert_eq!(app.weights, [30, 12, 33, 25]);
        app.update(mouse(MouseEventKind::Drag(MouseButton::Left), 10));
        assert_eq!(
            app.weights,
            [30, 12, 33, 25],
            "a drag that did not start on a border does nothing"
        );
    }

    #[tokio::test]
    async fn actions_taken_from_the_agents_column_act_on_its_pr() {
        let mut app = app_with_agents();
        press(&mut app, KeyCode::Char('2'));
        press(&mut app, KeyCode::Char('m'));
        assert!(
            matches!(app.mode, Mode::Confirm(Op::Merge(_))),
            "merge applies to the followed PR"
        );
    }

    #[tokio::test]
    async fn g_opens_a_search_that_lists_what_is_linked_to_the_selection_first() {
        let mut app = app_with_agents();
        app.select(Some("a1".into()));
        press(&mut app, KeyCode::Char('g'));
        assert!(matches!(app.mode, Mode::Goto(_)));
        let rows = app.goto_rows("");
        assert_eq!(rows.len(), 1, "only n1 is linked to PR a1");
        assert_eq!((rows[0].pane, rows[0].id.as_str()), (Pane::Agents, "n1"));
        assert!(rows[0].linked);
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.mode, Mode::Normal));
        assert_eq!(app.pane, Pane::Agents);
        assert_eq!(app.agent_sel.as_deref(), Some("n1"));
    }

    #[tokio::test]
    async fn typing_in_the_search_finds_items_and_agents_by_words_and_numbers() {
        let mut app = app_with_agents();
        press(&mut app, KeyCode::Char('g'));
        type_text(&mut app, "title 3");
        let rows = app.goto_rows("title 3");
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].pane, rows[0].id.as_str()), (Pane::Prs, "b3"));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.pane, Pane::Prs);
        assert_eq!(app.selected.as_deref(), Some("b3"));
        assert_eq!(app.agent_sel.as_deref(), Some("d3"), "its agent follows");

        press(&mut app, KeyCode::Char('g'));
        type_text(&mut app, "report r2");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.pane, Pane::Agents);
        assert_eq!(app.agent_sel.as_deref(), Some("r2"));
        assert_eq!(app.sel_pr.as_deref(), Some("a2"), "and the PR it works on");

        assert_eq!(app.goto_rows("#2").len(), 1, "a number finds the item");
        assert_eq!(app.goto_rows("o/a#1").len(), 1, "so does owner/name#number");
        assert!(app.goto_rows("no such thing").is_empty());
    }

    #[tokio::test]
    async fn going_to_a_row_the_filter_hides_clears_that_columns_filter() {
        let mut app = app_with_agents();
        app.filters[1] = "zzz".into();
        app.agent_filter = "zzz".into();
        app.jump_to(Pane::Prs, "b3");
        assert!(app.filters[1].is_empty());
        assert_eq!(app.selected.as_deref(), Some("b3"));
        app.jump_to(Pane::Agents, "r2");
        assert!(app.agent_filter.is_empty());
        assert_eq!(app.agent_sel.as_deref(), Some("r2"));
    }

    #[tokio::test]
    async fn esc_closes_the_search_without_moving() {
        let mut app = app_with_agents();
        let before = (app.pane, app.selected.clone());
        press(&mut app, KeyCode::Char('g'));
        type_text(&mut app, "title");
        press(&mut app, KeyCode::Esc);
        assert!(matches!(app.mode, Mode::Normal));
        assert_eq!((app.pane, app.selected.clone()), before);
    }

    fn linked_app() -> App {
        let mut app = loaded_app();
        let mut issue = item("a", 10, 1);
        issue.id = "i10".into();
        issue.kind = Kind::Issue;
        issue.updated_at = chrono::Utc::now();
        issue.url = "https://github.com/o/a/issues/10".into();
        let mut other = item("a", 11, 1);
        other.id = "i11".into();
        other.kind = Kind::Issue;
        other.updated_at = chrono::Utc::now();
        other.url = "https://github.com/o/a/issues/11".into();
        app.issues = vec![issue, other];
        app.prs.iter_mut().find(|p| p.id == "a2").unwrap().closes = vec!["o/a#10".into()];
        app.agents
            .push(agent_on("on_pr", "a2", State::Running, 100));
        let mut from_issue = agent_on("on_issue", "i10", State::NeedsInput, 90);
        from_issue.origin.is_pr = false;
        from_issue.origin.url = "https://github.com/o/a/issues/10".into();
        app.agents.push(from_issue);
        app.ensure_selection();
        app
    }

    #[tokio::test]
    async fn selecting_an_issue_aligns_its_agents_and_prs() {
        let mut app = linked_app();
        app.jump_to(Pane::Issues, "i10");
        assert_eq!(app.pane, Pane::Issues);
        assert_eq!(app.sel_pr.as_deref(), Some("a2"), "the PR that closes it");
        assert_eq!(
            app.agent_sel.as_deref(),
            Some("on_issue"),
            "needing input sorts first"
        );
        assert_eq!(app.links.agents, ["on_issue", "on_pr"]);
        assert_eq!(app.aligned, [true, true, true]);
        assert_eq!(app.selected.as_deref(), Some("i10"));
        assert!(app.is_linked(Pane::Prs, "a2") && app.is_linked(Pane::Agents, "on_pr"));
    }

    #[tokio::test]
    async fn selecting_a_pr_aligns_the_issue_it_closes_and_its_agents() {
        let mut app = linked_app();
        app.jump_to(Pane::Prs, "a2");
        assert_eq!(app.sel_issue.as_deref(), Some("i10"));
        assert_eq!(app.links.issues, ["i10"]);
        assert!(app.links.agents.contains(&"on_pr".to_string()));
        assert!(app.aligned[0] && app.aligned[1]);
    }

    #[tokio::test]
    async fn selecting_an_agent_aligns_its_issue_and_pr_and_leaves_unrelated_columns_alone() {
        let mut app = linked_app();
        app.jump_to(Pane::Agents, "on_issue");
        assert_eq!(app.sel_issue.as_deref(), Some("i10"));
        assert_eq!(
            app.sel_pr.as_deref(),
            Some("a2"),
            "the PR that closes its issue"
        );
        app.jump_to(Pane::Prs, "a1");
        assert!(
            !app.aligned[0],
            "a1 closes no issue, so that column is not aligned"
        );
        assert_eq!(
            app.sel_issue.as_deref(),
            Some("i10"),
            "it keeps its own selection"
        );
        app.jump_to(Pane::Issues, "i11");
        assert_eq!(
            app.aligned,
            [true, false, false],
            "nothing is linked to i11"
        );
        assert!(app.links.agents.is_empty() && app.links.prs.is_empty());
    }

    #[tokio::test]
    async fn the_details_follow_the_selection_in_every_column() {
        let mut app = linked_app();
        app.jump_to(Pane::Issues, "i10");
        assert_eq!(app.selected.as_deref(), Some("i10"));
        assert!(!app.show_agent);
        app.jump_to(Pane::Agents, "on_pr");
        assert!(app.show_agent, "an agent shows its own page");
        assert_eq!(
            app.selected.as_deref(),
            Some("a2"),
            "actions apply to its PR"
        );
        press(&mut app, KeyCode::Right);
        assert_eq!(app.pane, Pane::Prs);
        assert!(!app.show_agent);
        press(&mut app, KeyCode::Right);
        assert_eq!(app.pane, Pane::Detail);
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Left);
        assert_eq!(app.pane, Pane::Agents);
        assert!(app.show_agent);
    }

    #[tokio::test]
    async fn an_issue_in_a_pr_title_or_description_links_them() {
        let mut app = loaded_app();
        let mut issue = item("a", 10, 1);
        issue.id = "i10".into();
        issue.kind = Kind::Issue;
        app.issues = vec![issue];
        app.add_body_refs("a1", "This fixes #10 and mentions other/repo#3");
        assert_eq!(
            app.prs.iter().find(|p| p.id == "a1").unwrap().closes,
            ["o/a#10", "other/repo#3"]
        );
        app.jump_to(Pane::Prs, "a1");
        assert_eq!(
            app.links.issues,
            ["i10"],
            "only issues in the list are linked"
        );
        app.add_body_refs("i10", "ignored: issues are not scanned");
        app.add_body_refs("a1", "#10 again");
        assert_eq!(
            app.prs.iter().find(|p| p.id == "a1").unwrap().closes.len(),
            2
        );
    }

    fn linear_item(ident: &str, repo_full: &str, closes: &[&str]) -> Item {
        let mut i = item("SCA", 1, 1);
        i.id = format!("lin-{ident}");
        i.kind = Kind::Issue;
        i.updated_at = chrono::Utc::now();
        i.title = format!("linear {ident}");
        i.url = format!("https://linear.app/x/issue/{ident}");
        i.repo = ident.split('-').next().unwrap().into();
        i.repo_full = repo_full.into();
        i.source = crate::gh::Source::Linear;
        i.ident = ident.into();
        i.mine = true;
        i.closes = closes.iter().map(|c| c.to_string()).collect();
        i
    }

    #[tokio::test]
    async fn a_prs_title_naming_a_linear_issue_links_the_two() {
        let mut app = loaded_app();
        app.issues.push(linear_item("SCA-7", "o/a", &[]));
        app.prs.iter_mut().find(|p| p.id == "a2").unwrap().closes = vec!["SCA-7".into()];
        app.jump_to(Pane::Prs, "a2");
        assert_eq!(app.links.issues, ["lin-SCA-7"]);
        app.jump_to(Pane::Issues, "lin-SCA-7");
        assert_eq!(app.sel_pr.as_deref(), Some("a2"));
        assert_eq!(app.selected.as_deref(), Some("lin-SCA-7"));
    }

    #[tokio::test]
    async fn a_linear_issue_with_an_attached_pr_links_from_its_side() {
        let mut app = loaded_app();
        app.issues.push(linear_item("SCA-8", "o/a", &["o/a#1"]));
        app.jump_to(Pane::Issues, "lin-SCA-8");
        assert_eq!(
            app.links.prs,
            ["a1"],
            "attached through Linear's GitHub integration"
        );
        app.jump_to(Pane::Prs, "a1");
        assert_eq!(app.links.issues, ["lin-SCA-8"]);
    }

    #[tokio::test]
    async fn agents_link_to_a_linear_issue_through_its_pr_or_their_own_text() {
        let mut app = loaded_app();
        app.issues.push(linear_item("SCA-9", "o/a", &["o/a#2"]));
        app.agents
            .push(agent_on("on_pr", "a2", State::Running, 100));
        let mut talker = agent_on("talker", "zz", State::Done, 50);
        talker.origin.item_id = String::new();
        talker.refs = vec!["SCA-9".into()];
        app.agents.push(talker);
        app.jump_to(Pane::Issues, "lin-SCA-9");
        assert_eq!(
            app.links.agents,
            ["on_pr", "talker"],
            "by the PR, and by naming it"
        );
    }

    #[tokio::test]
    async fn a_linear_origin_is_labelled_with_its_identifier() {
        let i = linear_item("SCA-10", "o/a", &[]);
        let o = Origin::of(&i);
        assert_eq!(o.label(), "SCA-10");
        assert_eq!(o.item_id, "lin-SCA-10");
        assert!(!o.is_pr && o.repo_full == "o/a");
    }

    #[tokio::test]
    async fn an_agent_on_a_linear_issue_needs_a_repository_and_gets_the_issue_as_context() {
        let (mut app, _rx) = no_checkout_app();
        app.issues.push(linear_item("SCA-11", "", &[]));
        app.jump_to(Pane::Issues, "lin-SCA-11");
        assert_eq!(app.start_agents("fix it".into(), vec!["claude".into()]), 0);
        let status = app.status.as_ref().unwrap();
        assert!(
            status.error && status.text.contains("linear.team_repos.SCA"),
            "{}",
            status.text
        );
        app.issues.retain(|i| i.id != "lin-SCA-11");
        app.issues.push(linear_item("SCA-11", "o/a", &[]));
        app.jump_to(Pane::Issues, "lin-SCA-11");
        assert_eq!(app.start_agents("fix it".into(), vec!["claude".into()]), 1);
        assert_eq!(app.agents[0].origin.label(), "SCA-11");
        let p = runner::build_prompt(&linear_item("SCA-11", "o/a", &[]), "fix it", true);
        assert!(
            p.starts_with("Context: Linear issue SCA-11 \"linear SCA-11\""),
            "{p}"
        );
        assert!(p.contains("The code is in o/a"));
    }

    #[tokio::test]
    async fn github_refreshes_keep_the_linear_issues() {
        let mut app = loaded_app();
        app.on_linear(Ok(vec![linear_item("SCA-1", "o/a", &[])]));
        assert_eq!(app.issues.len(), 1);
        app.update(Msg::List(Ok(Snapshot {
            prs: vec![item("a", 1, 1)],
            issues: vec![],
            rate_remaining: None,
        })));
        assert!(
            app.issues.iter().any(|i| i.ident == "SCA-1"),
            "a full refresh keeps Linear's"
        );
        app.update(Msg::RepoList("o/a".into(), Ok(Snapshot::default())));
        assert!(
            app.issues.iter().any(|i| i.ident == "SCA-1"),
            "so does a repo refresh"
        );
        app.on_linear(Ok(vec![linear_item("SCA-2", "o/a", &[])]));
        let idents: Vec<&str> = app.issues.iter().map(|i| i.ident.as_str()).collect();
        assert_eq!(idents, ["SCA-2"], "Linear's own list is replaced");
    }

    #[tokio::test]
    async fn a_linear_error_is_shown_once_and_keeps_the_old_issues() {
        let mut app = loaded_app();
        app.on_linear(Ok(vec![linear_item("SCA-1", "", &[])]));
        app.on_linear(Err("Linear: bad key".into()));
        assert!(app.status.as_ref().is_some_and(|s| s.error));
        app.status = None;
        app.on_linear(Err("Linear: bad key".into()));
        assert!(app.status.is_none(), "not repeated every refresh");
        assert_eq!(app.issues.len(), 1);
        app.on_linear(Ok(vec![]));
        assert!(app.issues.is_empty());
    }

    #[tokio::test]
    async fn the_mine_filter_counts_linear_issues_assigned_to_you() {
        let mut app = loaded_app();
        app.viewer = Some("will".into());
        let mut mine = linear_item("SCA-3", "", &[]);
        mine.author = "someone else".into();
        let mut theirs = linear_item("SCA-4", "", &[]);
        theirs.mine = false;
        theirs.author = "will".into();
        app.issues = vec![mine, theirs];
        app.mine = true;
        let shown: Vec<String> = app
            .visible_of(Tab::Issues)
            .iter()
            .map(|i| i.ident.clone())
            .collect();
        assert_eq!(
            shown,
            ["SCA-3"],
            "assignment decides for Linear, not the author's name"
        );
    }

    #[tokio::test]
    async fn linear_teams_are_their_own_groups_apart_from_github_repos() {
        let mut app = loaded_app();
        let mut gh_issue = item("SCA", 5, 1);
        gh_issue.kind = Kind::Issue;
        gh_issue.id = "gh-sca".into();
        app.issues = vec![gh_issue, linear_item("SCA-5", "o/SCA", &[])];
        let order = group_order(&app.issues);
        let groups: Vec<String> = order.iter().map(|i| app.issues[*i].group()).collect();
        assert_eq!(groups.len(), 2);
        assert_ne!(groups[0], groups[1], "same name, different tracker");
    }

    #[tokio::test]
    async fn a_prs_description_naming_a_linear_issue_links_it() {
        let mut app = loaded_app();
        app.issues.push(linear_item("SCA-6", "", &[]));
        app.add_body_refs("a1", "Implements sca-6? No: SCA-6, per the plan");
        assert!(app
            .prs
            .iter()
            .find(|p| p.id == "a1")
            .unwrap()
            .closes
            .contains(&"SCA-6".to_string()));
        app.jump_to(Pane::Prs, "a1");
        assert_eq!(app.links.issues, ["lin-SCA-6"]);
    }

    #[tokio::test]
    async fn focusing_on_an_agent_shows_just_it_its_issues_and_its_prs() {
        let mut app = linked_app();
        app.jump_to(Pane::Agents, "on_issue");
        let before = app.visible_agent_ids().len();
        assert!(before > 1);
        press(&mut app, KeyCode::Char('z'));
        assert_eq!(app.focus.as_ref().unwrap().agents, ["on_issue"]);
        assert_eq!(app.visible_agent_ids(), ["on_issue"]);
        let ids = |app: &App, t: Tab| -> Vec<String> {
            app.visible_of(t).iter().map(|i| i.id.clone()).collect()
        };
        assert_eq!(
            ids(&app, Tab::Issues),
            ["i10"],
            "its issue, not the other one"
        );
        assert_eq!(
            ids(&app, Tab::Prs),
            ["a2"],
            "the PR that closes it, not a1 or b3"
        );
        press(&mut app, KeyCode::Char('z'));
        assert!(app.focus.is_none());
        assert_eq!(app.visible_agent_ids().len(), before);
        assert!(app.visible_of(Tab::Prs).len() > 1);
    }

    #[tokio::test]
    async fn focusing_on_a_pr_or_an_issue_keeps_its_chain() {
        let mut app = linked_app();
        app.jump_to(Pane::Prs, "a2");
        app.toggle_focus();
        let f = app.focus.clone().unwrap();
        assert_eq!(f.prs, ["a2"]);
        assert_eq!(f.issues, ["i10"]);
        assert!(f.agents.contains(&"on_pr".to_string()));
        assert_eq!(f.label, "a#2");
        app.toggle_focus();
        app.jump_to(Pane::Issues, "i11");
        app.toggle_focus();
        let f = app.focus.clone().unwrap();
        assert_eq!(f.issues, ["i11"]);
        assert!(f.agents.is_empty() && f.prs.is_empty());
        assert!(
            app.visible_agent_ids().is_empty(),
            "nothing is linked to i11"
        );
        assert_eq!(app.visible_of(Tab::Prs).len(), 0);
    }

    #[tokio::test]
    async fn moving_inside_a_focus_stays_inside_it_and_esc_ends_it() {
        let mut app = linked_app();
        app.jump_to(Pane::Issues, "i10");
        app.toggle_focus();
        press(&mut app, KeyCode::Char('2'));
        assert_eq!(app.visible_agent_ids().len(), 2, "both agents on the chain");
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('j'));
        assert!(app
            .visible_agent_ids()
            .contains(&app.agent_sel.clone().unwrap()));
        assert!(app.focus.is_some());
        press(&mut app, KeyCode::Esc);
        assert!(app.focus.is_none(), "esc widens again");
    }

    #[tokio::test]
    async fn a_filter_is_cleared_before_the_focus_and_going_elsewhere_ends_the_focus() {
        let mut app = linked_app();
        app.jump_to(Pane::Issues, "i10");
        app.toggle_focus();
        app.filters[0] = "linear".into();
        press(&mut app, KeyCode::Esc);
        assert!(app.filters[0].is_empty() && app.focus.is_some());
        app.jump_to(Pane::Prs, "a1");
        assert!(
            app.focus.is_none(),
            "a1 is outside the focus, so the focus ends"
        );
        assert_eq!(app.selected.as_deref(), Some("a1"));
    }

    #[tokio::test]
    async fn z_needs_something_selected() {
        let mut app = loaded_app();
        app.sel_pr = None;
        app.selected = None;
        app.pane = Pane::Issues;
        press(&mut app, KeyCode::Char('z'));
        assert!(app.focus.is_none());
        assert!(app.status.as_ref().is_some_and(|s| s.error));
    }

    #[tokio::test]
    async fn an_issue_run_that_opened_a_pr_is_found_from_both() {
        let mut app = loaded_app();
        let mut issue = item("a", 9, 1);
        issue.id = "i9".into();
        issue.kind = Kind::Issue;
        issue.url = "https://github.com/o/a/issues/9".into();
        app.issues.push(issue.clone());
        let mut run = agent_on("iss", "i9", State::Done, 10);
        run.origin.is_pr = false;
        run.origin.url = issue.url.clone();
        run.prs.push("https://github.com/o/a/pull/2".into());
        app.agents.push(run);
        let pr = app.prs.iter().find(|p| p.id == "a2").unwrap().clone();
        assert_eq!(app.agents_for(&pr).len(), 1);
        assert_eq!(app.agents_for(&issue).len(), 1);
        app.select_agent("iss".into());
        assert_eq!(
            app.selected.as_deref(),
            Some("a2"),
            "shows the PR it opened"
        );
        assert_eq!(
            app.agent_groups()[0].0,
            crate::agents::Group::Ready,
            "a finished run with an open PR is ready for review"
        );
    }

    #[tokio::test]
    async fn p_cycles_through_agents_that_need_input() {
        let mut app = app_with_agents();
        press(&mut app, KeyCode::Char('p'));
        assert_eq!(app.pane, Pane::Agents);
        assert_eq!(app.agent_sel.as_deref(), Some("n1"));
        app.agents.push(agent_on("n4", "b3", State::Failed, 400));
        press(&mut app, KeyCode::Char('p'));
        assert_eq!(app.agent_sel.as_deref(), Some("n4"));
        press(&mut app, KeyCode::Char('p'));
        assert_eq!(app.agent_sel.as_deref(), Some("n1"), "wraps");

        let mut none = loaded_app();
        press(&mut none, KeyCode::Char('p'));
        assert_ne!(none.pane, Pane::Agents);
        assert!(none.status.is_some());
    }

    #[tokio::test]
    async fn badges_mark_items_that_need_attention() {
        let app = app_with_agents();
        let badge = |id: &str| {
            let i = app.item_by_id(id).unwrap().clone();
            app.agent_badge(&i).map(|(g, _)| g)
        };
        assert_eq!(badge("a1"), Some("?"));
        assert_eq!(badge("a2"), Some(app.spinner()));
        assert_eq!(badge("b3"), None, "finished and clean: no badge");
    }

    #[tokio::test]
    async fn s_answers_a_waiting_agent_with_a_new_run_for_the_same_item() {
        let (mut app, _rx) = no_checkout_app();
        let mut waiting = agent_on("w", "a2", State::NeedsInput, 5);
        waiting.backend = "codex".into();
        app.agents.push(waiting);
        press(&mut app, KeyCode::Char('s'));
        assert!(matches!(&app.mode, Mode::Compose(c) if c.target == Target::Message("w".into())));
        for c in "per key".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.mode, Mode::Normal));
        assert_eq!(app.agents.len(), 2);
        assert!(app.agents[0].archived, "the answered run is replaced");
        assert_eq!(app.agents[1].prompt, "↩ per key");
        assert_eq!(app.agents[1].backend, "codex", "same backend");
        assert_eq!(app.agents[1].origin.item_id, "a2");
    }

    #[tokio::test]
    async fn s_does_nothing_unless_an_agent_is_waiting() {
        let mut app = app_with_agents();
        app.select(Some("a2".into()));
        press(&mut app, KeyCode::Char('s'));
        assert!(matches!(app.mode, Mode::Normal));
        assert!(app.status.as_ref().is_some_and(|s| s.error));
        app.select(Some("a1".into()));
        press(&mut app, KeyCode::Char('s'));
        assert!(
            matches!(app.mode, Mode::Compose(_)),
            "a1 has a waiting agent"
        );
        press(&mut app, KeyCode::Esc);
        assert!(matches!(app.mode, Mode::Normal));
        assert_eq!(app.agents.len(), 3);
    }

    #[tokio::test]
    async fn x_dismisses_a_finished_agent_and_confirms_before_stopping_a_running_one() {
        let mut app = app_with_agents();
        press(&mut app, KeyCode::Char('2'));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.agent_sel.as_deref(), Some("r2"));
        press(&mut app, KeyCode::Char('x'));
        assert!(matches!(&app.mode, Mode::StopAgent(id) if id == "r2"));
        press(&mut app, KeyCode::Char('n'));
        assert!(matches!(app.mode, Mode::Normal));
        assert!(!app.agents[1].stopped, "declined");

        app.agent_sel = Some("d3".into());
        press(&mut app, KeyCode::Char('x'));
        assert!(app.agents[2].archived);
        assert_eq!(app.agent_sel.as_deref(), Some("r2"), "selection moves on");
        assert_eq!(app.agent_count(), 2);
    }

    #[tokio::test]
    async fn x_still_closes_the_pr_outside_the_all_columns() {
        let mut app = app_with_agents();
        press(&mut app, KeyCode::Char('x'));
        assert!(matches!(app.mode, Mode::Confirm(Op::Close)));
    }

    #[tokio::test]
    async fn n_starts_a_prompt_prefilled_for_the_kind_of_item() {
        let mut app = loaded_app();
        press(&mut app, KeyCode::Char('n'));
        assert!(matches!(app.mode, Mode::Compose(_)));
        assert_eq!(compose_text(&app), "", "a PR starts with an empty prompt");
        press(&mut app, KeyCode::Esc);

        let mut issue = item("a", 9, 9);
        issue.id = "i9".into();
        issue.kind = Kind::Issue;
        issue.updated_at = chrono::Utc::now();
        app.issues.push(issue);
        press(&mut app, KeyCode::Char('1'));
        press(&mut app, KeyCode::Char('n'));
        assert_eq!(compose_text(&app), Config::default().issue_prompt);
    }

    #[tokio::test]
    async fn tab_cycles_issues_agents_prs_and_shift_tab_goes_back() {
        let mut app = loaded_app();
        assert_eq!(app.pane, Pane::Prs);
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.pane, Pane::Issues);
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.pane, Pane::Agents);
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.pane, Pane::Prs);
        press(&mut app, KeyCode::BackTab);
        assert_eq!(app.pane, Pane::Agents);
        press(&mut app, KeyCode::BackTab);
        assert_eq!(app.pane, Pane::Issues);
        press(&mut app, KeyCode::Char('3'));
        assert_eq!(app.pane, Pane::Prs);
        press(&mut app, KeyCode::Char('1'));
        assert_eq!(app.pane, Pane::Issues);
        press(&mut app, KeyCode::Char('2'));
        assert_eq!(app.pane, Pane::Agents);
    }

    #[tokio::test]
    async fn runs_that_outlived_pane_are_reattached_or_finalized() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Config::default(), tx, Arc::new(Notify::new()));
        let mut alive = running_agent("alive", "a1", log_with("alive", "still going"));
        alive.pid = Some(std::process::id());
        let dead_log = log_with("dead", "done it.\nresult: pushed");
        let mut dead = running_agent("dead", "a2", dead_log);
        dead.pid = Some(u32::MAX - 1);
        let lost = running_agent("lost", "a3", log_with("lost", ""));
        app.attach(vec![alive, dead, lost]);
        assert!(app.agents[0].is_running(), "its process is still there");
        assert_eq!(app.agents[1].state, State::Done);
        assert_eq!(app.agents[1].report.as_deref(), Some("pushed"));
        assert_eq!(app.agents[2].state, State::Failed, "no pid and no output");
        assert!(rx.try_recv().is_err(), "nothing ended yet");
    }

    fn press_with(app: &mut App, code: KeyCode, mods: KeyModifiers) {
        app.update(Msg::Term(Event::Key(KeyEvent::new(code, mods))));
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            press(app, KeyCode::Char(c));
        }
    }

    #[tokio::test]
    async fn enter_runs_the_prompt_and_backslash_enter_adds_a_line() {
        let (mut app, _rx) = no_checkout_app();
        press(&mut app, KeyCode::Char('n'));
        type_text(&mut app, "first\\");
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            compose_text(&app),
            "first\n",
            "the backslash became a newline"
        );
        type_text(&mut app, "second");
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.mode, Mode::Normal));
        assert_eq!(app.agents.len(), 1);
        assert_eq!(app.agents[0].prompt, "first\nsecond");
    }

    #[tokio::test]
    async fn alt_enter_and_shift_enter_add_a_line() {
        let mut app = loaded_app();
        press(&mut app, KeyCode::Char('n'));
        type_text(&mut app, "a");
        press_with(&mut app, KeyCode::Enter, KeyModifiers::ALT);
        type_text(&mut app, "b");
        press_with(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
        type_text(&mut app, "c");
        assert_eq!(compose_text(&app), "a\nb\nc");
        assert!(matches!(app.mode, Mode::Compose(_)));
    }

    #[tokio::test]
    async fn pasting_keeps_every_line_and_does_not_submit() {
        let mut app = loaded_app();
        press(&mut app, KeyCode::Char('n'));
        app.update(Msg::Term(Event::Paste("one\r\ntwo\n\nthree".into())));
        assert_eq!(compose_text(&app), "one\ntwo\n\nthree");
        assert!(matches!(app.mode, Mode::Compose(_)));
    }

    #[tokio::test]
    async fn the_editor_moves_and_edits_like_a_text_field() {
        let mut app = loaded_app();
        press(&mut app, KeyCode::Char('n'));
        type_text(&mut app, "hello world");
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Delete);
        press_with(&mut app, KeyCode::Char('w'), KeyModifiers::CONTROL);
        type_text(&mut app, "J");
        press(&mut app, KeyCode::End);
        press_with(&mut app, KeyCode::Backspace, KeyModifiers::ALT);
        assert_eq!(compose_text(&app), "Jello ");
        press_with(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(compose_text(&app), "");
    }

    #[tokio::test]
    async fn an_empty_prompt_keeps_the_editor_open() {
        let mut app = loaded_app();
        press(&mut app, KeyCode::Char('n'));
        type_text(&mut app, "   ");
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.mode, Mode::Compose(_)));
        assert!(app.status.as_ref().is_some_and(|s| s.error));
        assert!(app.agents.is_empty());
    }

    #[tokio::test]
    async fn cancelling_keeps_a_draft_for_the_next_prompt() {
        let mut app = loaded_app();
        press(&mut app, KeyCode::Char('n'));
        type_text(&mut app, "a long prompt I do not want to lose");
        press(&mut app, KeyCode::Esc);
        assert!(matches!(app.mode, Mode::Normal));
        press(&mut app, KeyCode::Char('n'));
        assert_eq!(compose_text(&app), "a long prompt I do not want to lose");
        assert!(app.draft.is_none(), "taken once");
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('R'));
        assert_eq!(
            compose_text(&app),
            Config::default().claude_prompt,
            "a prefilled prompt wins over the draft"
        );
    }

    #[tokio::test]
    async fn one_prompt_can_start_several_backends_but_not_the_same_one_twice() {
        let (mut app, _rx) = no_checkout_app();
        let n = app.start_agents(
            "compare approaches".into(),
            vec!["claude".into(), "codex".into(), "pi".into()],
        );
        assert_eq!(n, 3);
        assert_eq!(app.agents.len(), 3);
        let mut names: Vec<&str> = app.agents.iter().map(|a| a.backend.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["claude", "codex", "pi"]);
        assert!(app.agents.iter().all(|a| a.prompt == "compare approaches"));
        assert_eq!(app.start_agents("again".into(), vec!["codex".into()]), 0);
        assert_eq!(app.agents.len(), 3);
    }

    #[tokio::test]
    async fn the_backend_chip_cycle_goes_through_each_then_all() {
        let mut c = dispatch::Compose {
            area: crate::textarea::TextArea::default(),
            target: Target::New,
            title: String::new(),
            backends: vec!["claude".into(), "codex".into(), "pi".into()],
            chosen: vec![true, false, false],
            quote: None,
        };
        let on = |c: &dispatch::Compose| c.chosen_names();
        c.cycle(true);
        assert_eq!(on(&c), ["codex"]);
        c.cycle(true);
        assert_eq!(on(&c), ["pi"]);
        c.cycle(true);
        assert_eq!(on(&c), ["claude", "codex", "pi"]);
        c.cycle(true);
        assert_eq!(on(&c), ["claude"]);
        c.cycle(false);
        assert_eq!(on(&c), ["claude", "codex", "pi"], "backwards wraps to all");
        c.chosen = vec![true, true, false];
        c.cycle(true);
        assert_eq!(on(&c), ["claude"], "a custom mix starts the cycle over");
    }

    #[tokio::test]
    async fn tab_in_the_editor_changes_the_backends_and_clicks_toggle_them() {
        let mut app = loaded_app();
        app.cfg.agents.insert(
            "mine".into(),
            crate::config::AgentCmd {
                command: vec!["my-agent".into()],
                resume: None,
            },
        );
        press(&mut app, KeyCode::Char('n'));
        let names = match &app.mode {
            Mode::Compose(c) => c.backends.clone(),
            _ => panic!("no editor"),
        };
        assert!(names.contains(&"claude".into()) && names.contains(&"mine".into()));
        press(&mut app, KeyCode::Tab);
        let chosen = |app: &App| match &app.mode {
            Mode::Compose(c) => c.chosen_names(),
            _ => vec![],
        };
        assert_eq!(chosen(&app).len(), 1);
        assert_ne!(chosen(&app), ["claude"]);
        app.compose_chips = vec![(Rect::new(10, 5, 8, 1), 0)];
        app.update(Msg::Term(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 12,
            row: 5,
            modifiers: KeyModifiers::NONE,
        })));
        assert!(
            chosen(&app).contains(&"claude".to_string()),
            "clicked chip turned on"
        );
        assert!(chosen(&app).len() >= 2);
    }

    #[tokio::test]
    async fn a_start_that_fails_keeps_the_prompt_as_a_draft() {
        let mut app = loaded_app();
        press(&mut app, KeyCode::Char('n'));
        type_text(&mut app, "@nope do a thing");
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.mode, Mode::Normal));
        assert_eq!(app.draft.as_deref(), Some("@nope do a thing"));
        assert!(app.agents.is_empty());
    }

    fn external(id: &str, backend: &str, state: State, branch: Option<&str>) -> Agent {
        let origin = Origin {
            item_id: String::new(),
            repo: "a".into(),
            repo_full: "o/a".into(),
            number: 0,
            is_pr: false,
            url: String::new(),
        };
        let mut a = Agent::new(
            id.into(),
            backend.into(),
            "an outside session".into(),
            origin,
            "".into(),
            50,
        );
        a.state = state;
        a.external = true;
        a.branch = branch.map(str::to_string);
        a
    }

    #[tokio::test]
    async fn imported_sessions_replace_the_previous_import_and_keep_pane_runs() {
        let mut app = app_with_agents();
        app.on_sessions(
            vec![external("claude:1", "claude", State::Done, None)],
            vec![],
        );
        assert_eq!(app.agents.len(), 4);
        app.on_sessions(
            vec![
                external("codex:2", "codex", State::Running, None),
                external("pi:3", "pi", State::NeedsInput, None),
            ],
            vec![],
        );
        let ids: Vec<&str> = app.agents.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["n1", "r2", "d3", "codex:2", "pi:3"]);
        assert_eq!(app.agent_count(), 5);
    }

    #[tokio::test]
    async fn a_session_on_a_prs_branch_shows_up_on_that_pr() {
        let mut app = loaded_app();
        app.prs.iter_mut().find(|p| p.id == "a2").unwrap().head = "feat/x".into();
        app.on_sessions(
            vec![
                external("codex:1", "codex", State::Done, Some("feat/x")),
                external("pi:2", "pi", State::Done, Some("other")),
                external("claude:3", "claude", State::Done, None),
            ],
            vec![],
        );
        let pr = app.item_by_id("a2").unwrap().clone();
        let on: Vec<&str> = app.agents_for(&pr).iter().map(|a| a.id.as_str()).collect();
        assert_eq!(on, ["codex:1"]);
        let linked = app.agents.iter().find(|a| a.id == "codex:1").unwrap();
        assert_eq!(
            app.agent_primary_item(linked).map(|i| i.id.as_str()),
            Some("a2")
        );
        assert_eq!(
            app.agent_groups()[0].0,
            crate::agents::Group::Ready,
            "a finished session on an open PR is ready for review"
        );
        let unlinked = app.agents.iter().find(|a| a.id == "claude:3").unwrap();
        assert!(app.agent_primary_item(unlinked).is_none());
        app.prs.iter_mut().find(|p| p.id == "a2").unwrap().gone = Some("MERGED".into());
        let linked = app.agents.iter().find(|a| a.id == "codex:1").unwrap();
        assert!(
            app.agent_primary_item(linked).is_none(),
            "a merged PR is not followed"
        );
    }

    #[tokio::test]
    async fn sessions_from_other_repos_do_not_match_by_branch_name() {
        let mut app = loaded_app();
        app.prs.iter_mut().find(|p| p.id == "b3").unwrap().head = "feat/x".into();
        app.on_sessions(
            vec![external("pi:1", "pi", State::Done, Some("feat/x"))],
            vec![],
        );
        let pr = app.item_by_id("b3").unwrap().clone();
        assert!(
            app.agents_for(&pr).is_empty(),
            "the session is in o/a, the PR in o/b"
        );
    }

    #[tokio::test]
    async fn imported_sessions_can_be_messaged_but_not_stopped_and_can_be_dismissed() {
        let mut app = loaded_app();
        let mut waiting = external("claude:1", "claude", State::NeedsInput, None);
        waiting.session = Some("sess-1".into());
        app.on_sessions(
            vec![
                waiting,
                external("codex:2", "codex", State::Running, None),
                external("pi:3", "pi", State::Done, None),
            ],
            vec![],
        );
        press(&mut app, KeyCode::Char('2'));
        app.agent_sel = Some("claude:1".into());
        press(&mut app, KeyCode::Enter);
        assert!(
            matches!(&app.mode, Mode::Compose(c) if c.target == Target::Message("claude:1".into())),
            "a waiting session can be answered"
        );
        press(&mut app, KeyCode::Esc);
        app.agent_sel = Some("codex:2".into());
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.mode, Mode::Normal));
        assert!(app
            .status
            .as_ref()
            .is_some_and(|s| s.text.contains("still working")));
        press(&mut app, KeyCode::Char('x'));
        assert!(
            matches!(app.mode, Mode::Normal),
            "no stop prompt for a session pane did not start"
        );
        assert!(app
            .status
            .as_ref()
            .is_some_and(|s| s.text.contains("stop it in codex")));
        app.agent_sel = Some("pi:3".into());
        press(&mut app, KeyCode::Enter);
        assert!(
            app.status
                .as_ref()
                .is_some_and(|s| s.text.contains("no id")),
            "a session without an id cannot be messaged"
        );
        press(&mut app, KeyCode::Char('x'));
        assert!(app.agents.iter().find(|a| a.id == "pi:3").unwrap().archived);
        app.on_sessions(vec![external("pi:3", "pi", State::Done, None)], vec![]);
        assert!(
            app.agents.iter().find(|a| a.id == "pi:3").unwrap().archived,
            "a dismissed session stays dismissed across imports"
        );
    }

    #[tokio::test]
    async fn an_import_error_is_shown_once_until_it_changes() {
        let mut app = loaded_app();
        app.on_sessions(vec![], vec!["claude agents failed: boom".into()]);
        assert!(app.status.as_ref().is_some_and(|s| s.error));
        app.status = None;
        app.on_sessions(vec![], vec!["claude agents failed: boom".into()]);
        assert!(
            app.status.is_none(),
            "the same error is not repeated every refresh"
        );
        app.on_sessions(vec![], vec!["claude agents failed: other".into()]);
        assert!(app.status.is_some());
        app.on_sessions(vec![], vec![]);
        app.on_sessions(vec![], vec!["claude agents failed: boom".into()]);
        assert!(
            app.status.is_some(),
            "it is reported again after a clean import"
        );
    }

    #[tokio::test]
    async fn a_session_that_vanishes_clears_the_selection() {
        let mut app = loaded_app();
        app.on_sessions(vec![external("pi:1", "pi", State::Done, None)], vec![]);
        app.agent_sel = Some("pi:1".into());
        app.on_sessions(vec![], vec![]);
        assert!(app.agent_sel.is_none());
    }

    #[tokio::test]
    async fn enter_in_the_all_columns_messages_that_agent_and_names_it() {
        let mut app = app_with_agents();
        press(&mut app, KeyCode::Char('2'));
        press(&mut app, KeyCode::Enter);
        let title = match &app.mode {
            Mode::Compose(c) => c.title.clone(),
            _ => panic!("no editor"),
        };
        assert!(
            title.starts_with("Answer claude"),
            "n1 needs input: {title}"
        );
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Enter);
        let title = match &app.mode {
            Mode::Compose(c) => c.title.clone(),
            _ => panic!("no editor"),
        };
        assert!(title.starts_with("Message claude"), "d3 is done: {title}");
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.mode, Mode::Normal), "r2 is still running");
        assert!(app
            .status
            .as_ref()
            .is_some_and(|s| s.error && s.text.contains("still working")));
    }

    #[tokio::test]
    async fn enter_on_a_pr_with_an_agent_messages_it_instead_of_starting_another() {
        let mut app = app_with_agents();
        app.select(Some("a1".into()));
        press(&mut app, KeyCode::Enter);
        assert!(matches!(&app.mode, Mode::Compose(c) if c.target == Target::Message("n1".into())));
        press(&mut app, KeyCode::Esc);
        app.select(Some("b3".into()));
        app.agents.retain(|a| a.origin.item_id != "b3");
        press(&mut app, KeyCode::Enter);
        assert!(matches!(&app.mode, Mode::Compose(c) if c.target == Target::New));
    }

    #[tokio::test]
    async fn s_never_starts_a_new_agent() {
        let mut app = loaded_app();
        press(&mut app, KeyCode::Char('s'));
        assert!(matches!(app.mode, Mode::Normal));
        assert!(app.status.as_ref().is_some_and(|s| s.error));
    }

    #[tokio::test]
    async fn a_message_to_a_session_pane_did_not_start_resumes_it_in_its_directory() {
        let (mut app, mut rx) = no_checkout_app();
        let dir = std::env::temp_dir().join(format!("pane-resume-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        app.cfg.agents.insert(
            "mine".into(),
            crate::config::AgentCmd {
                command: vec!["true".into()],
                resume: Some(vec![
                    "sh".into(),
                    "-c".into(),
                    "echo \"got $0 $1 in $(pwd)\"".into(),
                    "{session}".into(),
                    "{prompt}".into(),
                ]),
            },
        );
        let mut ext = external("mine:s1", "mine", State::Done, None);
        ext.session = Some("s1".into());
        ext.cwd = Some(dir.clone());
        app.on_sessions(vec![ext], vec![]);
        press(&mut app, KeyCode::Char('2'));
        app.agent_sel = Some("mine:s1".into());
        press(&mut app, KeyCode::Enter);
        type_text(&mut app, "hello");
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.mode, Mode::Normal));
        let run = app.agents.iter().find(|a| !a.external).unwrap().clone();
        assert_eq!(run.prompt, "↩ hello");
        assert!(!run.transient);
        loop {
            match rx.recv().await.expect("a message") {
                Msg::AgentDone(id, r) => {
                    app.update(Msg::AgentDone(id, r));
                    break;
                }
                other => {
                    app.update(other);
                }
            }
        }
        let run = app.agents.iter().find(|a| !a.external).unwrap();
        assert_eq!(run.state, State::Done);
        let log = std::fs::read_to_string(&run.log).unwrap();
        let canonical = dir.canonicalize().unwrap();
        assert!(log.contains("got s1 hello"), "{log}");
        assert!(
            log.contains(canonical.to_str().unwrap()),
            "ran in the session's directory: {log}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_hand_over_message_leaves_no_run_behind() {
        let (mut app, mut rx) = no_checkout_app();
        let dir = std::env::temp_dir().join(format!("pane-handover-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        app.cfg.agents.insert(
            "mine".into(),
            crate::config::AgentCmd {
                command: vec!["true".into()],
                resume: Some(vec![
                    "sh".into(),
                    "-c".into(),
                    "echo started".into(),
                    "--bg".into(),
                ]),
            },
        );
        let mut ext = external("mine:s2", "mine", State::NeedsInput, None);
        ext.session = Some("s2".into());
        ext.cwd = Some(dir.clone());
        app.on_sessions(vec![ext], vec![]);
        press(&mut app, KeyCode::Char('2'));
        app.agent_sel = Some("mine:s2".into());
        press(&mut app, KeyCode::Enter);
        type_text(&mut app, "go on");
        press(&mut app, KeyCode::Enter);
        assert!(app.agents.iter().any(|a| a.transient));
        loop {
            match rx.recv().await.expect("a message") {
                Msg::AgentDone(id, r) => {
                    app.update(Msg::AgentDone(id, r));
                    break;
                }
                other => {
                    app.update(other);
                }
            }
        }
        assert!(app
            .agents
            .iter()
            .filter(|a| !a.external)
            .all(|a| a.archived));
        assert!(app
            .status
            .as_ref()
            .is_some_and(|s| s.text.contains("sent to mine")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn hosted_config(spawn: &str, resume: Option<&[&str]>) -> Config {
        let mut c = Config {
            repo_roots: vec![],
            ..Config::default()
        };
        c.sources.insert(
            "runs".into(),
            crate::config::SourceCmd {
                command: vec!["true".into()],
                backend: Some("hosted".into()),
                spawn: Some(vec![
                    "sh".into(),
                    "-c".into(),
                    spawn.into(),
                    "{repo}".into(),
                    "{number}".into(),
                    "{branch}".into(),
                    "{prompt}".into(),
                ]),
                resume: resume.map(|r| r.iter().map(|s| s.to_string()).collect()),
            },
        );
        c
    }

    async fn drain_until_done(app: &mut App, rx: &mut tokio::sync::mpsc::UnboundedReceiver<Msg>) {
        loop {
            match rx.recv().await.expect("a message") {
                Msg::AgentDone(id, r) => {
                    app.update(Msg::AgentDone(id, r));
                    return;
                }
                other => {
                    app.update(other);
                }
            }
        }
    }

    #[tokio::test]
    async fn a_source_with_spawn_is_offered_and_starts_runs_without_a_local_checkout() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            hosted_config("echo \"repo=$0 num=$1 branch=$2\"; echo \"$3\"", None),
            tx,
            Arc::new(Notify::new()),
        );
        app.update(Msg::List(Ok(Snapshot {
            prs: vec![item("a", 1, 1), item("a", 2, 2)],
            issues: vec![],
            rate_remaining: None,
        })));
        assert!(app.installed_backends().contains(&"hosted".to_string()));
        assert!(app.cfg.is_remote("hosted"));
        let n = app.start_agents("fix the flaky test".into(), vec!["hosted".into()]);
        assert_eq!(n, 1);
        assert!(app.agents[0].transient, "the source lists its own runs");
        drain_until_done(&mut app, &mut rx).await;
        let a = &app.agents[0];
        assert_eq!(a.state, State::Done, "{:?}", a.error);
        assert!(
            a.archived,
            "the pane record is hidden once the source can show it"
        );
        let log = std::fs::read_to_string(&a.log).unwrap();
        assert!(log.contains("repo=o/a num=2"), "{log}");
        assert!(log.contains("Task: fix the flaky test"), "{log}");
        assert!(
            !log.contains("worktree"),
            "no local checkout instructions: {log}"
        );
        assert!(app
            .status
            .as_ref()
            .is_some_and(|s| s.text.contains("sent to hosted")));
    }

    #[tokio::test]
    async fn messaging_a_run_on_a_source_without_resume_submits_a_follow_up() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            hosted_config("echo \"repo=$0 branch=$2\"; echo \"$3\"", None),
            tx,
            Arc::new(Notify::new()),
        );
        let mut ext = external("hosted:r1", "hosted", State::Done, Some("feat/x"));
        ext.origin.repo_full = "o/api".into();
        ext.prompt = "add rate limiting".into();
        ext.summary = Some("Added a limiter; which window do you want?".into());
        app.on_sessions(vec![ext], vec![]);
        press(&mut app, KeyCode::Char('2'));
        app.agent_sel = Some("hosted:r1".into());
        press(&mut app, KeyCode::Enter);
        assert!(
            matches!(&app.mode, Mode::Compose(_)),
            "a source with spawn can be messaged"
        );
        type_text(&mut app, "use a 60s window");
        press(&mut app, KeyCode::Enter);
        drain_until_done(&mut app, &mut rx).await;
        let run = app.agents.iter().find(|a| !a.external).unwrap();
        assert!(run.archived && run.transient);
        let log = std::fs::read_to_string(&run.log).unwrap();
        assert!(log.contains("repo=o/api branch=feat/x"), "{log}");
        assert!(log.contains("Earlier task: add rate limiting"), "{log}");
        assert!(log.contains("Its last report:\nAdded a limiter"), "{log}");
        assert!(log.contains("My message: use a 60s window"), "{log}");
    }

    #[tokio::test]
    async fn a_source_with_a_resume_command_is_resumed_without_a_directory() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            hosted_config(
                "echo spawned",
                Some(&[
                    "sh",
                    "-c",
                    "echo \"resumed $0: $1\"",
                    "{session}",
                    "{prompt}",
                ]),
            ),
            tx,
            Arc::new(Notify::new()),
        );
        let mut ext = external("hosted:r9", "hosted", State::NeedsInput, None);
        ext.session = Some("r9".into());
        ext.cwd = Some(std::path::PathBuf::new());
        app.on_sessions(vec![ext], vec![]);
        press(&mut app, KeyCode::Char('2'));
        app.agent_sel = Some("hosted:r9".into());
        press(&mut app, KeyCode::Enter);
        type_text(&mut app, "yes");
        press(&mut app, KeyCode::Enter);
        drain_until_done(&mut app, &mut rx).await;
        let run = app.agents.iter().find(|a| !a.external).unwrap();
        let log = std::fs::read_to_string(&run.log).unwrap();
        assert!(log.contains("resumed r9: yes"), "{log}");
    }

    #[tokio::test]
    async fn a_session_without_a_resume_command_explains_what_to_configure() {
        let mut app = loaded_app();
        let mut ext = external("mine:s3", "mine", State::Done, None);
        ext.session = Some("s3".into());
        app.on_sessions(vec![ext], vec![]);
        press(&mut app, KeyCode::Char('2'));
        app.agent_sel = Some("mine:s3".into());
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.mode, Mode::Normal));
        let t = app.status.as_ref().unwrap().text.clone();
        assert!(
            t.contains("resume = [...]") && t.contains("agents.mine"),
            "{t}"
        );
    }

    #[tokio::test]
    async fn the_agents_filter_narrows_the_column_and_leaves_the_list_alone() {
        let mut app = app_with_agents();
        app.agents[0].prompt = "migrate the billing tables".into();
        app.agents[0].report = Some("which schema?".into());
        press(&mut app, KeyCode::Char('2'));
        press(&mut app, KeyCode::Char('/'));
        type_text(&mut app, "billing");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.visible_agent_ids(), ["n1"]);
        assert_eq!(app.agent_sel.as_deref(), Some("n1"));
        assert!(app.filters[1].is_empty(), "the PR list filter is separate");
        assert_eq!(app.active_filter(), "billing");
        press(&mut app, KeyCode::Esc);
        assert!(app.agent_filter.is_empty());
        assert_eq!(app.visible_agent_ids().len(), 3);
        press(&mut app, KeyCode::Char('3'));
        assert_eq!(app.active_filter(), "");
    }

    #[tokio::test]
    async fn t_without_open_threads_does_nothing() {
        let mut app = loaded_app();
        press(&mut app, KeyCode::Char('t'));
        assert!(matches!(app.mode, Mode::Normal));
    }

    #[tokio::test]
    async fn commands_are_case_insensitive() {
        let mut app = loaded_app();
        press(&mut app, KeyCode::Char('J'));
        assert_eq!(app.selected.as_deref(), Some("a2"));
        press(&mut app, KeyCode::Char('R'));
        assert!(matches!(app.mode, Mode::Compose(_)));
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('M'));
        assert!(matches!(app.mode, Mode::Confirm(Op::Merge(_))));
    }

    #[tokio::test]
    async fn text_entry_stays_case_sensitive() {
        let mut app = loaded_app();
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Char('A'));
        assert_eq!(app.filters[1], "A");
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('c'));
        press(&mut app, KeyCode::Char('Q'));
        assert_eq!(app.input, "Q");
    }

    #[tokio::test]
    async fn every_command_key_has_one_meaning() {
        let mut app = loaded_app();
        press(&mut app, KeyCode::Char('i'));
        assert!(!app.mine, "no login known yet");
        app.viewer = Some("will".into());
        press(&mut app, KeyCode::Char('i'));
        assert!(app.mine);
        press(&mut app, KeyCode::Char('w'));
        assert!(matches!(app.mode, Mode::Confirm(Op::Draft | Op::Ready)));
        press(&mut app, KeyCode::Char('n'));
        press(&mut app, KeyCode::Char('c'));
        assert!(matches!(app.mode, Mode::Comment));
        app.mode = Mode::Normal;
        let before = app.issue_view;
        press(&mut app, KeyCode::Char('v'));
        assert_ne!(app.issue_view, before, "v changes the issues view");
        press(&mut app, KeyCode::Char('e'));
        assert!(
            matches!(app.mode, Mode::Normal),
            "e renames agents only; elsewhere it does nothing"
        );
    }

    #[tokio::test]
    async fn home_and_end_jump_to_the_ends() {
        let mut app = loaded_app();
        press(&mut app, KeyCode::End);
        assert_eq!(app.selected.as_deref(), Some("a1"));
        press(&mut app, KeyCode::Home);
        assert_eq!(app.selected.as_deref(), Some("b3"));
    }

    #[test]
    fn only_web_urls_are_opened() {
        assert!(is_web_url("https://example.com/x"));
        assert!(is_web_url("  HTTP://example.com"));
        for bad in [
            "file:///etc/passwd",
            "ssh://host",
            "slack://open",
            "javascript:alert(1)",
            "",
            "example.com",
        ] {
            assert!(!is_web_url(bad), "{bad}");
            assert!(open_url(bad).is_err(), "{bad}");
        }
    }

    fn stacked_app() -> App {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Config::default(), tx, Arc::new(Notify::new()));
        let mut root = item("r", 1, 9);
        root.head = "root".into();
        root.base = "main".into();
        let mut mid = item("r", 2, 8);
        mid.head = "mid".into();
        mid.base = "root".into();
        let mut top = item("r", 3, 7);
        top.head = "top".into();
        top.base = "mid".into();
        let mut lone = item("r", 4, 1);
        lone.head = "lone".into();
        lone.base = "main".into();
        app.update(Msg::List(Ok(Snapshot {
            prs: vec![lone, top, root, mid],
            issues: vec![],
            rate_remaining: None,
        })));
        app
    }

    #[tokio::test]
    async fn stacked_prs_nest_and_navigation_follows_the_tree() {
        let mut app = stacked_app();
        let rows: Vec<(u64, String)> = app
            .visible_rows_of(Tab::Prs)
            .into_iter()
            .map(|(i, p)| (i.number, p))
            .collect();
        assert_eq!(
            rows,
            [
                (1, "".to_string()),
                (2, "└─".to_string()),
                (3, "  └─".to_string()),
                (4, "".to_string())
            ]
        );
        assert_eq!(app.selected.as_deref(), Some("r1"));
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.selected.as_deref(), Some("r2"));
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.selected.as_deref(), Some("r3"));
    }

    #[tokio::test]
    async fn filtering_out_the_base_pr_promotes_its_children() {
        let mut app = stacked_app();
        app.filters[1] = "title 2".into();
        let rows = app.visible_rows_of(Tab::Prs);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1, "");
        app.filters[1] = "title".into();
        app.mine = true;
        app.viewer = Some("nobody".into());
        assert!(app.visible_rows_of(Tab::Prs).is_empty());
    }

    fn rabbit_app(unresolved: usize) -> App {
        let mut app = loaded_app();
        for pr in app.prs.iter_mut() {
            pr.rabbit = Some(crate::gh::Rabbit {
                unresolved,
                total: unresolved.max(1),
                capped: false,
            });
        }
        app
    }

    #[tokio::test]
    async fn t_opens_the_coderabbit_prompt_when_threads_are_open() {
        let mut app = rabbit_app(2);
        press(&mut app, KeyCode::Char('t'));
        assert!(matches!(app.mode, Mode::Compose(_)));
        assert_eq!(compose_text(&app), Config::default().coderabbit_prompt);
        assert!(compose_text(&app).contains("CodeRabbit"));
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('R'));
        assert_eq!(
            compose_text(&app),
            Config::default().claude_prompt,
            "r keeps its own prompt"
        );
    }

    #[tokio::test]
    async fn t_explains_when_there_is_nothing_to_resolve() {
        for mut app in [rabbit_app(0), loaded_app()] {
            press(&mut app, KeyCode::Char('t'));
            assert!(matches!(app.mode, Mode::Normal));
            assert!(app
                .status
                .as_ref()
                .is_some_and(|s| s.error && s.text.contains("CodeRabbit")));
        }
    }

    #[tokio::test]
    async fn t_is_pr_only_and_ignores_merged_items() {
        let mut app = rabbit_app(1);
        press(&mut app, KeyCode::Char('1'));
        press(&mut app, KeyCode::Char('t'));
        assert!(matches!(app.mode, Mode::Normal));

        let mut app = rabbit_app(1);
        app.update(Msg::List(Ok(Snapshot {
            prs: vec![item("a", 1, 1), item("a", 2, 2)],
            issues: vec![],
            rate_remaining: None,
        })));
        assert!(app.ghost_selected());
        press(&mut app, KeyCode::Char('t'));
        assert!(matches!(app.mode, Mode::Normal));
    }

    #[tokio::test]
    async fn coderabbit_runs_share_the_one_run_per_item_slot() {
        let (mut app, _rx) = no_checkout_app();
        app.prs[0].rabbit = Some(crate::gh::Rabbit {
            unresolved: 1,
            total: 1,
            capped: false,
        });
        app.prs[1].rabbit = app.prs[0].rabbit;
        start(&mut app, "repair");
        assert!(busy(&app, "a2"));
        press(&mut app, KeyCode::Char('t'));
        assert!(
            matches!(app.mode, Mode::Compose(_)),
            "the editor can open while busy"
        );
        start(&mut app, &Config::default().coderabbit_prompt);
        assert_eq!(app.agents.len(), 1, "a second run is refused");
        assert_eq!(app.agents[0].prompt, "repair");
        assert!(app.status.as_ref().is_some_and(|s| s.error));
    }

    #[tokio::test]
    async fn next_refresh_counts_down_from_the_last_fetch_start() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Config::default(), tx, Arc::new(Notify::new()));
        assert_eq!(
            app.next_refresh_in(),
            None,
            "nothing scheduled before the first fetch"
        );
        app.update(Msg::Loading);
        let next = app.next_refresh_in().unwrap();
        assert!(
            next <= Duration::from_secs(90) && next > Duration::from_secs(85),
            "{next:?}"
        );
        app.last_fetch_started = Some(Instant::now() - Duration::from_secs(100));
        assert_eq!(
            app.next_refresh_in(),
            Some(Duration::ZERO),
            "overdue clamps to zero"
        );
        app.demo = true;
        assert_eq!(app.next_refresh_in(), None);
    }

    fn detail_for() -> Detail {
        Detail {
            state: "OPEN".into(),
            created_at: String::new(),
            body: "old body".into(),
            head: String::new(),
            base: String::new(),
            mergeable: String::new(),
            merge_state: String::new(),
            additions: 0,
            deletions: 0,
            files: 0,
            labels: vec![],
            assignees: vec![],
            requested: vec![],
            reviews: vec![],
            checks: vec![],
            comments: vec![],
            rabbit_threads: vec![],
            fetched: Instant::now(),
        }
    }

    /// An app with details and a diff cached for the selected PR, in demo mode so that refetches
    /// never reach the network.
    fn app_with_cached_detail() -> App {
        let mut app = loaded_app();
        app.demo = true;
        press(&mut app, KeyCode::Enter);
        let id = app.selected.clone().unwrap();
        app.details.insert(id.clone(), detail_for());
        app.diffs
            .insert(id, (Instant::now(), "diff --git a/x b/x\n".into()));
        app
    }

    fn is_stale(app: &App, id: &str) -> bool {
        app.details[id].fetched.elapsed() > DETAIL_STALE && app.diffs[id].0.elapsed() > DETAIL_STALE
    }

    #[tokio::test]
    async fn a_refresh_keeps_showing_the_open_details_but_marks_them_stale() {
        let mut app = app_with_cached_detail();
        let id = app.selected.clone().unwrap();
        assert!(!is_stale(&app, &id));
        let snap = Snapshot {
            prs: vec![item("a", 1, 1), item("a", 2, 2), item("b", 3, 3)],
            issues: vec![],
            rate_remaining: None,
        };
        app.update(Msg::List(Ok(snap)));
        assert!(app.details.contains_key(&id), "details stay on screen");
        assert!(app.diffs.contains_key(&id), "the diff stays on screen");
        assert!(is_stale(&app, &id), "but will be refetched");
    }

    #[tokio::test]
    async fn only_the_selected_pr_is_marked_stale_by_a_refresh() {
        let mut app = app_with_cached_detail();
        let other = "a1".to_string();
        app.details.insert(other.clone(), detail_for());
        app.update(Msg::List(Ok(Snapshot {
            prs: vec![item("a", 1, 1), item("a", 2, 2), item("b", 3, 3)],
            issues: vec![],
            rate_remaining: None,
        })));
        assert!(app.details[&other].fetched.elapsed() <= DETAIL_STALE);
    }

    #[tokio::test]
    async fn actions_mark_everything_stale_instead_of_clearing_it() {
        let mut app = app_with_cached_detail();
        let id = app.selected.clone().unwrap();
        app.update(Msg::ActionDone(acted("o/a", "a1", None), Ok("done".into())));
        assert!(app.details.contains_key(&id) && app.diffs.contains_key(&id));
        assert!(is_stale(&app, &id));
    }

    #[tokio::test]
    async fn failed_refetches_keep_old_content_and_say_so() {
        let mut app = app_with_cached_detail();
        let id = app.selected.clone().unwrap();
        app.update(Msg::Detail(id.clone(), Err("HTTP 502".into())));
        assert!(app.details.contains_key(&id));
        assert!(app
            .status
            .as_ref()
            .is_some_and(|s| s.error && s.text.contains("couldn't refresh details")));
        app.status = None;
        app.update(Msg::Diff(id.clone(), Err("HTTP 502".into())));
        assert!(app
            .status
            .as_ref()
            .is_some_and(|s| s.error && s.text.contains("couldn't refresh the diff")));
        assert!(app.diffs.contains_key(&id));
    }

    #[tokio::test]
    async fn a_successful_refetch_replaces_the_old_content_and_clears_the_error() {
        let mut app = app_with_cached_detail();
        let id = app.selected.clone().unwrap();
        app.detail_err.insert(id.clone(), "old error".into());
        let mut fresh = detail_for();
        fresh.body = "new body".into();
        app.update(Msg::Detail(id.clone(), Ok(fresh)));
        assert_eq!(app.details[&id].body, "new body");
        assert!(!app.detail_err.contains_key(&id));
        assert!(!is_stale(&app, &id) || app.details[&id].fetched.elapsed() <= DETAIL_STALE);
    }

    fn two_repo_app() -> App {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Config::default(), tx, Arc::new(Notify::new()));
        app.demo = true;
        app.update(Msg::List(Ok(Snapshot {
            prs: vec![item("a", 1, 1), item("a", 2, 2), item("b", 3, 3)],
            issues: vec![],
            rate_remaining: Some(100),
        })));
        app
    }

    #[tokio::test]
    async fn a_repo_refresh_replaces_only_that_repos_items() {
        let mut app = two_repo_app();
        let started = app.last_ok;
        let mut changed = item("a", 1, 20);
        changed.title = "renamed".into();
        app.update(Msg::RepoList(
            "o/a".into(),
            Ok(Snapshot {
                prs: vec![changed, item("a", 9, 5)],
                issues: vec![],
                rate_remaining: None,
            }),
        ));
        let mut numbers: Vec<u64> = app.prs.iter().map(|p| p.number).collect();
        numbers.sort();
        assert_eq!(
            numbers,
            [1, 3, 9],
            "repo a's #2 is gone, repo b untouched, #9 added"
        );
        assert!(app.prs.iter().any(|p| p.title == "renamed"));
        assert_eq!(app.rate, Some(100), "no new rate info keeps the old");
        assert_eq!(app.last_ok, started, "the full-refresh clock is untouched");
        assert!(app.fetch_error.is_none());
    }

    #[tokio::test]
    async fn merging_in_a_repo_refresh_leaves_the_selected_pr_as_a_ghost() {
        let mut app = two_repo_app();
        press(&mut app, KeyCode::Char('j'));
        let id = app.selected.clone().unwrap();
        assert_eq!(id, "a2");
        app.update(Msg::RepoList(
            "o/a".into(),
            Ok(Snapshot {
                prs: vec![item("a", 1, 1)],
                issues: vec![],
                rate_remaining: None,
            }),
        ));
        assert!(
            app.ghost_selected(),
            "merged PR stays visible until you move off it"
        );
        assert_eq!(app.selected.as_deref(), Some("a2"));
    }

    #[tokio::test]
    async fn repo_refresh_failures_are_reported_and_keep_the_data() {
        let mut app = two_repo_app();
        app.update(Msg::RepoRefreshing("o/a".into()));
        assert!(app.repo_refreshing.contains("o/a"));
        app.update(Msg::RepoList("o/a".into(), Err("HTTP 502".into())));
        assert!(app.repo_refreshing.is_empty());
        assert_eq!(app.prs.len(), 3);
        assert!(app
            .status
            .as_ref()
            .is_some_and(|s| s.error && s.text.contains("couldn't refresh o/a")));
    }

    #[tokio::test]
    async fn the_item_you_are_looking_at_is_not_marked_changed_by_your_own_action() {
        let mut app = two_repo_app();
        let id = app.selected.clone().unwrap();
        let mut updated = item("a", 1, 25);
        updated.id = id.clone();
        app.update(Msg::RepoList(
            "o/a".into(),
            Ok(Snapshot {
                prs: vec![updated, item("a", 2, 2)],
                issues: vec![],
                rate_remaining: None,
            }),
        ));
        assert!(!app.fresh.contains(&id));
    }

    #[tokio::test]
    async fn other_repos_changes_found_by_a_repo_refresh_are_marked_fresh() {
        let mut app = two_repo_app();
        app.selected = Some("b3".into());
        let mut bumped = item("a", 2, 28);
        bumped.id = "a2".into();
        app.update(Msg::RepoList(
            "o/a".into(),
            Ok(Snapshot {
                prs: vec![item("a", 1, 1), bumped],
                issues: vec![],
                rate_remaining: None,
            }),
        ));
        assert!(app.fresh.contains("a2"));
    }

    #[tokio::test]
    async fn actions_do_not_trigger_a_full_refresh() {
        let notify = Arc::new(Notify::new());
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Config::default(), tx, notify.clone());
        app.update(Msg::List(Ok(Snapshot {
            prs: vec![item("a", 1, 1)],
            issues: vec![],
            rate_remaining: None,
        })));
        app.demo = true;
        app.update(Msg::ActionDone(acted("o/a", "a1", None), Ok("done".into())));
        let woke = tokio::time::timeout(Duration::from_millis(50), notify.notified()).await;
        assert!(woke.is_err(), "a targeted refresh is scheduled instead");
    }

    fn acted(repo: &str, id: &str, ends_as: Option<&'static str>) -> Acted {
        Acted {
            repo_full: repo.into(),
            item_id: id.into(),
            ends_as,
            draft: None,
        }
    }

    fn lists_snapshot(prs: Vec<Item>) -> Snapshot {
        Snapshot {
            prs,
            issues: vec![],
            rate_remaining: None,
        }
    }

    #[tokio::test]
    async fn merging_turns_the_pr_into_a_ghost_immediately() {
        let mut app = two_repo_app();
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.selected.as_deref(), Some("a2"));
        app.update(Msg::ActionDone(
            acted("o/a", "a2", Some("MERGED")),
            Ok("done".into()),
        ));
        assert!(app.ghost_selected());
        assert_eq!(app.selected_item().unwrap().gone.as_deref(), Some("MERGED"));
        assert_eq!(
            app.visible_of(Tab::Prs).len(),
            3,
            "still on screen until you move off it"
        );
        press(&mut app, KeyCode::Char('m'));
        assert!(
            matches!(app.mode, Mode::Normal),
            "a merged PR takes no more actions"
        );
    }

    #[tokio::test]
    async fn closing_is_labelled_closed_and_other_actions_do_not_ghost() {
        let mut app = two_repo_app();
        app.update(Msg::ActionDone(
            acted("o/a", "b3", Some("CLOSED")),
            Ok("done".into()),
        ));
        assert_eq!(app.selected_item().unwrap().gone.as_deref(), Some("CLOSED"));

        let mut app = two_repo_app();
        app.update(Msg::ActionDone(acted("o/a", "b3", None), Ok("done".into())));
        assert!(app.ghost.is_none());
        assert!(app.selected_item().unwrap().gone.is_none());
    }

    #[tokio::test]
    async fn search_lag_cannot_bring_a_merged_pr_back() {
        let mut app = two_repo_app();
        press(&mut app, KeyCode::Char('j'));
        app.update(Msg::ActionDone(
            acted("o/a", "a2", Some("MERGED")),
            Ok("done".into()),
        ));
        let still_listed =
            || lists_snapshot(vec![item("a", 1, 1), item("a", 2, 2), item("b", 3, 3)]);

        app.update(Msg::RepoList("o/a".into(), Ok(still_listed())));
        assert!(
            app.ghost_selected(),
            "search still lists it, but it stays a ghost"
        );
        assert_eq!(app.selected_item().unwrap().gone.as_deref(), Some("MERGED"));

        press(&mut app, KeyCode::Char('k'));
        assert!(app.ghost.is_none());
        app.update(Msg::RepoList("o/a".into(), Ok(still_listed())));
        app.update(Msg::List(Ok(still_listed())));
        assert!(
            app.prs.iter().all(|p| p.id != "a2"),
            "navigating away drops it even while search still lists it"
        );
    }

    #[tokio::test]
    async fn the_local_record_is_forgotten_once_search_catches_up() {
        let mut app = two_repo_app();
        press(&mut app, KeyCode::Char('j'));
        app.update(Msg::ActionDone(
            acted("o/a", "a2", Some("MERGED")),
            Ok("done".into()),
        ));
        press(&mut app, KeyCode::Char('k'));
        app.update(Msg::RepoList(
            "o/a".into(),
            Ok(lists_snapshot(vec![item("a", 1, 1)])),
        ));
        assert!(app.closed.is_empty(), "search no longer lists it");
        // a later reopen shows up normally
        app.update(Msg::RepoList(
            "o/a".into(),
            Ok(lists_snapshot(vec![item("a", 1, 1), item("a", 2, 2)])),
        ));
        assert!(app.prs.iter().any(|p| p.id == "a2"));
    }

    #[tokio::test]
    async fn a_repo_refresh_does_not_forget_other_repos_pending_closes() {
        let mut app = two_repo_app();
        app.update(Msg::ActionDone(
            acted("o/b", "b3", Some("CLOSED")),
            Ok("done".into()),
        ));
        app.update(Msg::RepoList(
            "o/a".into(),
            Ok(lists_snapshot(vec![item("a", 1, 1), item("a", 2, 2)])),
        ));
        assert!(app.closed.contains_key("b3"));
    }

    #[tokio::test]
    async fn local_closes_expire() {
        let mut app = two_repo_app();
        app.update(Msg::ActionDone(
            acted("o/a", "a1", Some("CLOSED")),
            Ok("done".into()),
        ));
        app.closed.get_mut("a1").unwrap().2 =
            Instant::now() - CLOSED_TRUST - Duration::from_secs(1);
        app.update(Msg::List(Ok(lists_snapshot(vec![
            item("a", 1, 1),
            item("a", 2, 2),
            item("b", 3, 3),
        ]))));
        assert!(app.closed.is_empty());
        assert!(app.prs.iter().any(|p| p.id == "a1" && p.gone.is_none()));
    }

    #[tokio::test]
    async fn a_finished_agent_marks_that_items_details_stale_even_when_not_selected() {
        for code in [0, 2] {
            let mut app = app_with_cached_detail();
            let selected = app.selected.clone().unwrap();
            let other = "a1".to_string();
            app.details.insert(other.clone(), detail_for());
            app.diffs
                .insert(other.clone(), (Instant::now(), String::new()));
            app.agents
                .push(running_agent("r1", &other, "/tmp/none.log".into()));
            assert_ne!(selected, other);

            app.update(Msg::AgentDone("r1".into(), Ok(outcome(code))));
            assert!(
                app.details[&other].fetched.elapsed() > DETAIL_STALE,
                "exit {code}: checks must be refetched, not shown from before the push"
            );
            assert!(app.diffs[&other].0.elapsed() > DETAIL_STALE);
            assert!(
                app.details[&selected].fetched.elapsed() <= DETAIL_STALE,
                "other PRs are left alone"
            );
        }
    }

    #[tokio::test]
    async fn an_agent_that_could_not_start_changes_nothing() {
        let mut app = app_with_cached_detail();
        let id = app.selected.clone().unwrap();
        app.agents
            .push(running_agent("r1", &id, "/tmp/none.log".into()));
        app.update(Msg::AgentDone("r1".into(), Err("no local clone".into())));
        assert!(app.details[&id].fetched.elapsed() <= DETAIL_STALE);
    }

    #[tokio::test]
    async fn refresh_detail_marks_one_item_stale() {
        let mut app = app_with_cached_detail();
        let id = app.selected.clone().unwrap();
        app.update(Msg::RefreshDetail(id.clone()));
        assert!(app.details[&id].fetched.elapsed() > DETAIL_STALE);
        app.update(Msg::RefreshDetail("unknown".into()));
    }

    #[test]
    fn refresh_schedules_look_again_later_after_claude() {
        for schedule in [ACTION_REFRESH_AT, CLAUDE_REFRESH_AT] {
            assert!(schedule.windows(2).all(|w| w[0] < w[1]), "must ascend");
            assert!(schedule[0] <= Duration::from_secs(5), "first look is soon");
        }
        assert!(CLAUDE_REFRESH_AT.last().unwrap() >= &Duration::from_secs(30));
        assert!(CLAUDE_REFRESH_AT.len() > ACTION_REFRESH_AT.len());
    }

    fn pr_into(repo: &str, number: u64, head: &str, base: &str) -> Item {
        let mut i = item(repo, number, number as u32);
        i.head = head.into();
        i.base = base.into();
        i
    }

    fn merge_app(prs: Vec<Item>, cfg: Config) -> App {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(cfg, tx, Arc::new(Notify::new()));
        app.demo = true;
        app.update(Msg::List(Ok(lists_snapshot(prs))));
        app
    }

    #[tokio::test]
    async fn merging_into_the_default_branch_is_always_allowed() {
        let mut develop = pr_into("a", 3, "f3", "develop");
        develop.default_branch = "develop".into();
        let app = merge_app(
            vec![
                pr_into("a", 1, "f1", "main"),
                pr_into("a", 2, "f2", "master"),
                develop.clone(),
            ],
            Config::default(),
        );
        for pr in &app.prs {
            assert_eq!(app.merge_block_reason(pr), None, "{}", pr.base);
        }
    }

    #[tokio::test]
    async fn a_stack_may_merge_into_its_open_parent_but_not_into_a_merged_one() {
        let parent = pr_into("a", 1, "parent-branch", "main");
        let child = pr_into("a", 2, "child-branch", "parent-branch");
        let mut app = merge_app(vec![parent, child.clone()], Config::default());
        assert_eq!(app.merge_block_reason(&child), None, "parent PR is open");

        // the parent merges (locally known): its branch has no open PR left
        let pid = app.prs.iter().find(|p| p.number == 1).unwrap().id.clone();
        app.prs.iter_mut().find(|p| p.id == pid).unwrap().gone = Some("MERGED".into());
        let reason = app.merge_block_reason(&child).unwrap();
        assert!(
            reason.contains("`parent-branch`") && reason.contains("orphaned"),
            "{reason}"
        );

        // or it vanished from the list entirely
        app.prs.retain(|p| p.number != 1);
        assert!(app.merge_block_reason(&child).is_some());
    }

    #[tokio::test]
    async fn only_an_open_pr_in_the_same_repo_counts_as_the_parent() {
        let other_repo_parent = pr_into("other", 1, "shared-name", "main");
        let child = pr_into("a", 2, "child", "shared-name");
        let app = merge_app(vec![other_repo_parent, child.clone()], Config::default());
        assert!(app.merge_block_reason(&child).is_some());

        let itself = pr_into("a", 5, "loop", "loop");
        let app = merge_app(vec![itself.clone()], Config::default());
        assert!(
            app.merge_block_reason(&itself).is_some(),
            "a PR is not its own parent"
        );
    }

    #[tokio::test]
    async fn long_lived_branches_can_be_allowed_by_config() {
        let release = pr_into("a", 1, "hotfix", "release/1.2");
        let cfg = Config {
            allow_merge_into: vec!["release/*".into()],
            ..Config::default()
        };
        let app = merge_app(vec![release.clone()], cfg);
        assert_eq!(app.merge_block_reason(&release), None);
        let strict = merge_app(vec![release.clone()], Config::default());
        assert!(strict.merge_block_reason(&release).is_some());
    }

    #[tokio::test]
    async fn issues_and_unknown_bases_are_not_blocked() {
        let mut issue = pr_into("a", 1, "", "");
        issue.kind = gh::Kind::Issue;
        let mut app = merge_app(vec![], Config::default());
        assert_eq!(app.merge_block_reason(&issue), None);
        let unknown = pr_into("a", 2, "x", "");
        app.prs.push(unknown.clone());
        assert_eq!(app.merge_block_reason(&unknown), None);
    }

    #[tokio::test]
    async fn the_merge_key_refuses_a_blocked_pr_and_confirms_an_allowed_one() {
        let mut app = merge_app(
            vec![pr_into("a", 1, "orphan-risk", "dead-branch")],
            Config::default(),
        );
        press(&mut app, KeyCode::Char('m'));
        assert!(
            matches!(app.mode, Mode::Normal),
            "no confirmation is offered"
        );
        assert!(app.status.as_ref().is_some_and(|s| s.error
            && s.text.contains("`dead-branch`")
            && s.text.contains("retarget")));

        let mut app = merge_app(vec![pr_into("a", 1, "ok", "main")], Config::default());
        press(&mut app, KeyCode::Char('m'));
        assert!(matches!(app.mode, Mode::Confirm(Op::Merge(_))));
    }

    #[tokio::test]
    async fn other_actions_are_not_blocked_on_such_a_pr() {
        let mut app = merge_app(
            vec![pr_into("a", 1, "orphan-risk", "dead-branch")],
            Config::default(),
        );
        for (key, expect_confirm) in [('a', true), ('x', true), ('w', true)] {
            press(&mut app, KeyCode::Char(key));
            assert_eq!(
                matches!(app.mode, Mode::Confirm(_)),
                expect_confirm,
                "{key}"
            );
            press(&mut app, KeyCode::Char('n'));
        }
    }

    #[tokio::test]
    async fn the_draft_toggle_takes_effect_before_any_refresh_and_flips_back() {
        let mut app = merge_app(vec![pr_into("a", 1, "f", "main")], Config::default());
        let id = app.selected.clone().unwrap();
        assert!(!app.selected_item().unwrap().draft);

        press(&mut app, KeyCode::Char('w'));
        assert!(matches!(app.mode, Mode::Confirm(Op::Draft)));
        press(&mut app, KeyCode::Char('n'));

        let done = |draft| Acted {
            repo_full: "o/a".into(),
            item_id: id.clone(),
            ends_as: None,
            draft: Some(draft),
        };
        app.update(Msg::ActionDone(done(true), Ok("done".into())));
        assert!(
            app.selected_item().unwrap().draft,
            "now a draft, with no refresh yet"
        );
        press(&mut app, KeyCode::Char('w'));
        assert!(
            matches!(app.mode, Mode::Confirm(Op::Ready)),
            "next toggle is back to ready"
        );
        press(&mut app, KeyCode::Char('n'));

        app.update(Msg::ActionDone(done(false), Ok("done".into())));
        assert!(!app.selected_item().unwrap().draft);
        press(&mut app, KeyCode::Char('w'));
        assert!(matches!(app.mode, Mode::Confirm(Op::Draft)));
    }

    #[tokio::test]
    async fn other_actions_leave_the_draft_flag_alone() {
        let mut app = merge_app(vec![pr_into("a", 1, "f", "main")], Config::default());
        let id = app.selected.clone().unwrap();
        app.prs[0].draft = true;
        app.update(Msg::ActionDone(
            Acted {
                repo_full: "o/a".into(),
                item_id: id,
                ends_as: None,
                draft: None,
            },
            Ok("done".into()),
        ));
        assert!(app.selected_item().unwrap().draft);
    }

    #[tokio::test]
    async fn e_renames_the_selected_agent_and_an_empty_name_resets_it() {
        let mut app = app_with_agents();
        app.set_pane(Pane::Agents);
        let id = app.selected_agent().unwrap().id.clone();
        let original = app.selected_agent().unwrap().headline();
        press(&mut app, KeyCode::Char('e'));
        assert!(matches!(app.mode, Mode::Rename(_)));
        for c in "Fix login".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.selected_agent().unwrap().headline(), "Fix login");
        assert_eq!(app.renames.get(&id).map(String::as_str), Some("Fix login"));
        press(&mut app, KeyCode::Char('e'));
        while !app.input.is_empty() {
            press(&mut app, KeyCode::Backspace);
        }
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.selected_agent().unwrap().headline(), original);
    }

    #[tokio::test]
    async fn a_typed_name_beats_a_generated_one_which_beats_the_original() {
        use crate::judgments::Outcome;
        let mut app = app_with_agents();
        let id = app.agents[0].id.clone();
        let original = app.agents[0].headline();
        let mut j = crate::app::judging::tests_support::judging();
        j.store.put(
            &crate::app::titles::title_key(&id),
            "h",
            Outcome::Text("\"Generated title.\"".into()),
        );
        app.judging = Some(j);
        app.apply_titles();
        assert_eq!(app.agents[0].headline(), "Generated title");
        app.renames.insert(id, "Mine".into());
        app.apply_titles();
        assert_eq!(app.agents[0].headline(), "Mine");
        app.renames.clear();
        app.judging = None;
        app.apply_titles();
        assert_eq!(app.agents[0].headline(), original);
    }

    fn triaged(id: &str, stage: &str, priority: u8, days: i64) -> Item {
        let mut i = linear_item(id, "", &[]);
        i.id = id.into();
        i.mine = false;
        i.triage = crate::triage::Triage {
            state: stage.into(),
            stage: stage.into(),
            priority,
            assignee: String::new(),
        };
        i.updated_at = chrono::Utc::now() - chrono::Duration::days(days);
        i
    }

    fn issue_ids(app: &App) -> Vec<String> {
        app.visible_of(Tab::Issues)
            .iter()
            .map(|i| i.id.clone())
            .collect()
    }

    #[tokio::test]
    async fn the_attention_view_orders_by_need_and_hides_stale_issues_until_searched() {
        let mut app = loaded_app();
        app.issues = vec![
            triaged("old", "backlog", 0, 90),
            triaged("backlog", "backlog", 0, 3),
            triaged("urgent", "started", 1, 0),
        ];
        assert_eq!(issue_ids(&app), ["urgent", "backlog"]);
        assert_eq!(app.stale_hidden(), 1);
        app.filters[0] = "is:stale".into();
        assert_eq!(issue_ids(&app), ["old"], "searching reaches stale issues");
        app.filters[0] = String::new();
        press(&mut app, KeyCode::Char('v'));
        assert_eq!(app.issue_view, crate::triage::View::Team);
        assert_eq!(issue_ids(&app).len(), 3, "other views show everything");
        assert_eq!(app.stale_hidden(), 0);
    }

    #[tokio::test]
    async fn the_state_and_priority_views_group_in_workflow_order() {
        let mut app = loaded_app();
        app.issues = vec![
            triaged("b", "backlog", 4, 1),
            triaged("s", "started", 2, 1),
            triaged("t", "unstarted", 1, 1),
        ];
        app.issue_view = crate::triage::View::State;
        assert_eq!(issue_ids(&app), ["s", "t", "b"]);
        let labels: Vec<String> = issue_ids(&app)
            .iter()
            .map(|id| app.group_info(Tab::Issues, app.item_by_id(id).unwrap()).1)
            .collect();
        assert_eq!(labels, ["In progress", "Todo", "Backlog"]);
        app.issue_view = crate::triage::View::Priority;
        assert_eq!(issue_ids(&app), ["t", "s", "b"]);
    }

    #[tokio::test]
    async fn search_terms_narrow_the_issues_and_bad_terms_are_named() {
        let mut app = loaded_app();
        app.issues = vec![triaged("a", "started", 1, 1), triaged("b", "started", 3, 1)];
        app.filters[0] = "priority:urgent".into();
        assert_eq!(issue_ids(&app), ["a"]);
        app.filters[0] = "priority:huge".into();
        assert_eq!(app.filter_problems(Tab::Issues), ["priority:huge"]);
    }

    #[tokio::test]
    async fn an_issue_with_an_agent_waiting_on_it_is_linked_and_never_stale() {
        let mut app = loaded_app();
        app.issues = vec![triaged("old", "backlog", 0, 90)];
        let mut a = agent_on("w", "old", State::NeedsInput, 1);
        a.origin.is_pr = false;
        app.agents.push(a);
        app.recompute_linked();
        assert_eq!(issue_ids(&app), ["old"]);
        app.filters[0] = "is:linked".into();
        assert_eq!(issue_ids(&app), ["old"]);
    }

    #[tokio::test]
    async fn an_inferred_link_shows_in_both_directions_but_never_makes_a_session_ready() {
        let mut app = loaded_app();
        let mut a = agent_on("guess", "unlisted", State::Done, 5);
        a.origin.url = "https://github.com/o/none/pull/9".into();
        app.agents.push(a);
        app.inferred.insert(
            "guess".into(),
            inference::Inferred {
                item_id: "a1".into(),
                p: 0.82,
            },
        );
        let a = app.agents.iter().find(|a| a.id == "guess").unwrap().clone();
        let l = app.links_of_agent(&a);
        assert_eq!(l.prs, ["a1"]);
        assert_eq!(l.inferred, [("a1".to_string(), 82)]);
        let pr = app.item_by_id("a1").unwrap().clone();
        let back = app.links_of_pr(&pr);
        assert_eq!(back.agents, ["guess"]);
        assert_eq!(back.inferred, [("guess".to_string(), 82)]);
        assert!(
            app.certain_links_of_agent(&a).prs.is_empty(),
            "a guess is not a certain link"
        );
        assert!(
            app.agent_primary_item(&a).is_none(),
            "actions need certainty"
        );
        assert!(app.agent_badge(&pr).is_none());
        let groups: Vec<_> = app.agent_groups().iter().map(|(g, _)| *g).collect();
        assert_eq!(groups, [crate::agents::Group::Done], "not Ready");
    }

    #[tokio::test]
    async fn z_on_a_session_with_no_match_says_so() {
        let mut app = loaded_app();
        let a = agent_on("alone", "unlisted", State::Done, 5);
        app.agents.push(a);
        app.select_agent("alone".into());
        press(&mut app, KeyCode::Char('z'));
        let s = app.status.as_ref().unwrap();
        assert!(s.text.contains("no open PR or issue matched"), "{}", s.text);
    }

    #[tokio::test]
    async fn kind_searches_use_the_judged_facet() {
        let mut app = loaded_app();
        app.issues = vec![triaged("a", "started", 0, 1), triaged("b", "started", 0, 1)];
        app.facets.insert("a".into(), "bug");
        app.filters[0] = "kind:bug".into();
        assert_eq!(issue_ids(&app), ["a"]);
        app.filters[0] = "-kind:bug".into();
        assert_eq!(issue_ids(&app), ["b"]);
    }

    #[tokio::test]
    async fn old_backlog_issues_are_hidden_even_when_assigned_to_you() {
        let mut app = loaded_app();
        let mut old = triaged("old", "backlog", 0, 90);
        old.mine = true;
        let mut live = triaged("live", "started", 0, 1);
        live.mine = true;
        app.issues = vec![old, live];
        assert_eq!(issue_ids(&app), ["live"]);
        assert_eq!(app.stale_hidden(), 1);
    }

    #[tokio::test]
    async fn minus_folds_the_selected_group_and_equals_opens_them_all() {
        let mut app = loaded_app();
        app.issues = vec![
            triaged("urgent", "started", 1, 0),
            triaged("also", "started", 1, 0),
            triaged("later", "backlog", 4, 3),
        ];
        app.issue_view = crate::triage::View::State;
        app.set_pane(Pane::Issues);
        app.jump_to(Pane::Issues, "urgent");
        press(&mut app, KeyCode::Char('-'));
        assert_eq!(
            issue_ids(&app),
            ["later"],
            "the In progress group is folded shut"
        );
        assert_eq!(
            app.sel_issue.as_deref(),
            Some("later"),
            "selection moves out of it"
        );
        let rows = app.rows_incl_folded(Tab::Issues);
        assert_eq!(rows.len(), 3, "its header can still be drawn");
        press(&mut app, KeyCode::Char('='));
        assert_eq!(issue_ids(&app).len(), 3);
    }

    fn select_agent_row(app: &mut App, id: &str) {
        app.set_pane(Pane::Agents);
        app.agent_sel = Some(id.into());
        app.on_subject_changed();
    }

    #[tokio::test]
    async fn star_pins_an_agent_to_the_top_and_again_unpins_it() {
        let mut app = app_with_agents();
        select_agent_row(&mut app, "d3");
        press(&mut app, KeyCode::Char('*'));
        let groups = app.agent_groups();
        assert_eq!(groups[0].0, crate::agents::Group::Pinned);
        assert_eq!(app.agents[groups[0].1[0]].id, "d3");
        assert_eq!(
            app.agent_sel.as_deref(),
            Some("d3"),
            "selection follows the row"
        );
        press(&mut app, KeyCode::Char('*'));
        assert_ne!(app.agent_groups()[0].0, crate::agents::Group::Pinned);
    }

    #[tokio::test]
    async fn d_marks_an_agent_done_until_it_has_new_activity() {
        let mut app = app_with_agents();
        assert_eq!(app.attention_count(), 1);
        select_agent_row(&mut app, "n1");
        press(&mut app, KeyCode::Char('d'));
        assert_eq!(app.attention_count(), 0, "no longer waiting on you");
        let g = app
            .agent_groups()
            .into_iter()
            .find(|(_, v)| v.iter().any(|i| app.agents[*i].id == "n1"))
            .unwrap()
            .0;
        assert_eq!(g, crate::agents::Group::Done);
        assert_ne!(app.agent_sel.as_deref(), Some("n1"), "selection moves on");
        app.agents
            .iter_mut()
            .find(|a| a.id == "n1")
            .unwrap()
            .started_at += 4_000_000_000;
        app.apply_marks();
        assert!(app
            .agents
            .iter()
            .find(|a| a.id == "n1")
            .unwrap()
            .needs_attention());
        select_agent_row(&mut app, "n1");
    }

    #[tokio::test]
    async fn d_again_clears_the_mark_and_a_running_agent_cannot_be_marked() {
        let mut app = app_with_agents();
        select_agent_row(&mut app, "n1");
        press(&mut app, KeyCode::Char('d'));
        select_agent_row(&mut app, "n1");
        press(&mut app, KeyCode::Char('d'));
        assert_eq!(app.attention_count(), 1);
        select_agent_row(&mut app, "r2");
        press(&mut app, KeyCode::Char('d'));
        assert!(
            app.status.as_ref().is_some_and(|s| s.error),
            "{:?}",
            app.status.as_ref().map(|s| &s.text)
        );
        assert!(
            !app.agents
                .iter()
                .find(|a| a.id == "r2")
                .unwrap()
                .marked_done
        );
    }

    #[tokio::test]
    async fn p_still_finds_a_pinned_agent_that_needs_input() {
        let mut app = app_with_agents();
        select_agent_row(&mut app, "n1");
        press(&mut app, KeyCode::Char('*'));
        select_agent_row(&mut app, "d3");
        press(&mut app, KeyCode::Char('p'));
        assert_eq!(app.agent_sel.as_deref(), Some("n1"));
    }
}
