//! What the user decided about a session: pinned to the top, or marked done. Kept by agent id in
//! one file so imported sessions and pane's own runs are treated alike.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

/// A done mark lasts only while the session has no newer activity, and is dropped from the file
/// after this long.
const DONE_KEPT_SECS: u64 = 90 * 86_400;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mark {
    #[serde(default)]
    pub pinned: bool,
    /// When the user marked it done, in Unix seconds.
    #[serde(default)]
    pub done_at: Option<u64>,
}

#[derive(Debug, Default)]
pub struct Marks {
    path: Option<PathBuf>,
    map: BTreeMap<String, Mark>,
}

impl Marks {
    /// Reads the file at `path`; a missing file is empty, an unreadable one an error. Done marks
    /// older than 90 days are dropped.
    pub fn open(path: Option<PathBuf>, now: u64) -> Result<Self> {
        let mut map: BTreeMap<String, Mark> = match &path {
            Some(p) if p.exists() => {
                let text = std::fs::read_to_string(p)
                    .with_context(|| format!("reading {}", p.display()))?;
                serde_json::from_str(&text).with_context(|| format!("parsing {}", p.display()))?
            }
            _ => BTreeMap::new(),
        };
        for m in map.values_mut() {
            if m.done_at
                .is_some_and(|t| now.saturating_sub(t) > DONE_KEPT_SECS)
            {
                m.done_at = None;
            }
        }
        map.retain(|_, m| *m != Mark::default());
        Ok(Self { path, map })
    }

    pub fn is_pinned(&self, id: &str) -> bool {
        self.map.get(id).is_some_and(|m| m.pinned)
    }

    pub fn done_at(&self, id: &str) -> Option<u64> {
        self.map.get(id).and_then(|m| m.done_at)
    }

    pub fn pinned_ids(&self) -> HashSet<String> {
        self.map
            .iter()
            .filter(|(_, m)| m.pinned)
            .map(|(id, _)| id.clone())
            .collect()
    }

    fn edit(&mut self, id: &str, f: impl FnOnce(&mut Mark)) {
        let m = self.map.entry(id.to_string()).or_default();
        f(m);
        if *m == Mark::default() {
            self.map.remove(id);
        }
    }

    /// Flips the pin and returns whether the session is now pinned.
    pub fn toggle_pin(&mut self, id: &str) -> bool {
        let now = !self.is_pinned(id);
        self.edit(id, |m| m.pinned = now);
        now
    }

    pub fn set_done(&mut self, id: &str, at: Option<u64>) {
        self.edit(id, |m| m.done_at = at);
    }

    pub fn save(&self) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec(&self.map)?)?;
        std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir()
            .join(format!("pane-marks-{name}-{}", std::process::id()))
            .join("marks.json")
    }

    #[test]
    fn pins_and_done_marks_round_trip_through_the_file() {
        let path = temp("rt");
        let mut m = Marks::open(Some(path.clone()), 1000).unwrap();
        assert!(m.toggle_pin("claude:a"));
        m.set_done("codex:b", Some(900));
        m.save().unwrap();
        let back = Marks::open(Some(path.clone()), 1000).unwrap();
        assert!(back.is_pinned("claude:a"));
        assert_eq!(back.done_at("codex:b"), Some(900));
        assert_eq!(back.pinned_ids().len(), 1);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn an_unmarked_session_leaves_no_entry() {
        let mut m = Marks::default();
        m.toggle_pin("a");
        assert!(!m.toggle_pin("a"));
        m.set_done("a", Some(5));
        m.set_done("a", None);
        assert!(m.map.is_empty());
    }

    #[test]
    fn old_done_marks_are_dropped_on_load_but_pins_stay() {
        let path = temp("old");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"{"a":{"pinned":true,"done_at":1},"b":{"pinned":false,"done_at":1}}"#,
        )
        .unwrap();
        let m = Marks::open(Some(path.clone()), 200 * 86_400).unwrap();
        assert!(m.is_pinned("a"));
        assert_eq!(m.done_at("a"), None);
        assert_eq!(m.map.len(), 1);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_corrupt_file_is_an_error() {
        let path = temp("bad");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{nope").unwrap();
        assert!(Marks::open(Some(path.clone()), 0).is_err());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
