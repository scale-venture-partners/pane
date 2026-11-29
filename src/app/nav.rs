//! Navigation across the workflow columns (issues, agent sessions, PRs): per-column selection,
//! the links between them, and the go-to search.

use super::{App, Mode, Pane, Tab};
use crate::agents::{Agent, State};
use crate::gh::{Item, Kind};
use crate::triage::{attention, band, is_stale, priority_group, stage_group, Ctx, Query, View};
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::widgets::ListState;
use std::collections::HashSet;

/// Focus order, left to right.
pub const ORDER: [Pane; 4] = [Pane::Issues, Pane::Agents, Pane::Prs, Pane::Detail];

/// Ids of the rows in each column that relate to what is selected, best first.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct Links {
    pub issues: Vec<String>,
    pub agents: Vec<String>,
    pub prs: Vec<String>,
    /// Ids in the lists above that a model matched, with the percent it was sure; the rest are
    /// certain.
    pub inferred: Vec<(String, u8)>,
}

/// The chain a focus shows: one issue, agent or PR and everything linked to it.
#[derive(Debug, Clone, Default)]
pub struct Focus {
    pub issues: Vec<String>,
    pub agents: Vec<String>,
    pub prs: Vec<String>,
    /// What the focus is on, for the header.
    pub label: String,
}

/// Drawing state of one item column.
#[derive(Default)]
pub struct ListPane {
    pub state: ListState,
    pub row_ids: Vec<Option<String>>,
    pub area: Rect,
}

pub fn tab_idx(tab: Tab) -> usize {
    match tab {
        Tab::Issues => 0,
        Tab::Prs => 1,
    }
}

pub fn tab_of(kind: Kind) -> Tab {
    match kind {
        Kind::Issue => Tab::Issues,
        Kind::Pr => Tab::Prs,
    }
}

impl Pane {
    pub fn index(self) -> usize {
        ORDER.iter().position(|p| *p == self).unwrap_or(0)
    }
}

/// A result of the go-to search.
pub struct GotoRow {
    pub pane: Pane,
    pub id: String,
    pub title: String,
    pub note: String,
    pub linked: bool,
}

/// The go-to search: a query and the highlighted result.
#[derive(Default)]
pub struct Goto {
    pub input: String,
    pub sel: usize,
}

impl App {
    pub fn items_of(&self, tab: Tab) -> &[Item] {
        match tab {
            Tab::Prs => &self.prs,
            Tab::Issues => &self.issues,
        }
    }

    pub fn filter_of(&self, tab: Tab) -> &str {
        &self.filters[tab_idx(tab)]
    }

    /// Whether the viewer owns the item: assigned to them in Linear, opened by them on GitHub.
    pub fn is_mine(&self, i: &Item) -> bool {
        match i.source {
            crate::gh::Source::Linear => i.mine,
            crate::gh::Source::Github => self.viewer.as_deref() == Some(i.author.as_str()),
        }
    }

    pub(super) fn ctx_of(&self, i: &Item, now: chrono::DateTime<chrono::Utc>) -> Ctx {
        Ctx {
            now,
            mine: self.is_mine(i),
            linked: self.linked_ids.contains(&i.id),
            waiting: self.waiting_ids.contains(&i.id),
            kind: self.facets.get(&i.id).copied(),
        }
    }

    /// Recomputes which items have a link or an agent waiting on them; call after the lists or
    /// the agents change.
    pub fn recompute_linked(&mut self) {
        let mut linked = HashSet::new();
        let mut waiting = HashSet::new();
        for a in self.agents.iter().filter(|a| !a.archived) {
            let l = self.certain_links_of_agent(a);
            for id in l.issues.iter().chain(&l.prs) {
                linked.insert(id.clone());
                if a.state == crate::agents::State::NeedsInput {
                    waiting.insert(id.clone());
                }
            }
        }
        for pr in self.prs.iter().filter(|p| p.gone.is_none()) {
            for i in self.issues_of_pr(pr) {
                linked.insert(i.id.clone());
                linked.insert(pr.id.clone());
            }
        }
        self.linked_ids = linked;
        self.waiting_ids = waiting;
    }

    /// Terms of the column's filter that were not understood.
    pub fn filter_problems(&self, tab: Tab) -> Vec<String> {
        Query::parse(self.filter_of(tab)).1
    }

    #[cfg(test)]
    pub fn matches(&self, tab: Tab, i: &Item) -> bool {
        let (q, _) = Query::parse(self.filter_of(tab));
        self.matches_with(tab, i, &q, chrono::Utc::now())
    }

    fn matches_with(
        &self,
        tab: Tab,
        i: &Item,
        q: &Query,
        now: chrono::DateTime<chrono::Utc>,
    ) -> bool {
        if self.mine && !self.is_mine(i) {
            return false;
        }
        if let Some(f) = &self.focus {
            let ids = match tab {
                Tab::Issues => &f.issues,
                Tab::Prs => &f.prs,
            };
            if !ids.contains(&i.id) {
                return false;
            }
        }
        let c = self.ctx_of(i, now);
        if self.hides_stale(tab) && is_stale(i, &c) {
            return false;
        }
        q.matches(i, &c, self.viewer.as_deref())
    }

    /// The attention view leaves out stale issues until a search or the focus asks for more.
    fn hides_stale(&self, tab: Tab) -> bool {
        tab == Tab::Issues
            && self.issue_view == View::Attention
            && self.focus.is_none()
            && self.filter_of(tab).trim().is_empty()
    }

    /// How many issues the attention view is leaving out.
    pub fn stale_hidden(&self) -> usize {
        if !self.hides_stale(Tab::Issues) {
            return 0;
        }
        let now = chrono::Utc::now();
        self.issues
            .iter()
            .filter(|i| i.gone.is_none() && (!self.mine || self.is_mine(i)))
            .filter(|i| is_stale(i, &self.ctx_of(i, now)))
            .count()
    }

    /// The header a row sits under, as a key that changes between groups and a label.
    pub fn group_info(&self, tab: Tab, i: &Item) -> (String, String) {
        let team = || {
            let label = if i.source == crate::gh::Source::Linear {
                format!("{} · Linear", i.repo)
            } else {
                i.repo.clone()
            };
            (i.group(), label)
        };
        if tab == Tab::Prs {
            return team();
        }
        let named = |(rank, label): (u8, &str)| (format!("{rank}:{label}"), label.to_string());
        match self.issue_view {
            View::Team => team(),
            View::Attention => named(band(attention(i, &self.ctx_of(i, chrono::Utc::now())))),
            View::State => named(stage_group(i)),
            View::Priority => named(priority_group(i)),
            View::Recent => ("all".into(), "All issues".into()),
        }
    }

    /// Row order for a column: groups in the view's order, most pressing first within each.
    fn ordered(&self, tab: Tab) -> Vec<usize> {
        let items = self.items_of(tab);
        if tab == Tab::Prs || self.issue_view == View::Team {
            return super::group_order(items);
        }
        let now = chrono::Utc::now();
        let mut keyed: Vec<(usize, u8, i32)> = items
            .iter()
            .enumerate()
            .map(|(n, i)| {
                let score = attention(i, &self.ctx_of(i, now));
                let rank = match self.issue_view {
                    View::Attention => band(score).0,
                    View::State => stage_group(i).0,
                    View::Priority => priority_group(i).0,
                    _ => 0,
                };
                (n, rank, score)
            })
            .collect();
        let recent = self.issue_view == View::Recent;
        keyed.sort_by(|a, b| {
            a.1.cmp(&b.1)
                .then_with(|| {
                    if recent {
                        std::cmp::Ordering::Equal
                    } else {
                        b.2.cmp(&a.2)
                    }
                })
                .then_with(|| items[b.0].updated_at.cmp(&items[a.0].updated_at))
        });
        keyed.into_iter().map(|k| k.0).collect()
    }

    /// The list the focus is in, when it is one that has groups.
    fn grouped_tab(&self) -> Option<Tab> {
        match self.subject_pane() {
            Pane::Issues => Some(Tab::Issues),
            Pane::Prs => Some(Tab::Prs),
            _ => None,
        }
    }

    /// Folds the selected row's group shut and moves to the next row outside it.
    pub fn fold_group(&mut self) {
        let Some(tab) = self.grouped_tab() else {
            return;
        };
        let Some(sel) = self.sel_of(tab).cloned() else {
            return;
        };
        let rows: Vec<(String, String)> = self
            .visible_rows_of(tab)
            .iter()
            .map(|(i, _)| (i.id.clone(), self.group_info(tab, i).0))
            .collect();
        let Some(pos) = rows.iter().position(|(id, _)| *id == sel) else {
            return;
        };
        let key = rows[pos].1.clone();
        let next = rows[pos..]
            .iter()
            .chain(rows[..pos].iter().rev())
            .find(|(_, k)| *k != key)
            .map(|(id, _)| id.clone());
        self.folded[tab_idx(tab)].insert(key);
        if let Some(id) = next {
            self.set_sel(tab, Some(id));
        }
        self.ensure_selection();
    }

    /// Opens every folded group of the focused column.
    pub fn unfold_all(&mut self) {
        if let Some(tab) = self.grouped_tab() {
            self.folded[tab_idx(tab)].clear();
            self.ensure_selection();
        }
    }

    /// Moves the issues column to the next view.
    pub fn cycle_view(&mut self) {
        self.issue_view = self.issue_view.next();
        self.folded[tab_idx(Tab::Issues)].clear();
        self.ensure_selection();
        self.save_layout();
        self.set_status(format!("issues: {}", self.issue_view.name()), false);
    }

    /// Visible items of a column in display order, leaving out the groups folded shut.
    pub fn visible_rows_of(&self, tab: Tab) -> Vec<(&Item, String)> {
        let mut rows = self.rows_incl_folded(tab);
        rows.retain(|(i, _)| !self.is_folded(tab, &self.group_info(tab, i).0));
        rows
    }

    pub fn is_folded(&self, tab: Tab, group_key: &str) -> bool {
        self.folded[tab_idx(tab)].contains(group_key)
    }

    /// Every row the filters allow, folded groups included, for drawing their headers.
    /// Stacked PRs are nested under their base PR; a PR whose base PR is hidden by a filter is
    /// shown at the top level.
    pub fn rows_incl_folded(&self, tab: Tab) -> Vec<(&Item, String)> {
        let items = self.items_of(tab);
        let (q, _) = Query::parse(self.filter_of(tab));
        let now = chrono::Utc::now();
        let shown: Vec<&Item> = self
            .ordered(tab)
            .into_iter()
            .map(|i| &items[i])
            .filter(|i| self.matches_with(tab, i, &q, now))
            .collect();
        crate::stack::arrange(&shown)
            .into_iter()
            .map(|p| (shown[p.index], p.prefix))
            .collect()
    }

    pub fn visible_of(&self, tab: Tab) -> Vec<&Item> {
        self.visible_rows_of(tab)
            .into_iter()
            .map(|(i, _)| i)
            .collect()
    }

    pub fn sel_of(&self, tab: Tab) -> Option<&String> {
        match tab {
            Tab::Issues => self.sel_issue.as_ref(),
            Tab::Prs => self.sel_pr.as_ref(),
        }
    }

    fn set_sel(&mut self, tab: Tab, id: Option<String>) {
        match tab {
            Tab::Issues => self.sel_issue = id,
            Tab::Prs => self.sel_pr = id,
        }
    }

    /// The PR or issue the detail column and the actions refer to.
    pub fn selected_item(&self) -> Option<Item> {
        self.selected
            .as_deref()
            .and_then(|id| self.item_by_id(id))
            .cloned()
    }

    /// The column whose selection everything else follows: the focused one, or for the detail
    /// column the list it came from.
    pub fn subject_pane(&self) -> Pane {
        if self.pane == Pane::Detail {
            self.last_list
        } else {
            self.pane
        }
    }

    /// Selects an item in its own column.
    #[cfg(test)]
    pub fn select(&mut self, id: Option<String>) {
        let kind = id
            .as_deref()
            .and_then(|i| self.item_by_id(i))
            .map(|i| i.kind);
        match (kind, id) {
            (Some(kind), Some(id)) => {
                let tab = tab_of(kind);
                self.set_sel(tab, Some(id));
                if matches!(self.pane, Pane::Issues | Pane::Prs) {
                    self.pane = if tab == Tab::Issues {
                        Pane::Issues
                    } else {
                        Pane::Prs
                    };
                    self.last_list = self.pane;
                }
            }
            _ => {
                let tab = self.tab;
                self.set_sel(tab, None);
            }
        }
        self.on_subject_changed();
    }

    pub fn move_in(&mut self, tab: Tab, delta: isize) {
        let ids: Vec<String> = self.visible_of(tab).iter().map(|i| i.id.clone()).collect();
        if ids.is_empty() {
            self.set_sel(tab, None);
            self.on_subject_changed();
            return;
        }
        let cur = self
            .sel_of(tab)
            .and_then(|s| ids.iter().position(|i| i == s));
        let next = match cur {
            Some(c) => (c as isize + delta).clamp(0, ids.len() as isize - 1) as usize,
            None => 0,
        };
        self.set_sel(tab, Some(ids[next].clone()));
        self.on_subject_changed();
    }

    /// Keeps every column's selection on a row that exists, and the details on the right item.
    pub fn ensure_selection(&mut self) {
        self.ensure_selections();
        self.on_subject_changed();
    }

    fn ensure_selections(&mut self) {
        for tab in [Tab::Issues, Tab::Prs] {
            let ids: Vec<String> = self.visible_of(tab).iter().map(|i| i.id.clone()).collect();
            if !self.sel_of(tab).is_some_and(|s| ids.contains(s)) {
                self.set_sel(tab, ids.first().cloned());
            }
        }
        let ids = self.visible_agent_ids();
        if !self.agent_sel.as_ref().is_some_and(|s| ids.contains(s)) {
            self.agent_sel = ids.first().cloned();
        }
    }

    /// Moves focus to a column, selecting its first row when it has none.
    pub fn set_pane(&mut self, pane: Pane) {
        if pane != Pane::Detail {
            self.last_list = pane;
            self.ensure_selections();
        }
        self.pane = pane;
        self.on_subject_changed();
    }

    /// One column left or right in workflow order.
    pub fn move_pane(&mut self, delta: isize) {
        let at = self.pane.index() as isize;
        let next = (at + delta).clamp(0, ORDER.len() as isize - 1) as usize;
        self.set_pane(ORDER[next]);
    }

    /// `Tab`: the next of issues, agents, PRs; the detail column counts as the list it shows.
    pub fn cycle_focus(&mut self, forward: bool) {
        let lists = [Pane::Issues, Pane::Agents, Pane::Prs];
        let at = lists
            .iter()
            .position(|p| *p == self.subject_pane())
            .unwrap_or(0);
        let next = (at + if forward { 1 } else { 2 }) % 3;
        self.set_pane(lists[next]);
    }

    /// `z`: narrow every column to the selected issue, agent or PR and what is linked to it, or
    /// widen them again.
    pub fn toggle_focus(&mut self) {
        if self.focus.take().is_some() {
            self.ensure_selection();
            return;
        }
        let subject = self.subject_pane();
        let (id, label) = match subject {
            Pane::Issues => self
                .sel_issue
                .as_deref()
                .and_then(|id| self.item_by_id(id))
                .map(|i| (i.id.clone(), i.short())),
            Pane::Prs => self
                .sel_pr
                .as_deref()
                .and_then(|id| self.item_by_id(id))
                .map(|i| (i.id.clone(), i.short())),
            Pane::Agents => self.selected_agent().map(|a| {
                (
                    a.id.clone(),
                    format!("{} {}", a.backend, crate::ui::truncate(&a.headline(), 40)),
                )
            }),
            Pane::Detail => None,
        }
        .unzip();
        let (Some(id), Some(label)) = (id, label) else {
            self.set_status("select an issue, agent or PR to focus on", true);
            return;
        };
        let alone = self.links == Links::default();
        let mut f = Focus {
            issues: self.links.issues.clone(),
            agents: self.links.agents.clone(),
            prs: self.links.prs.clone(),
            label,
        };
        match subject {
            Pane::Issues => f.issues.push(id),
            Pane::Prs => f.prs.push(id),
            _ => f.agents.push(id),
        }
        self.focus = Some(f);
        self.ensure_selection();
        if alone {
            self.set_status(
                match subject {
                    Pane::Issues => "no open PR or agent session matched this issue",
                    Pane::Prs => "no issue or agent session matched this PR",
                    _ => "no open PR or issue matched this session",
                },
                false,
            );
        }
    }

    /// Re-aligns the other columns to what is selected and refreshes the detail subject.
    pub fn on_subject_changed(&mut self) {
        self.align();
        self.refresh_subject();
    }

    /// Moves the other columns' selection onto the rows linked to what is selected.
    pub fn align(&mut self) {
        let subject = self.subject_pane();
        let links = match subject {
            Pane::Issues => self
                .sel_issue
                .as_deref()
                .and_then(|id| self.item_by_id(id))
                .map(|i| self.links_of_issue(i)),
            Pane::Prs => self
                .sel_pr
                .as_deref()
                .and_then(|id| self.item_by_id(id))
                .map(|i| self.links_of_pr(i)),
            Pane::Agents => self.selected_agent().map(|a| self.links_of_agent(a)),
            Pane::Detail => None,
        }
        .unwrap_or_default();
        let mut aligned = [true; 3];
        if subject != Pane::Issues {
            aligned[0] = !links.issues.is_empty();
            if let Some(id) = links.issues.first() {
                self.sel_issue = Some(id.clone());
            }
        }
        if subject != Pane::Agents {
            aligned[1] = !links.agents.is_empty();
            if let Some(id) = links.agents.first() {
                self.agent_sel = Some(id.clone());
            }
        }
        if subject != Pane::Prs {
            aligned[2] = !links.prs.is_empty();
            if let Some(id) = links.prs.first() {
                self.sel_pr = Some(id.clone());
            }
        }
        self.aligned = aligned;
        self.links = links;
    }

    fn refresh_subject(&mut self) {
        let wanted: Option<Option<String>> = match self.pane {
            Pane::Issues => Some(self.sel_issue.clone()),
            Pane::Prs => Some(self.sel_pr.clone()),
            Pane::Agents => Some(
                self.links
                    .prs
                    .first()
                    .or(self.links.issues.first())
                    .cloned(),
            ),
            Pane::Detail => None,
        };
        if let Some(id) = wanted {
            if id != self.selected {
                self.detail_scroll = 0;
            }
            let found = id
                .as_deref()
                .and_then(|i| self.item_by_id(i))
                .map(|i| (tab_of(i.kind), i.id.clone()));
            if let Some((tab, item_id)) = found {
                self.tab = tab;
                self.fresh.remove(&item_id);
            }
            self.drop_ghost_unless(id.as_deref());
            self.selected = id;
        }
        self.show_agent = match self.pane {
            Pane::Agents => true,
            Pane::Detail => self.show_agent,
            _ => false,
        };
        self.ensure_thread();
        self.ensure_detail();
    }

    // ----- links ---------------------------------------------------------------------------

    /// Agents sorted for choosing one: waiting on you first, then the most recently active.
    fn sorted_agents(&self, mut ids: Vec<&Agent>) -> Vec<String> {
        ids.sort_by_key(|a| {
            (
                a.state != State::NeedsInput,
                std::cmp::Reverse(a.activity()),
            )
        });
        ids.into_iter().map(|a| a.id.clone()).collect()
    }

    /// The open PRs an agent started from, opened, or is working on the branch of.
    fn prs_of_agent(&self, a: &Agent) -> Vec<&Item> {
        self.prs
            .iter()
            .filter(|p| p.gone.is_none() && self.agent_matches(a, p))
            .collect()
    }

    /// Whether the PR and the issue refer to each other, from either side.
    pub fn pr_closes(&self, pr: &Item, issue: &Item) -> bool {
        pr.closes.contains(&issue.key()) || issue.closes.contains(&pr.key())
    }

    /// Issues a PR is linked to: the ones it closes and the one an agent working on it started from.
    fn issues_of_pr(&self, pr: &Item) -> Vec<&Item> {
        let mut out: Vec<&Item> = vec![];
        for i in &self.issues {
            if i.gone.is_none() && self.pr_closes(pr, i) && !out.iter().any(|o| o.id == i.id) {
                out.push(i);
            }
        }
        for a in self.agents.iter().filter(|a| !a.archived) {
            if a.origin.is_pr || !self.agent_matches(a, pr) {
                continue;
            }
            if let Some(i) = self.item_by_id(&a.origin.item_id) {
                if i.kind == Kind::Issue && !out.iter().any(|o| o.id == i.id) {
                    out.push(i);
                }
            }
        }
        out
    }

    pub fn links_of_issue(&self, issue: &Item) -> Links {
        let agents: Vec<&Agent> = self
            .agents
            .iter()
            .filter(|a| !a.archived && self.agent_matches(a, issue))
            .collect();
        let mut prs: Vec<String> = self
            .prs
            .iter()
            .filter(|p| p.gone.is_none() && self.pr_closes(p, issue))
            .map(|p| p.id.clone())
            .collect();
        for a in &agents {
            for p in self.prs_of_agent(a) {
                if !prs.contains(&p.id) {
                    prs.push(p.id.clone());
                }
            }
        }
        self.with_inferred_agents(
            Links {
                issues: vec![],
                agents: self.sorted_agents(agents),
                prs,
                inferred: vec![],
            },
            &issue.id,
        )
    }

    /// Adds the sessions a model matched to this item, marked as inferred.
    fn with_inferred_agents(&self, mut l: Links, item_id: &str) -> Links {
        let mut guessed: Vec<(&String, &super::inference::Inferred)> = self
            .inferred
            .iter()
            .filter(|(id, inf)| {
                inf.item_id == item_id
                    && !l.agents.contains(id)
                    && self.agents.iter().any(|a| &a.id == *id && !a.archived)
            })
            .collect();
        guessed.sort_by(|a, b| b.1.p.total_cmp(&a.1.p).then_with(|| a.0.cmp(b.0)));
        for (id, inf) in guessed {
            l.agents.push(id.clone());
            l.inferred.push((id.clone(), (inf.p * 100.0).round() as u8));
        }
        l
    }

    pub fn links_of_pr(&self, pr: &Item) -> Links {
        let agents: Vec<&Agent> = self
            .agents
            .iter()
            .filter(|a| !a.archived && self.agent_matches(a, pr))
            .collect();
        self.with_inferred_agents(
            Links {
                issues: self
                    .issues_of_pr(pr)
                    .into_iter()
                    .map(|i| i.id.clone())
                    .collect(),
                agents: self.sorted_agents(agents),
                prs: vec![],
                inferred: vec![],
            },
            &pr.id,
        )
    }

    /// What the session is linked to, including a match a model made.
    pub fn links_of_agent(&self, a: &Agent) -> Links {
        let mut l = self.certain_links_of_agent(a);
        let guess = self
            .inferred
            .get(&a.id)
            .and_then(|inf| Some((self.item_by_id(&inf.item_id)?, inf.p)))
            .filter(|(i, _)| i.gone.is_none());
        if let Some((i, p)) = guess {
            let list = if i.kind == Kind::Pr {
                &mut l.prs
            } else {
                &mut l.issues
            };
            if !list.contains(&i.id) {
                list.push(i.id.clone());
                l.inferred.push((i.id.clone(), (p * 100.0).round() as u8));
            }
        }
        l
    }

    /// What the session is linked to by something it says or did, never by a guess.
    pub fn certain_links_of_agent(&self, a: &Agent) -> Links {
        let prs = self.prs_of_agent(a);
        let mut issues: Vec<String> = vec![];
        if !a.origin.is_pr {
            if let Some(i) = self.item_by_id(&a.origin.item_id) {
                if i.gone.is_none() {
                    issues.push(i.id.clone());
                }
            }
        }
        for p in &prs {
            for i in self.issues_of_pr(p) {
                if !issues.contains(&i.id) {
                    issues.push(i.id.clone());
                }
            }
        }
        Links {
            issues,
            agents: vec![],
            prs: prs.into_iter().map(|p| p.id.clone()).collect(),
            inferred: vec![],
        }
    }

    /// Every row linked to the current selection, for marking them in the columns.
    pub fn is_linked(&self, pane: Pane, id: &str) -> bool {
        let list = match pane {
            Pane::Issues => &self.links.issues,
            Pane::Agents => &self.links.agents,
            Pane::Prs => &self.links.prs,
            Pane::Detail => return false,
        };
        list.iter().any(|l| l == id)
    }

    // ----- go to ---------------------------------------------------------------------------

    pub fn open_goto(&mut self) {
        self.mode = Mode::Goto(Box::default());
    }

    /// Search results across issues, agents and PRs; with no query, what is linked to the
    /// selection.
    pub fn goto_rows(&self, input: &str) -> Vec<GotoRow> {
        let words: Vec<String> = input
            .to_lowercase()
            .split_whitespace()
            .map(String::from)
            .collect();
        let mut rows: Vec<GotoRow> = vec![];
        let linked = |pane: Pane, id: &str| self.is_linked(pane, id);
        let item_row = |pane: Pane, i: &Item| GotoRow {
            pane,
            id: i.id.clone(),
            title: format!("{} {}", i.short(), i.title.replace('\n', " ")),
            note: format!("{} · {}", i.author, i.gone.clone().unwrap_or_default()),
            linked: linked(pane, &i.id),
        };
        for (pane, items) in [(Pane::Issues, &self.issues), (Pane::Prs, &self.prs)] {
            for i in items {
                let labels: Vec<&str> = i.labels.iter().map(|l| l.name.as_str()).collect();
                let hay = format!(
                    "{} {} {} #{} {} {}",
                    i.title,
                    i.repo_full,
                    i.author,
                    i.number,
                    i.key(),
                    labels.join(" ")
                )
                .to_lowercase();
                if words.iter().all(|w| hay.contains(w.as_str()))
                    && (!words.is_empty() || linked(pane, &i.id))
                {
                    rows.push(item_row(pane, i));
                }
            }
        }
        for a in self.agents.iter().filter(|a| !a.archived) {
            let hay = format!(
                "{} {} {} {} {}",
                a.headline(),
                a.prompt,
                a.report.as_deref().unwrap_or(""),
                a.origin.label(),
                a.backend
            )
            .to_lowercase();
            if words.iter().all(|w| hay.contains(w.as_str()))
                && (!words.is_empty() || linked(Pane::Agents, &a.id))
            {
                rows.push(GotoRow {
                    pane: Pane::Agents,
                    id: a.id.clone(),
                    title: format!("{} {}", a.backend, crate::ui::truncate(&a.headline(), 90)),
                    note: a.origin.label(),
                    linked: linked(Pane::Agents, &a.id),
                });
            }
        }
        rows.sort_by_key(|r| !r.linked);
        rows.truncate(60);
        rows
    }

    /// Focuses a row in its column, clearing that column's filter if it would hide it.
    pub fn jump_to(&mut self, pane: Pane, id: &str) {
        match pane {
            Pane::Issues | Pane::Prs => {
                let tab = if pane == Pane::Issues {
                    Tab::Issues
                } else {
                    Tab::Prs
                };
                if !self.visible_of(tab).iter().any(|i| i.id == id) {
                    self.filters[tab_idx(tab)].clear();
                    self.focus = None;
                }
                self.set_sel(tab, Some(id.to_string()));
            }
            Pane::Agents => {
                if !self.visible_agent_ids().iter().any(|a| a == id) {
                    self.agent_filter.clear();
                    self.focus = None;
                }
                self.agent_sel = Some(id.to_string());
            }
            Pane::Detail => return,
        }
        self.set_pane(pane);
    }

    pub fn on_key_goto(&mut self, k: KeyEvent) {
        let Mode::Goto(mut g) = std::mem::replace(&mut self.mode, Mode::Normal) else {
            return;
        };
        let rows = self.goto_rows(&g.input);
        match k.code {
            KeyCode::Esc => return,
            KeyCode::Enter => {
                if let Some(r) = rows.get(g.sel) {
                    let (pane, id) = (r.pane, r.id.clone());
                    self.jump_to(pane, &id);
                }
                return;
            }
            KeyCode::Down | KeyCode::Tab => g.sel = (g.sel + 1).min(rows.len().saturating_sub(1)),
            KeyCode::Up | KeyCode::BackTab => g.sel = g.sel.saturating_sub(1),
            KeyCode::Backspace => {
                g.input.pop();
                g.sel = 0;
            }
            KeyCode::Char(c) => {
                g.input.push(c);
                g.sel = 0;
            }
            _ => {}
        }
        self.mode = Mode::Goto(g);
    }
}
