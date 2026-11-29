//! Session titles: a name the user typed beats one a model wrote, which beats the original text.

use super::{App, Mode};
use crate::agents::{now_secs, Agent, State};
use crate::judgments::{self, Job, Outcome, Work};
use crate::runner;
use std::collections::BTreeMap;

/// Sessions idle for longer than this are not titled.
const TITLE_WINDOW_SECS: u64 = 14 * 86_400;
const TITLE_MAX_CHARS: usize = 60;

const SYSTEM: &str = "You name coding-agent sessions. Reply with a title of at most six words that says what the session is working on: the concrete task, not the process. No quotes, no trailing punctuation.";

fn clip(s: &str, n: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    s.chars().take(n).collect()
}

pub fn title_key(id: &str) -> String {
    format!("title:{id}")
}

/// What the model is shown, and the hash that decides whether the title is made again. Only the
/// first message counts toward the hash, so a title stays put as the conversation grows.
fn title_job(a: &Agent) -> Job {
    let first = clip(&a.prompt, 700);
    let latest = a
        .thread
        .iter()
        .rev()
        .find(|t| t.role == "assistant")
        .map(|t| t.text.as_str())
        .or(a.summary.as_deref())
        .map(|t| clip(t, 400))
        .unwrap_or_default();
    let repo = if a.origin.repo_full.is_empty() {
        &a.origin.repo
    } else {
        &a.origin.repo_full
    };
    Job {
        key: title_key(&a.id),
        hash: judgments::hash(&["title", &first]),
        work: Work::Write {
            system: SYSTEM.into(),
            user: format!("Repo: {repo}\nFirst message: {first}\nLatest reply: {latest}"),
            max_tokens: 30,
        },
    }
}

/// A model's title, tidied: one line, no quotes, no trailing punctuation, bounded in length.
pub fn tidy(text: &str) -> String {
    let junk = |c: char| matches!(c, '"' | '\'' | '`' | '.' | ':' | ';') || c.is_whitespace();
    let t = clip(text, 200);
    let t = t.trim_matches(junk);
    t.chars().take(TITLE_MAX_CHARS).collect()
}

impl App {
    fn renames_file() -> std::path::PathBuf {
        runner::state_dir().join("renames.json")
    }

    /// Loads the names the user typed. An unreadable file is an error.
    pub fn load_renames(&mut self) -> anyhow::Result<()> {
        let file = Self::renames_file();
        if !file.exists() {
            return Ok(());
        }
        let text = std::fs::read_to_string(&file)?;
        self.renames = serde_json::from_str::<BTreeMap<String, String>>(&text)?;
        self.apply_titles();
        Ok(())
    }

    fn save_renames(&mut self) {
        if !self.persist_agents {
            return;
        }
        let file = Self::renames_file();
        let result = (|| -> anyhow::Result<()> {
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&file, serde_json::to_vec(&self.renames)?)?;
            Ok(())
        })();
        if let Err(e) = result {
            self.set_status(format!("could not save names: {e:#}"), true);
        }
    }

    /// Sets every agent's title from its rename, else its saved generated title.
    pub fn apply_titles(&mut self) {
        let judged: Vec<Option<String>> = self
            .agents
            .iter()
            .map(
                |a| match self.judging.as_ref()?.store.latest(&title_key(&a.id))? {
                    Outcome::Text(t) => Some(tidy(t)).filter(|t| !t.is_empty()),
                    Outcome::Answers(_) => None,
                },
            )
            .collect();
        for (a, generated) in self.agents.iter_mut().zip(judged) {
            a.title = self.renames.get(&a.id).cloned().or(generated);
        }
    }

    /// Applies titles and asks for the ones that are missing.
    pub fn refresh_titles(&mut self) {
        self.apply_titles();
        if !self.judge_on() {
            return;
        }
        let now = now_secs();
        let jobs: Vec<Job> = self
            .agents
            .iter()
            .filter(|a| !a.archived && !self.renames.contains_key(&a.id))
            .filter(|a| {
                a.age_secs(now) <= TITLE_WINDOW_SECS
                    || matches!(a.state, State::Running | State::NeedsInput)
            })
            .map(title_job)
            .collect();
        self.submit_jobs(jobs);
    }

    /// Opens the name editor on the selected agent.
    pub fn start_rename(&mut self) {
        let Some(a) = self.selected_agent() else {
            self.set_status("select an agent to rename", true);
            return;
        };
        let (id, current) = (a.id.clone(), a.title.clone().unwrap_or_default());
        self.input = current;
        self.mode = Mode::Rename(id);
    }

    /// Saves the typed name; an empty one goes back to the generated or original title.
    pub fn finish_rename(&mut self, id: String) {
        let name = std::mem::take(&mut self.input);
        let name = clip(&name, 120);
        if name.is_empty() {
            self.renames.remove(&id);
        } else {
            self.renames.insert(id, name);
        }
        self.mode = Mode::Normal;
        self.save_renames();
        self.refresh_titles();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::Turn;

    #[test]
    fn a_generated_title_is_made_one_line_without_quotes_or_a_trailing_stop() {
        assert_eq!(tidy("  \"Fix the login bug.\"\n"), "Fix the login bug");
        assert_eq!(tidy("`Rotate keys`:"), "Rotate keys");
        assert_eq!(tidy(&"word ".repeat(40)).chars().count(), TITLE_MAX_CHARS);
    }

    #[test]
    fn the_title_is_not_asked_for_again_as_the_conversation_grows() {
        let origin = crate::agents::Origin {
            item_id: String::new(),
            repo: "r".into(),
            repo_full: "o/r".into(),
            number: 0,
            is_pr: false,
            url: String::new(),
        };
        let mut a = Agent::new(
            "s1".into(),
            "claude".into(),
            "fix the login bug".into(),
            origin,
            "/tmp/none.log".into(),
            1,
        );
        let before = title_job(&a);
        a.thread.push(Turn {
            role: "assistant".into(),
            text: "Done, PR is open.".into(),
        });
        let after = title_job(&a);
        assert_eq!(before.hash, after.hash);
        a.prompt = "something else entirely".into();
        assert_ne!(before.hash, title_job(&a).hash);
    }
}
