//! Judgments saved to disk and the jobs that produce them. An entry is valid while the hash of
//! its inputs matches, so unchanged inputs are never sent again.

use crate::judge::{Answer, Provider, Question, Usage};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Semaphore;

/// Calls in flight at once.
pub const CONCURRENCY: usize = 4;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Outcome {
    Text(String),
    Answers(Vec<Answer>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    hash: String,
    outcome: Outcome,
}

/// What to ask. Each variant maps onto one provider call.
#[derive(Debug, Clone)]
pub enum Work {
    Decide {
        input: String,
        questions: Vec<Question>,
    },
    Write {
        system: String,
        user: String,
        max_tokens: u32,
    },
}

#[derive(Debug, Clone)]
pub struct Job {
    pub key: String,
    pub hash: String,
    pub work: Work,
}

#[derive(Debug)]
pub struct Done {
    pub key: String,
    pub hash: String,
    pub result: Result<(Outcome, Usage), String>,
}

/// A stable hash of the parts, for deciding whether a judgment's inputs changed.
pub fn hash(parts: &[&str]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in parts {
        for b in p.bytes().chain(std::iter::once(0xff)) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{h:016x}")
}

#[derive(Debug, Default)]
pub struct Store {
    path: Option<PathBuf>,
    entries: BTreeMap<String, Entry>,
}

impl Store {
    /// Reads the file at `path`; a missing file is an empty store, an unreadable one an error.
    pub fn open(path: Option<PathBuf>) -> Result<Self> {
        let entries = match &path {
            Some(p) if p.exists() => {
                let text = std::fs::read_to_string(p)
                    .with_context(|| format!("reading {}", p.display()))?;
                serde_json::from_str(&text).with_context(|| format!("parsing {}", p.display()))?
            }
            _ => BTreeMap::new(),
        };
        Ok(Self { path, entries })
    }

    pub fn get(&self, key: &str, hash: &str) -> Option<&Outcome> {
        self.entries
            .get(key)
            .filter(|e| e.hash == hash)
            .map(|e| &e.outcome)
    }

    /// The saved outcome for `key` whatever its inputs were.
    pub fn latest(&self, key: &str) -> Option<&Outcome> {
        self.entries.get(key).map(|e| &e.outcome)
    }

    pub fn put(&mut self, key: &str, hash: &str, outcome: Outcome) {
        self.entries.insert(
            key.to_string(),
            Entry {
                hash: hash.to_string(),
                outcome,
            },
        );
    }

    /// Drops entries whose key no longer passes `keep`.
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.entries.retain(|k, _| keep(k));
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn save(&self) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec(&self.entries)?)?;
        std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))
    }
}

/// Runs `job` in the background, at most `CONCURRENCY` at a time, and sends the result to `send`.
pub fn spawn(
    provider: Arc<Provider>,
    gate: Arc<Semaphore>,
    job: Job,
    send: impl FnOnce(Done) + Send + 'static,
) {
    tokio::spawn(async move {
        let _permit = gate.acquire_owned().await;
        let result = match &job.work {
            Work::Decide { input, questions } => provider
                .decide(input, questions)
                .await
                .map(|(a, u)| (Outcome::Answers(a), u)),
            Work::Write {
                system,
                user,
                max_tokens,
            } => provider
                .write(system, user, *max_tokens)
                .await
                .map(|(t, u)| (Outcome::Text(t), u)),
        }
        .map_err(|e| format!("{e:#}"));
        send(Done {
            key: job.key,
            hash: job.hash,
            result,
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hash_is_stable_and_separates_parts() {
        assert_eq!(hash(&["a", "b"]), hash(&["a", "b"]));
        assert_ne!(hash(&["ab", ""]), hash(&["a", "b"]));
        assert_ne!(hash(&["a"]), hash(&["b"]));
    }

    #[test]
    fn an_entry_is_valid_only_for_the_hash_it_was_saved_with() {
        let mut s = Store::default();
        s.put("title:x", "h1", Outcome::Text("A title".into()));
        assert!(s.get("title:x", "h1").is_some());
        assert!(s.get("title:x", "h2").is_none());
        assert!(s.latest("title:x").is_some());
    }

    #[test]
    fn entries_round_trip_through_the_file() {
        let dir = std::env::temp_dir().join(format!("pane-judgments-{}", std::process::id()));
        let path = dir.join("judgments.json");
        let mut s = Store::open(Some(path.clone())).unwrap();
        s.put("title:x", "h", Outcome::Text("T".into()));
        s.put(
            "link:y",
            "h",
            Outcome::Answers(vec![Answer::Predicate { probability: 0.5 }]),
        );
        s.save().unwrap();
        let back = Store::open(Some(path)).unwrap();
        assert_eq!(back.len(), 2);
        assert_eq!(back.get("title:x", "h"), Some(&Outcome::Text("T".into())));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_corrupt_file_is_an_error_not_an_empty_store() {
        let dir = std::env::temp_dir().join(format!("pane-judgments-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("judgments.json");
        std::fs::write(&path, "{not json").unwrap();
        assert!(Store::open(Some(path)).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn retain_drops_entries_that_no_longer_apply() {
        let mut s = Store::default();
        s.put("title:a", "h", Outcome::Text("A".into()));
        s.put("title:b", "h", Outcome::Text("B".into()));
        s.retain(|k| k == "title:a");
        assert_eq!(s.len(), 1);
    }
}
