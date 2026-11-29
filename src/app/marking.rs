//! Pinning sessions to the top and marking them done.

use super::App;
use crate::agents::now_secs;
use crate::marks::Marks;
use crate::runner;

impl App {
    /// Loads the pins and done marks. An unreadable file is an error.
    pub fn load_marks(&mut self) -> anyhow::Result<()> {
        let path = self
            .persist_agents
            .then(|| runner::state_dir().join("marks.json"));
        self.marks = Marks::open(path, now_secs())?;
        self.apply_marks();
        Ok(())
    }

    /// Sets each agent's `pinned` and `marked_done` from the saved marks, and shares the pinned
    /// ids with the session import so pinned sessions are not dropped for age.
    pub fn apply_marks(&mut self) {
        for a in &mut self.agents {
            a.pinned = self.marks.is_pinned(&a.id);
            a.marked_done = self.marks.done_at(&a.id).is_some_and(|t| a.activity() <= t);
        }
        if let Ok(mut shared) = self.pinned_shared.lock() {
            *shared = self.marks.pinned_ids();
        }
    }

    fn save_marks(&mut self) {
        if let Err(e) = self.marks.save() {
            self.set_status(format!("could not save marks: {e:#}"), true);
        }
    }

    /// `*`: pins the selected agent to the top of the column, or unpins it.
    pub fn toggle_pin(&mut self) {
        let Some(id) = self.selected_agent().map(|a| a.id.clone()) else {
            return;
        };
        let pinned = self.marks.toggle_pin(&id);
        self.save_marks();
        self.apply_marks();
        self.set_status(if pinned { "pinned" } else { "unpinned" }, false);
        self.keep_agent_selected(&id);
    }

    /// `d`: marks the selected agent done, which moves it to Done until it has new activity, or
    /// clears the mark.
    pub fn toggle_done(&mut self) {
        let Some(a) = self.selected_agent() else {
            return;
        };
        if a.is_running() {
            self.set_status(
                "still running: stop it first, or wait for it to finish",
                true,
            );
            return;
        }
        let (id, was_done) = (a.id.clone(), a.marked_done);
        let ids = self.visible_agent_ids();
        let pos = ids.iter().position(|i| *i == id).unwrap_or(0);
        self.marks.set_done(&id, (!was_done).then(now_secs));
        self.save_marks();
        self.apply_marks();
        if was_done {
            self.set_status("no longer marked done", false);
            self.keep_agent_selected(&id);
        } else {
            let ids = self.visible_agent_ids();
            self.set_status("marked done", false);
            // Marking done moves the row; stay on the neighbour that took its place unless it
            // is still where it was.
            if ids.get(pos).is_none_or(|i| *i != id) {
                self.agent_sel = ids.get(pos.min(ids.len().saturating_sub(1))).cloned();
            }
            self.on_subject_changed();
        }
    }

    /// Keeps the selection on `id` after its row moved to another group.
    fn keep_agent_selected(&mut self, id: &str) {
        if self.visible_agent_ids().iter().any(|i| i == id) {
            self.agent_sel = Some(id.to_string());
        }
        self.on_subject_changed();
    }
}
