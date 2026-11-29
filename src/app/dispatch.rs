//! Agents inside the app: the inbox, cross-navigation with PRs and issues, and dispatch.

use super::{App, Mode, Msg, Pane, CLAUDE_REFRESH_AT};
use crate::agents::{self, Agent, Group, Origin, State};
use crate::gh::{Item, Kind};
use crate::runner;
use crate::textarea::TextArea;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Position;
use ratatui::style::Color;
use std::time::Duration;

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Target {
    New,
    /// A message to the agent with this id.
    Message(String),
}

/// The prompt editor: a multi-line text area and the backends to run it on.
pub struct Compose {
    pub area: TextArea,
    pub target: Target,
    pub title: String,
    pub backends: Vec<String>,
    pub chosen: Vec<bool>,
    /// What is being replied to: who said it and the text, shown above the editor.
    pub quote: Option<(String, String)>,
}

impl Compose {
    pub fn chosen_names(&self) -> Vec<String> {
        self.backends
            .iter()
            .zip(&self.chosen)
            .filter(|(_, c)| **c)
            .map(|(b, _)| b.clone())
            .collect()
    }

    /// Steps through each backend alone, then all of them together.
    pub fn cycle(&mut self, forward: bool) {
        let n = self.backends.len();
        if n == 0 {
            return;
        }
        let on = self.chosen.iter().filter(|c| **c).count();
        let pos = match (on, self.chosen.iter().position(|c| *c)) {
            (1, Some(i)) => i,
            _ => n,
        };
        let next = if forward {
            (pos + 1) % (n + 1)
        } else {
            (pos + n) % (n + 1)
        };
        for (i, c) in self.chosen.iter_mut().enumerate() {
            *c = next == n || i == next;
        }
    }
}

impl App {
    pub fn item_by_id(&self, id: &str) -> Option<&Item> {
        self.prs
            .iter()
            .chain(self.issues.iter())
            .find(|i| i.id == id)
    }

    /// Whether the agent started from, opened, or is working on the branch of this PR, or started
    /// from this issue or from a PR that closes it.
    pub fn agent_matches(&self, a: &Agent, item: &Item) -> bool {
        match item.kind {
            Kind::Issue => {
                a.origin.item_id == item.id
                    || a.refs.contains(&item.key())
                    || self.prs.iter().any(|p| {
                        p.gone.is_none() && self.pr_closes(p, item) && self.agent_matches(a, p)
                    })
            }
            Kind::Pr => {
                a.touches(&item.id, &item.url)
                    || a.refs.contains(&item.key())
                    || (a.external
                        && !a.origin.repo_full.is_empty()
                        && a.origin.repo_full == item.repo_full
                        && !item.head.is_empty()
                        && a.branch.as_deref() == Some(item.head.as_str()))
                    || (!a.origin.is_pr
                        && !a.origin.item_id.is_empty()
                        && self
                            .item_by_id(&a.origin.item_id)
                            .is_some_and(|i| self.pr_closes(item, i)))
            }
        }
    }

    /// The PR (else issue) an agent is about, for actions taken from the agents column.
    pub fn agent_primary_item(&self, a: &Agent) -> Option<&Item> {
        let links = self.certain_links_of_agent(a);
        links
            .prs
            .first()
            .or(links.issues.first())
            .and_then(|id| self.item_by_id(id))
    }

    fn agent_has_open_pr(&self, a: &Agent) -> bool {
        self.prs
            .iter()
            .any(|p| p.gone.is_none() && self.agent_matches(a, p))
    }

    /// Agents that started from, or opened, this item; newest first. Dismissed ones are left out.
    pub fn agents_for(&self, item: &Item) -> Vec<&Agent> {
        let mut v: Vec<&Agent> = self
            .agents
            .iter()
            .filter(|a| !a.archived && self.agent_matches(a, item))
            .collect();
        v.sort_by_key(|a| std::cmp::Reverse(a.started_at));
        v
    }

    /// The row marker for an item with an agent that needs attention or is working.
    pub fn agent_badge(&self, item: &Item) -> Option<(&'static str, Color)> {
        let list = self.agents_for(item);
        if list.iter().any(|a| a.state == State::NeedsInput) {
            Some(("?", Color::Yellow))
        } else if list.iter().any(|a| a.is_running()) {
            Some((self.spinner(), Color::Magenta))
        } else if list.iter().any(|a| a.state == State::Failed) {
            Some(("✗", Color::Red))
        } else {
            None
        }
    }

    /// Indexes into `agents`, grouped by urgency and newest first within a group.
    pub fn agent_groups(&self) -> Vec<(Group, Vec<usize>)> {
        let mut all: Vec<(Group, usize)> = self
            .agents
            .iter()
            .enumerate()
            .filter(|(_, a)| !a.archived && self.agent_passes_filter(a))
            .map(|(i, a)| (a.group(self.agent_has_open_pr(a)), i))
            .collect();
        all.sort_by(|(ga, ia), (gb, ib)| {
            ga.cmp(gb).then_with(|| {
                self.agents[*ib]
                    .activity()
                    .cmp(&self.agents[*ia].activity())
            })
        });
        let mut out: Vec<(Group, Vec<usize>)> = vec![];
        for (g, i) in all {
            match out.last_mut() {
                Some((lg, v)) if *lg == g => v.push(i),
                _ => out.push((g, vec![i])),
            }
        }
        out
    }

    /// Every word of the agents filter appears in the agent's name, report, repo or CLI.
    fn agent_passes_filter(&self, a: &Agent) -> bool {
        if self
            .focus
            .as_ref()
            .is_some_and(|f| !f.agents.contains(&a.id))
        {
            return false;
        }
        if self.agent_filter.is_empty() {
            return true;
        }
        let hay = format!(
            "{} {} {} {} {}",
            a.headline(),
            a.prompt,
            a.report.as_deref().unwrap_or(""),
            a.origin.label(),
            a.backend
        )
        .to_lowercase();
        self.agent_filter
            .to_lowercase()
            .split_whitespace()
            .all(|w| hay.contains(w))
    }

    pub fn visible_agent_ids(&self) -> Vec<String> {
        self.agent_groups()
            .into_iter()
            .flat_map(|(_, v)| v)
            .map(|i| self.agents[i].id.clone())
            .collect()
    }

    pub fn agent_count(&self) -> usize {
        self.agents.iter().filter(|a| !a.archived).count()
    }

    /// Agents that are waiting on you: asking a question, or failed.
    pub fn attention_count(&self) -> usize {
        self.agents
            .iter()
            .filter(|a| !a.archived && a.needs_attention())
            .count()
    }

    pub fn selected_agent(&self) -> Option<&Agent> {
        let id = self.agent_sel.as_ref()?;
        self.agents.iter().find(|a| &a.id == id && !a.archived)
    }

    pub fn ensure_agent_selection(&mut self) {
        let ids = self.visible_agent_ids();
        if !self.agent_sel.as_ref().is_some_and(|s| ids.contains(s)) {
            self.agent_sel = ids.first().cloned();
            self.on_subject_changed();
        }
    }

    pub fn move_agent_selection(&mut self, delta: isize) {
        let ids = self.visible_agent_ids();
        if ids.is_empty() {
            self.agent_sel = None;
            self.on_subject_changed();
            return;
        }
        let cur = self
            .agent_sel
            .as_ref()
            .and_then(|s| ids.iter().position(|i| i == s));
        let next = match cur {
            Some(c) => (c as isize + delta).clamp(0, ids.len() as isize - 1) as usize,
            None => 0,
        };
        self.agent_sel = Some(ids[next].clone());
        self.on_subject_changed();
    }

    pub fn select_agent(&mut self, id: String) {
        self.agent_sel = Some(id);
        self.set_pane(Pane::Agents);
    }

    /// `p`: the next agent that needs input, wrapping around.
    pub fn jump_pending(&mut self) {
        let waiting: Vec<String> = self
            .agent_groups()
            .into_iter()
            .flat_map(|(_, v)| v)
            .filter(|i| self.agents[*i].needs_attention())
            .map(|i| self.agents[i].id.clone())
            .collect();
        if waiting.is_empty() {
            self.set_status("no agent needs input", false);
            return;
        }
        let at = self
            .agent_sel
            .as_ref()
            .and_then(|s| waiting.iter().position(|w| w == s))
            .map_or(0, |p| (p + 1) % waiting.len());
        self.select_agent(waiting[at].clone());
    }

    /// The item a new agent would work on: the selected agent's own item in the agents column,
    /// else the selected PR or issue.
    pub fn dispatch_item(&self) -> Option<Item> {
        if self.pane == Pane::Agents {
            let a = self.selected_agent()?;
            self.item_by_id(&a.origin.item_id)
                .or_else(|| self.agent_primary_item(a))
                .cloned()
        } else {
            self.selected_item()
        }
    }

    /// Backends that can run here: the configured default, any defined in the config, and the
    /// presets whose program is on `PATH`.
    pub fn installed_backends(&self) -> Vec<String> {
        self.cfg
            .backend_names()
            .into_iter()
            .filter(|n| {
                *n == self.cfg.agent
                    || self.cfg.agents.contains_key(n)
                    || self.cfg.is_remote(n)
                    || self
                        .cfg
                        .backend(n)
                        .and_then(|c| c.first().cloned())
                        .is_some_and(|p| runner::on_path(&p))
            })
            .collect()
    }

    /// Opens the prompt editor prefilled with `prefill`; with nothing to prefill it offers the last
    /// cancelled draft. A leading `@name` picks the backend.
    pub fn edit_agent_prompt(&mut self, prefill: String) {
        match self.dispatch_item() {
            None => self.set_status("select a PR or issue first", true),
            Some(i) if i.gone.is_some() => self.set_status("no longer open: nothing to do", true),
            Some(item) => {
                let backends = self.installed_backends();
                let chosen = backends.iter().map(|b| *b == self.cfg.agent).collect();
                let text = if prefill.is_empty() {
                    self.draft.take().unwrap_or_default()
                } else {
                    prefill
                };
                self.mode = Mode::Compose(Box::new(Compose {
                    area: TextArea::with_text(&text),
                    target: Target::New,
                    title: format!("New agent on {}", item.short()),
                    backends,
                    chosen,
                    quote: None,
                }));
            }
        }
    }

    /// Splits `@name rest` into the backend and the task; no prefix means the default backend.
    pub fn split_backend(&self, input: &str) -> (String, String) {
        let t = input.trim();
        match t.strip_prefix('@') {
            Some(rest) => {
                let (name, task) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                (name.to_string(), task.trim().to_string())
            }
            None => (self.cfg.agent.clone(), t.to_string()),
        }
    }

    /// Starts one run per backend on the same item and task; returns how many started.
    pub fn start_agents(&mut self, task: String, backends: Vec<String>) -> usize {
        if self.demo {
            self.set_status("demo mode: agents are disabled", true);
            return 0;
        }
        let Some(item) = self.dispatch_item() else {
            self.set_status("its PR or issue is no longer listed", true);
            return 0;
        };
        let mut started = 0;
        for backend in backends {
            if self.spawn_agent(item.clone(), backend, task.clone(), task.clone()) {
                started += 1;
            }
        }
        if started > 0 && self.pane != Pane::Agents {
            self.open_detail();
        }
        started
    }

    /// Starts a run. `shown` is what the list displays; `task` is what the agent is asked.
    fn spawn_agent(&mut self, item: Item, backend: String, shown: String, task: String) -> bool {
        let Some(template) = self.cfg.backend(&backend) else {
            self.set_status(
                format!(
                    "unknown agent `{backend}`; known: {}",
                    self.cfg.backend_names().join(", ")
                ),
                true,
            );
            return false;
        };
        if item.source == crate::gh::Source::Linear && item.repo_full.is_empty() {
            let team = item.repo.clone();
            self.set_status(
                format!(
                    "no repository is known for {}: attach a pull request to it in Linear, or set linear.team_repos.{team}",
                    item.ident
                ),
                true,
            );
            return false;
        }
        if self.backend_busy(&item.id, &backend) {
            let what = if item.kind == Kind::Pr { "PR" } else { "issue" };
            self.set_status(format!("{backend} is already running on this {what}"), true);
            return false;
        }
        let id = agents::new_id();
        let log = runner::log_path(&item, &id);
        let remote = self.cfg.is_remote(&backend);
        let mut agent = Agent::new(
            id.clone(),
            backend,
            shown,
            Origin::of(&item),
            log.clone(),
            agents::now_secs(),
        );
        agent.transient = remote;
        self.agents.push(agent);
        self.persist(&id);
        let spec = if remote {
            runner::Spec {
                template,
                repo_full: item.repo_full.clone(),
                base_branch: None,
                prompt: runner::build_remote_prompt(&item, &task),
                worktree: std::path::PathBuf::new(),
                use_worktree: false,
                log,
                cwd: Some(std::env::temp_dir()),
                vars: vec![
                    ("repo".into(), item.repo_full.clone()),
                    ("branch".into(), item.head.clone()),
                    ("url".into(), item.url.clone()),
                    ("number".into(), item.number.to_string()),
                ],
            }
        } else {
            let base_branch = match item.kind {
                Kind::Pr => Some(item.head.clone()),
                Kind::Issue => {
                    (!item.default_branch.is_empty()).then(|| item.default_branch.clone())
                }
            };
            runner::Spec {
                template,
                repo_full: item.repo_full.clone(),
                base_branch,
                prompt: runner::build_prompt(&item, &task, self.cfg.claude_worktree),
                worktree: runner::worktree_dir(&id),
                use_worktree: self.cfg.claude_worktree,
                log,
                cwd: None,
                vars: vec![],
            }
        };
        self.launch(id, spec);
        true
    }

    /// Runs the spec in the background and reports back with the agent's id.
    fn launch(&mut self, id: String, spec: runner::Spec) {
        let (tx, cfg) = (self.tx.clone(), self.cfg.clone());
        tokio::spawn(async move {
            let (pid_tx, pid_id) = (tx.clone(), id.clone());
            let r = runner::run(cfg, spec, move |pid| {
                let _ = pid_tx.send(Msg::AgentStarted(pid_id, pid));
            })
            .await
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::AgentDone(id, r));
        });
    }

    /// A run of this backend started from pane is working on the item.
    fn backend_busy(&self, item_id: &str, backend: &str) -> bool {
        self.agents
            .iter()
            .any(|a| a.is_running() && a.origin.item_id == item_id && a.backend == backend)
    }

    fn persist(&mut self, id: &str) {
        if !self.persist_agents || self.agents.iter().any(|a| a.id == id && a.external) {
            return;
        }
        let Some(a) = self.agents.iter().find(|a| a.id == id) else {
            return;
        };
        if let Err(e) = agents::save(a) {
            self.set_status(format!("couldn't save the agent record: {e}"), true);
        }
    }

    pub fn on_agent_started(&mut self, id: String, pid: u32) {
        if let Some(a) = self.agents.iter_mut().find(|a| a.id == id) {
            a.pid = Some(pid);
        }
        self.persist(&id);
    }

    pub fn on_agent_done(&mut self, id: String, result: Result<runner::Outcome, String>) {
        let now = agents::now_secs();
        let Some(a) = self.agents.iter_mut().find(|a| a.id == id) else {
            return;
        };
        let ran = result.is_ok();
        match result {
            Ok(out) => a.finish(Some(out.code), out.kept_worktree, now),
            Err(e) => a.fail(e, now),
        }
        self.after_agent_ended(&id, ran);
    }

    /// A run that outlived pane has ended; its exit status is unknown.
    pub fn on_agent_gone(&mut self, id: String) {
        let now = agents::now_secs();
        let Some(a) = self.agents.iter_mut().find(|a| a.id == id) else {
            return;
        };
        let kept = runner::worktree_dir(&a.id)
            .exists()
            .then(|| runner::worktree_dir(&a.id));
        a.finish(None, kept, now);
        self.after_agent_ended(&id, true);
    }

    fn after_agent_ended(&mut self, id: &str, ran: bool) {
        if let Some(a) = self.agents.iter_mut().find(|a| a.id == id) {
            if a.transient && a.state == State::Done {
                a.archived = true;
                let backend = a.backend.clone();
                self.set_status(
                    format!("sent to {backend}: it will show up in the list shortly"),
                    false,
                );
                self.persist(id);
                self.sessions_refresh.notify_one();
                return;
            }
        }
        let Some(a) = self.agents.iter().find(|a| a.id == id) else {
            return;
        };
        let what = a.origin.label();
        let head = crate::ui::truncate(&a.headline(), 110);
        let (item_id, repo_full) = (a.origin.item_id.clone(), a.origin.repo_full.clone());
        let (text, error) = match a.state {
            State::NeedsInput => (
                format!("{} needs input on {what}: {head}", a.backend),
                false,
            ),
            State::Failed => (format!("{} failed on {what}: {head}", a.backend), true),
            _ => (format!("{} done on {what}: {head}", a.backend), false),
        };
        self.set_status(text, error);
        self.persist(id);
        // Even a failed or partial run may have pushed, and a push restarts CI: show the new
        // checks soon instead of the old, passing ones. It may also have opened a PR.
        if ran && !repo_full.is_empty() {
            self.mark_stale(Some(&item_id));
            if self.selected.as_deref() == Some(item_id.as_str()) {
                self.ensure_detail();
            }
            self.schedule_refreshes(repo_full, item_id, CLAUDE_REFRESH_AT);
        }
    }

    fn dismissed_file() -> std::path::PathBuf {
        runner::state_dir().join("dismissed.txt")
    }

    /// Remembers that an imported session was dismissed, since it has no record of its own.
    fn dismiss_external(&mut self, id: &str) {
        self.dismissed.insert(id.to_string());
        if !self.persist_agents {
            return;
        }
        use std::io::Write;
        let file = Self::dismissed_file();
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)
        {
            let _ = writeln!(f, "{id}");
        }
    }

    /// Replaces the imported sessions with a fresh read of the CLIs' stores.
    pub fn on_sessions(&mut self, mut list: Vec<Agent>, errors: Vec<String>) {
        for a in &mut list {
            a.archived = self.dismissed.contains(&a.id);
        }
        self.agents.retain(|a| !a.external);
        self.agents.extend(list);
        if self.agent_sel.is_some() && self.selected_agent().is_none() {
            self.agent_sel = None;
        }
        match errors.first() {
            Some(e) if self.import_error.as_ref() != Some(e) => {
                self.set_status(e.clone(), true);
                self.import_error = Some(e.clone());
            }
            Some(_) => {}
            None => self.import_error = None,
        }
        self.apply_marks();
        self.refresh_titles();
        self.ensure_thread();
    }

    /// Loads the saved agents and re-attaches to runs that were still going when pane last quit.
    pub fn load_agents(&mut self) {
        self.persist_agents = true;
        self.dismissed = std::fs::read_to_string(Self::dismissed_file())
            .map(|t| t.lines().map(str::to_string).collect())
            .unwrap_or_default();
        self.attach(agents::load_all());
    }

    /// Watches the runs whose process is alive and finalizes the rest from their logs.
    pub fn attach(&mut self, mut loaded: Vec<Agent>) {
        let now = agents::now_secs();
        for a in loaded.iter_mut().filter(|a| a.is_running()) {
            if let Some(pid) = a.pid.filter(|p| agents::pid_alive(*p)) {
                let (tx, id) = (self.tx.clone(), a.id.clone());
                tokio::spawn(async move {
                    while agents::pid_alive(pid) {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                    let _ = tx.send(Msg::AgentGone(id));
                });
            } else {
                let wt = runner::worktree_dir(&a.id);
                a.finish(None, wt.exists().then_some(wt), now);
                if self.persist_agents {
                    let _ = agents::save(a);
                }
            }
        }
        self.agents = loaded;
    }

    /// The agent that best answers "who is on this?": one waiting on you, else the latest that
    /// is not running, else a running one.
    fn best_agent_for(&self, item: &Item) -> Option<String> {
        let list = self.agents_for(item);
        list.iter()
            .find(|a| a.state == State::NeedsInput)
            .or_else(|| list.iter().find(|a| !a.is_running()))
            .or_else(|| list.first())
            .map(|a| a.id.clone())
    }

    /// `Enter`: talk to the selected agent. On a PR or issue that is its agent, or, with none,
    /// a new agent for the item.
    pub fn talk(&mut self) {
        if self.subject_pane() == Pane::Agents {
            self.message_agent(self.agent_sel.clone());
            return;
        }
        let Some(item) = self.selected_item() else {
            return;
        };
        match self.best_agent_for(&item) {
            Some(id) => self.message_agent(Some(id)),
            None => self.edit_agent_prompt(String::new()),
        }
    }

    /// `s`: message the agent here; never starts a new one.
    pub fn message_only(&mut self) {
        let id = if self.subject_pane() == Pane::Agents {
            self.agent_sel.clone()
        } else {
            self.selected_item().and_then(|i| self.best_agent_for(&i))
        };
        if id.is_none() {
            self.set_status("no agent here: press n to start one", true);
            return;
        }
        self.message_agent(id);
    }

    /// Why this agent cannot be messaged right now, or `None` when it can.
    pub fn message_block(&self, a: &Agent) -> Option<String> {
        if a.is_running() {
            return Some(format!(
                "{} is still working: you can reply when it finishes",
                a.backend
            ));
        }
        if !a.external {
            return None;
        }
        let resumable = a.session.is_some() && self.cfg.resume_command(&a.backend).is_some();
        if resumable || self.cfg.is_remote(&a.backend) {
            return None;
        }
        let b = &a.backend;
        Some(if a.session.is_none() {
            "that session has no id to message it by".to_string()
        } else {
            format!("pane cannot message {b} sessions: add `resume = [...]` to [agents.{b}]")
        })
    }

    fn message_agent(&mut self, id: Option<String>) {
        let Some(a) = id.and_then(|id| self.agents.iter().find(|a| a.id == id)) else {
            self.set_status("select an agent first", true);
            return;
        };
        if let Some(why) = self.message_block(a) {
            self.set_status(why, true);
            return;
        }
        let quote = self
            .agent_turns(a)
            .iter()
            .rev()
            .find(|t| t.role != "user")
            .map(|t| (a.backend.clone(), t.text.clone()));
        let verb = if a.state == State::NeedsInput {
            "Answer"
        } else {
            "Message"
        };
        let what = if a.origin.label().is_empty() {
            crate::ui::truncate(&a.prompt, 40)
        } else {
            a.origin.label()
        };
        self.mode = Mode::Compose(Box::new(Compose {
            area: TextArea::default(),
            target: Target::Message(a.id.clone()),
            title: format!("{verb} {} · {what}", a.backend),
            backends: vec![a.backend.clone()],
            chosen: vec![true],
            quote,
        }));
    }

    /// Sends your message to an agent. A run pane started gets a follow-up run that carries its
    /// report and your message; a session started elsewhere is resumed with the message.
    fn send_message(&mut self, id: String, text: String) {
        if self.demo {
            self.set_status("demo mode: agents are disabled", true);
            return;
        }
        let Some(old) = self.agents.iter().find(|a| a.id == id).cloned() else {
            return;
        };
        if old.external {
            if old.session.is_some() && self.cfg.resume_command(&old.backend).is_some() {
                self.resume_external(&old, text);
            } else {
                self.follow_up_remote(&old, text);
            }
            return;
        }
        let Some(item) = self.item_by_id(&old.origin.item_id).cloned() else {
            self.set_status("its PR or issue is no longer listed", true);
            return;
        };
        let task = format!(
            "You were asked: {}\n\nYour last report was:\n{}\n\nThe user's message: {text}\n\nContinue the task.",
            old.prompt,
            old.summary.as_deref().unwrap_or("(none)")
        );
        if self.spawn_agent(item, old.backend.clone(), format!("↩ {text}"), task) {
            if let Some(o) = self.agents.iter_mut().find(|a| a.id == id) {
                o.archived = true;
            }
            self.persist(&id);
            self.ensure_agent_selection();
        }
    }

    /// Messages a run on a source that cannot resume it by submitting a follow-up run that carries
    /// the earlier task, its last report and the message.
    fn follow_up_remote(&mut self, old: &Agent, text: String) {
        let Some(template) = self.cfg.backend(&old.backend) else {
            self.set_status("pane cannot message that session", true);
            return;
        };
        let mut prompt = format!("Continue earlier work.\n\nEarlier task: {}\n", old.prompt);
        if let Some(report) = &old.summary {
            prompt.push_str(&format!("\nIts last report:\n{report}\n"));
        } else {
            for t in &old.thread {
                prompt.push_str(&format!("\n{}: {}\n", t.role, t.text));
            }
        }
        prompt.push_str(&format!("\nMy message: {text}"));
        let id = agents::new_id();
        let log = runner::log_dir().join(format!("{}-followup-{id}.log", old.backend));
        let mut agent = Agent::new(
            id.clone(),
            old.backend.clone(),
            format!("↩ {text}"),
            old.origin.clone(),
            log.clone(),
            agents::now_secs(),
        );
        agent.transient = true;
        self.agents.push(agent);
        self.persist(&id);
        self.launch(
            id,
            runner::Spec {
                template,
                repo_full: old.origin.repo_full.clone(),
                base_branch: None,
                prompt,
                worktree: std::path::PathBuf::new(),
                use_worktree: false,
                log,
                cwd: Some(std::env::temp_dir()),
                vars: vec![
                    ("repo".into(), old.origin.repo_full.clone()),
                    ("branch".into(), old.branch.clone().unwrap_or_default()),
                    ("url".into(), old.origin.url.clone()),
                    ("number".into(), old.origin.number.to_string()),
                ],
            },
        );
    }

    /// Resumes a session that pane did not start, in its own directory, with `text` as the next
    /// message. A command that only hands the message over (`--bg`) leaves no run behind.
    fn resume_external(&mut self, old: &Agent, text: String) {
        let (Some(session), Some(template)) =
            (old.session.clone(), self.cfg.resume_command(&old.backend))
        else {
            self.set_status("pane cannot message that session", true);
            return;
        };
        let cwd = match old.cwd.clone().filter(|d| !d.as_os_str().is_empty()) {
            Some(dir) if dir.is_dir() => dir,
            Some(_) => {
                self.set_status("the session's directory no longer exists", true);
                return;
            }
            None => std::env::temp_dir(),
        };
        let id = agents::new_id();
        let log = runner::log_dir().join(format!("{}-resume-{id}.log", old.backend));
        let mut agent = Agent::new(
            id.clone(),
            old.backend.clone(),
            format!("↩ {text}"),
            old.origin.clone(),
            log.clone(),
            agents::now_secs(),
        );
        agent.transient = template.iter().any(|a| a == "--bg" || a == "--background");
        agent.cwd = Some(cwd.clone());
        self.agents.push(agent);
        self.persist(&id);
        self.launch(
            id,
            runner::Spec {
                template,
                repo_full: String::new(),
                base_branch: None,
                prompt: text,
                worktree: std::path::PathBuf::new(),
                use_worktree: false,
                log,
                cwd: Some(cwd),
                vars: vec![("session".into(), session)],
            },
        );
    }

    /// `x` in the agents column: stop a running agent (after a confirmation) or dismiss a
    /// finished one.
    pub fn end_agent(&mut self) {
        let Some(a) = self.selected_agent() else {
            return;
        };
        if a.is_running() && a.external {
            let backend = a.backend.clone();
            self.set_status(
                format!("pane did not start this session: stop it in {backend}"),
                true,
            );
            return;
        }
        if a.is_running() {
            self.mode = Mode::StopAgent(a.id.clone());
            return;
        }
        let id = a.id.clone();
        if a.external {
            self.dismiss_external(&id);
        }
        let ids = self.visible_agent_ids();
        let pos = ids.iter().position(|i| *i == id).unwrap_or(0);
        if let Some(a) = self.agents.iter_mut().find(|a| a.id == id) {
            a.archived = true;
        }
        self.persist(&id);
        let ids = self.visible_agent_ids();
        self.agent_sel = ids.get(pos.min(ids.len().saturating_sub(1))).cloned();
        self.on_subject_changed();
    }

    pub fn stop_agent(&mut self, id: &str) {
        let Some(a) = self.agents.iter_mut().find(|a| a.id == id) else {
            return;
        };
        match a.pid {
            Some(pid) if a.is_running() => {
                a.stopped = true;
                agents::stop(pid);
                self.persist(id);
                self.set_status("stopping the agent…", false);
            }
            _ => self.set_status("that agent is not running", true),
        }
    }

    pub fn on_key_compose(&mut self, k: KeyEvent) {
        let Mode::Compose(mut c) = std::mem::replace(&mut self.mode, Mode::Normal) else {
            return;
        };
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        let is_new = c.target == Target::New;
        match k.code {
            KeyCode::Esc => {
                if is_new && !c.area.is_blank() {
                    self.draft = Some(c.area.text());
                }
                return;
            }
            KeyCode::Enter if alt || shift => c.area.insert('\n'),
            KeyCode::Enter if c.area.before_cursor() == Some('\\') => {
                c.area.backspace();
                c.area.insert('\n');
            }
            KeyCode::Enter => match self.submit_compose(c) {
                Some(keep) => c = keep,
                None => return,
            },
            KeyCode::Tab if is_new => c.cycle(true),
            KeyCode::BackTab if is_new => c.cycle(false),
            KeyCode::Left if alt || ctrl => c.area.word_left(),
            KeyCode::Right if alt || ctrl => c.area.word_right(),
            KeyCode::Left => c.area.left(),
            KeyCode::Right => c.area.right(),
            KeyCode::Up => c.area.up(),
            KeyCode::Down => c.area.down(),
            KeyCode::Home => c.area.home(),
            KeyCode::End => c.area.end(),
            KeyCode::Backspace if alt => c.area.delete_word(),
            KeyCode::Backspace => c.area.backspace(),
            KeyCode::Delete => c.area.delete(),
            KeyCode::Char('a') if ctrl => c.area.home(),
            KeyCode::Char('e') if ctrl => c.area.end(),
            KeyCode::Char('u') if ctrl => c.area.delete_to_line_start(),
            KeyCode::Char('w') if ctrl => c.area.delete_word(),
            KeyCode::Char('b') if alt => c.area.word_left(),
            KeyCode::Char('f') if alt => c.area.word_right(),
            KeyCode::Char(ch) if !ctrl && !alt => c.area.insert(ch),
            _ => {}
        }
        self.mode = Mode::Compose(c);
    }

    /// Runs the composed prompt. Returns the editor when nothing could start, so the text is kept.
    fn submit_compose(&mut self, c: Box<Compose>) -> Option<Box<Compose>> {
        let text = c.area.text();
        let task = text.trim().to_string();
        if task.is_empty() {
            self.set_status("write a task for the agent", true);
            return Some(c);
        }
        match c.target.clone() {
            Target::New => {
                let (backends, task) = if task.starts_with('@') {
                    let (b, t) = self.split_backend(&task);
                    (vec![b], t)
                } else {
                    (c.chosen_names(), task)
                };
                if backends.is_empty() {
                    self.set_status("choose at least one agent (tab)", true);
                    return Some(c);
                }
                if task.is_empty() {
                    self.set_status("write a task for the agent", true);
                    return Some(c);
                }
                if self.start_agents(task, backends) == 0 {
                    self.draft = Some(text);
                }
                None
            }
            Target::Message(id) => {
                self.send_message(id, task);
                None
            }
        }
    }

    /// Clicking a backend chip in the prompt editor toggles it.
    pub fn on_mouse_compose(&mut self, m: MouseEvent) {
        let MouseEventKind::Down(MouseButton::Left) = m.kind else {
            return;
        };
        let pos = Position {
            x: m.column,
            y: m.row,
        };
        let hit = self
            .compose_chips
            .iter()
            .find(|(r, _)| r.contains(pos))
            .map(|(_, i)| *i);
        if let (Some(i), Mode::Compose(c)) = (hit, &mut self.mode) {
            if c.target == Target::New {
                if let Some(on) = c.chosen.get_mut(i) {
                    *on = !*on;
                }
            }
        }
    }

    pub fn on_key_stop(&mut self, k: KeyEvent) {
        let Mode::StopAgent(id) = std::mem::replace(&mut self.mode, Mode::Normal) else {
            return;
        };
        if matches!(k.code, KeyCode::Char('y') | KeyCode::Char('Y')) {
            self.stop_agent(&id);
        }
    }
}
