//! The conversation shown for the selected agent: loaded in full in the background, and the
//! rendered lines kept until something that affects them changes.

use super::{App, Msg, Pane};
use crate::agents::{Agent, State, Turn};
use crate::detail::Transcript;
use crate::sessions;
use std::sync::Arc;

/// A whole conversation read from a session's transcript, and the activity it was read at.
pub struct Loaded {
    pub stamp: u64,
    pub turns: Arc<Vec<Turn>>,
}

/// What a rendered transcript was made from; it is reused while this is unchanged.
#[derive(PartialEq)]
pub struct CacheKey {
    id: String,
    width: u16,
    activity: u64,
    turns: usize,
    state: State,
    loading: bool,
    /// The spinner frame, only while something is animating.
    spinner: String,
}

pub struct TranscriptCache {
    key: CacheKey,
    transcript: Arc<Transcript>,
}

/// Sessions whose transcript pane can read itself, by backend.
fn readable(a: &Agent) -> bool {
    a.external
        && matches!(a.backend.as_str(), "claude" | "codex" | "pi")
        && !a.log.as_os_str().is_empty()
}

impl App {
    /// Starts reading the whole conversation of the agent on screen when it has changed since
    /// it was last read.
    pub fn ensure_thread(&mut self) {
        if self.subject_pane() != Pane::Agents {
            return;
        }
        let Some(a) = self.selected_agent() else {
            return;
        };
        let stamp = a.activity();
        let current = self.threads.get(&a.id).is_some_and(|t| t.stamp == stamp);
        if !readable(a) || current || self.thread_loading.contains(&a.id) {
            return;
        }
        let (id, backend, path) = (a.id.clone(), a.backend.clone(), a.log.clone());
        self.thread_loading.insert(id.clone());
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            let turns = sessions::full_thread(&backend, &path);
            let _ = tx.send(Msg::Thread(id, stamp, turns));
        });
    }

    pub fn on_thread(&mut self, id: String, stamp: u64, turns: Vec<Turn>) {
        self.thread_loading.remove(&id);
        // A read that found nothing keeps the short conversation the list already has.
        if !turns.is_empty() {
            self.threads.insert(
                id.clone(),
                Loaded {
                    stamp,
                    turns: Arc::new(turns),
                },
            );
        }
        self.ensure_thread();
    }

    /// The messages to show for an agent: the whole conversation when it has been read, else
    /// what the list kept, else the prompt and the final reply of a run pane started.
    pub fn agent_turns(&self, a: &Agent) -> Arc<Vec<Turn>> {
        if let Some(t) = self.threads.get(&a.id) {
            return t.turns.clone();
        }
        if !a.thread.is_empty() {
            return Arc::new(a.thread.clone());
        }
        let mut turns = vec![Turn {
            role: "user".into(),
            text: a.prompt.clone(),
        }];
        if !a.is_running() {
            if let Some(text) = a.summary.as_deref().filter(|t| !t.trim().is_empty()) {
                turns.push(Turn {
                    role: "assistant".into(),
                    text: text.to_string(),
                });
            }
        }
        Arc::new(turns)
    }

    /// The rendered conversation of `a` for a column `width` wide.
    pub fn transcript_for(&mut self, a: &Agent, width: u16) -> Arc<Transcript> {
        let turns = self.agent_turns(a);
        let loading = self.thread_loading.contains(&a.id);
        let animating = loading || a.is_running();
        let key = CacheKey {
            id: a.id.clone(),
            width,
            activity: a.activity(),
            turns: turns.len(),
            state: a.state,
            loading,
            spinner: if animating {
                self.spinner().to_string()
            } else {
                String::new()
            },
        };
        if let Some(c) = self.transcript_cache.as_ref().filter(|c| c.key == key) {
            return c.transcript.clone();
        }
        let transcript = Arc::new(crate::detail::transcript(
            a,
            &turns,
            loading,
            self.spinner(),
            width as usize,
        ));
        self.transcript_cache = Some(TranscriptCache {
            key,
            transcript: transcript.clone(),
        });
        transcript
    }
}

impl App {
    /// Whether the page on screen is an agent's conversation.
    pub fn on_agent_page(&self) -> bool {
        self.show_agent && self.subject_pane() == Pane::Agents && self.selected_agent().is_some()
    }

    /// Scrolls the conversation by `delta` rows; a page left at the bottom follows new messages.
    pub fn scroll_page(&mut self, delta: i32) {
        let now = i32::from(self.detail_scroll.min(self.agent_max_scroll));
        self.detail_scroll = (now + delta).clamp(0, i32::from(u16::MAX)) as u16;
    }

    /// `]` and `[`: jumps to the start of the next or previous message.
    pub fn jump_turn(&mut self, forward: bool) {
        let at = self.detail_scroll.min(self.agent_max_scroll);
        let target = if forward {
            self.turn_rows.iter().find(|r| **r > at).copied()
        } else {
            self.turn_rows.iter().rev().find(|r| **r < at).copied()
        };
        match target {
            Some(row) => self.detail_scroll = row,
            None if forward => self.detail_scroll = u16::MAX,
            None => self.detail_scroll = 0,
        }
    }
}
