//! Agents inside the app: the inbox, cross-navigation with PRs and issues, and dispatch.

use super::{App, Mode, Msg, Tab, CLAUDE_REFRESH_AT};
use crate::agents::{self, Agent, Group, Origin, State};
use crate::gh::{Item, Kind};
use crate::runner;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::style::Color;
use std::time::Duration;

/// What ended a line of text entry.
pub enum Entry {
    Enter(String),
    Cancel,
}

impl App {
    pub fn item_by_id(&self, id: &str) -> Option<&Item> {
        self.prs
            .iter()
            .chain(self.issues.iter())
            .find(|i| i.id == id)
    }

    /// The PR or issue to show for an agent: its own PR, or for an issue run the first PR it
    /// opened, else the issue.
    pub fn agent_item(&self, a: &Agent) -> Option<&Item> {
        if !a.origin.is_pr {
            if let Some(pr) = a
                .prs
                .iter()
                .find_map(|u| self.prs.iter().find(|p| &p.url == u))
            {
                return Some(pr);
            }
        }
        self.item_by_id(&a.origin.item_id)
    }

    /// Agents that started from, or opened, this item; newest first. Dismissed ones are left out.
    pub fn agents_for(&self, item: &Item) -> Vec<&Agent> {
        let mut v: Vec<&Agent> = self
            .agents
            .iter()
            .filter(|a| !a.archived && a.touches(&item.id, &item.url))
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
        let open = |url: &str| self.prs.iter().any(|p| p.url == url && p.gone.is_none());
        let mut all: Vec<(Group, usize)> = self
            .agents
            .iter()
            .enumerate()
            .filter(|(_, a)| !a.archived)
            .map(|(i, a)| (a.group(open), i))
            .collect();
        all.sort_by(|(ga, ia), (gb, ib)| {
            ga.cmp(gb).then_with(|| {
                self.agents[*ib]
                    .started_at
                    .cmp(&self.agents[*ia].started_at)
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
            .filter(|a| !a.archived && matches!(a.state, State::NeedsInput | State::Failed))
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
            self.follow_agent();
        }
    }

    pub fn move_agent_selection(&mut self, delta: isize) {
        let ids = self.visible_agent_ids();
        if ids.is_empty() {
            self.agent_sel = None;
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
        self.follow_agent();
    }

    pub fn select_agent(&mut self, id: String) {
        self.agent_sel = Some(id);
        self.follow_agent();
    }

    /// Moves the PR and issue pane to the selected agent's item, so both always show the same work.
    pub fn follow_agent(&mut self) {
        let Some(item) = self
            .selected_agent()
            .and_then(|a| self.agent_item(a))
            .cloned()
        else {
            return;
        };
        self.tab = match item.kind {
            Kind::Pr => Tab::Prs,
            Kind::Issue => Tab::Issues,
        };
        if self.agents_column {
            self.detail_open = true;
        }
        self.select(Some(item.id));
    }

    /// `g`: from an agent to its PR or issue, from a PR or issue to its agent.
    pub fn go_linked(&mut self) {
        if self.focus_agents {
            self.follow_agent();
            self.focus_agents = false;
            self.open_detail();
            return;
        }
        let Some(item) = self.selected_item() else {
            return;
        };
        let agents = self.agents_for(&item);
        let pick = agents
            .iter()
            .find(|a| a.state == State::NeedsInput)
            .or_else(|| agents.iter().find(|a| a.is_running()))
            .or_else(|| agents.first())
            .map(|a| a.id.clone());
        match pick {
            Some(id) => {
                self.focus_agents = true;
                self.agent_sel = Some(id);
            }
            None => self.set_status(
                "no agent has worked on this yet: press n to start one",
                true,
            ),
        }
    }

    /// `p`: the next agent that needs input, wrapping around.
    pub fn jump_pending(&mut self) {
        let waiting: Vec<String> = self
            .agent_groups()
            .into_iter()
            .filter(|(g, _)| *g == Group::NeedsInput)
            .flat_map(|(_, v)| v)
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
        self.focus_agents = true;
        self.select_agent(waiting[at].clone());
    }

    /// The item a new agent would work on: the selected agent's own item in the agents column,
    /// else the selected PR or issue.
    pub fn dispatch_item(&self) -> Option<Item> {
        if self.focus_agents {
            let a = self.selected_agent()?;
            self.item_by_id(&a.origin.item_id).cloned()
        } else {
            self.selected_item()
        }
    }

    /// Opens the prompt editor prefilled with `prefill`; Enter then runs it. A leading `@name`
    /// picks the backend.
    pub fn edit_agent_prompt(&mut self, prefill: String) {
        match self.dispatch_item() {
            None => self.set_status("select a PR or issue first", true),
            Some(i) if i.gone.is_some() => self.set_status("no longer open: nothing to do", true),
            Some(_) => {
                self.input = prefill;
                self.mode = Mode::Agent;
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

    pub fn start_agent(&mut self, input: String) {
        if self.demo {
            self.set_status("demo mode: agents are disabled", true);
            return;
        }
        let (backend, task) = self.split_backend(&input);
        if task.is_empty() {
            self.set_status("write a task for the agent", true);
            return;
        }
        let Some(item) = self.dispatch_item() else {
            self.set_status("its PR or issue is no longer listed", true);
            return;
        };
        if self.spawn_agent(item, backend, task.clone(), task) && !self.focus_agents {
            self.open_detail();
        }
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
        if self.is_busy(&item.id) {
            let what = if item.kind == Kind::Pr { "PR" } else { "issue" };
            self.set_status(format!("an agent is already running on this {what}"), true);
            return false;
        }
        let id = agents::new_id();
        let log = runner::log_path(&item, &id);
        let agent = Agent::new(
            id.clone(),
            backend,
            shown,
            Origin::of(&item),
            log.clone(),
            agents::now_secs(),
        );
        self.agents.push(agent);
        self.persist(&id);
        let base_branch = match item.kind {
            Kind::Pr => Some(item.head.clone()),
            Kind::Issue => (!item.default_branch.is_empty()).then(|| item.default_branch.clone()),
        };
        let spec = runner::Spec {
            template,
            repo_full: item.repo_full.clone(),
            base_branch,
            prompt: runner::build_prompt(&item, &task, self.cfg.claude_worktree),
            worktree: runner::worktree_dir(&id),
            use_worktree: self.cfg.claude_worktree,
            log,
        };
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
        true
    }

    fn persist(&mut self, id: &str) {
        if !self.persist_agents {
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
        let Some(a) = self.agents.iter().find(|a| a.id == id) else {
            return;
        };
        let what = format!("{}#{}", a.origin.repo, a.origin.number);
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
        if ran {
            self.mark_stale(Some(&item_id));
            if self.selected.as_deref() == Some(item_id.as_str()) {
                self.ensure_detail();
            }
            self.schedule_refreshes(repo_full, item_id, CLAUDE_REFRESH_AT);
        }
    }

    /// Loads the saved agents and re-attaches to runs that were still going when pane last quit.
    pub fn load_agents(&mut self) {
        self.persist_agents = true;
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

    /// `s`: answer an agent that is waiting for input.
    pub fn edit_answer(&mut self) {
        let id = if self.focus_agents {
            self.selected_agent().map(|a| a.id.clone())
        } else {
            self.selected_item().and_then(|i| {
                self.agents_for(&i)
                    .into_iter()
                    .find(|a| a.state == State::NeedsInput)
                    .map(|a| a.id.clone())
            })
        };
        match id.and_then(|id| self.agents.iter().find(|a| a.id == id)) {
            Some(a) if a.state == State::NeedsInput => {
                self.input.clear();
                self.mode = Mode::Answer(a.id.clone());
            }
            _ => self.set_status("no agent here is waiting for input", true),
        }
    }

    /// Starts a new run for the same item that carries the agent's report and your answer, which
    /// works on every backend because it needs no session resume.
    fn answer_agent(&mut self, id: String, answer: String) {
        if self.demo {
            self.set_status("demo mode: agents are disabled", true);
            return;
        }
        let Some(old) = self.agents.iter().find(|a| a.id == id).cloned() else {
            return;
        };
        let Some(item) = self.item_by_id(&old.origin.item_id).cloned() else {
            self.set_status("its PR or issue is no longer listed", true);
            return;
        };
        let task = format!(
            "You were asked: {}\n\nYour last report was:\n{}\n\nThe user's answer to your question: {answer}\n\nContinue the task.",
            old.prompt,
            old.summary.as_deref().unwrap_or("(none)")
        );
        if self.spawn_agent(item, old.backend.clone(), format!("↩ {answer}"), task) {
            if let Some(o) = self.agents.iter_mut().find(|a| a.id == id) {
                o.archived = true;
            }
            self.persist(&id);
            self.ensure_agent_selection();
        }
    }

    /// `x` in the agents column: stop a running agent (after a confirmation) or dismiss a
    /// finished one.
    pub fn end_agent(&mut self) {
        let Some(a) = self.selected_agent() else {
            return;
        };
        if a.is_running() {
            self.mode = Mode::StopAgent(a.id.clone());
            return;
        }
        let id = a.id.clone();
        let ids = self.visible_agent_ids();
        let pos = ids.iter().position(|i| *i == id).unwrap_or(0);
        if let Some(a) = self.agents.iter_mut().find(|a| a.id == id) {
            a.archived = true;
        }
        self.persist(&id);
        let ids = self.visible_agent_ids();
        self.agent_sel = ids.get(pos.min(ids.len().saturating_sub(1))).cloned();
        self.follow_agent();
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

    /// Line editing shared by the prompt and answer modes.
    fn edit_text(&mut self, k: KeyEvent) -> Option<Entry> {
        match k.code {
            KeyCode::Esc => {
                self.input.clear();
                self.mode = Mode::Normal;
                Some(Entry::Cancel)
            }
            KeyCode::Enter => {
                self.mode = Mode::Normal;
                Some(Entry::Enter(std::mem::take(&mut self.input)))
            }
            KeyCode::Backspace => {
                self.input.pop();
                None
            }
            KeyCode::Char(c) => {
                self.input.push(c);
                None
            }
            _ => None,
        }
    }

    pub fn on_key_agent(&mut self, k: KeyEvent) {
        if let Some(Entry::Enter(text)) = self.edit_text(k) {
            self.start_agent(text);
        }
    }

    pub fn on_key_answer(&mut self, k: KeyEvent) {
        let Mode::Answer(id) = std::mem::replace(&mut self.mode, Mode::Normal) else {
            return;
        };
        self.mode = Mode::Answer(id.clone());
        if let Some(Entry::Enter(text)) = self.edit_text(k) {
            if !text.trim().is_empty() {
                self.answer_agent(id, text.trim().to_string());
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
