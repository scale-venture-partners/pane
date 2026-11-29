//! Background model judgments: which are cached, which are running, and what they cost.

use super::{App, Msg};
use crate::config::JudgeCfg;
use crate::judge::{Provider, Usage};
use crate::judgments::{self, Done, Job, Outcome, Store};
use crate::runner;
use anyhow::Result;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

/// How long a failed judgment waits before it is tried again with the same inputs.
const RETRY_AFTER: Duration = Duration::from_secs(600);

pub struct Judging {
    provider: Arc<Provider>,
    gate: Arc<Semaphore>,
    pub store: Store,
    inflight: HashSet<String>,
    failed: HashMap<String, (String, Instant)>,
    max_queued: usize,
    pub usage: Usage,
    pub calls: u64,
    error: Option<String>,
}

impl Judging {
    pub fn new(provider: Provider, store: Store, cfg: &JudgeCfg) -> Self {
        Self {
            provider: Arc::new(provider),
            gate: Arc::new(Semaphore::new(judgments::CONCURRENCY)),
            store,
            inflight: HashSet::new(),
            failed: HashMap::new(),
            max_queued: cfg.max_queued,
            usage: Usage::default(),
            calls: 0,
            error: None,
        }
    }

    /// The jobs worth sending now: not cached for these inputs, not running, not recently failed,
    /// and no more than `max_queued` queued or running in all. They are marked as running.
    pub fn plan(&mut self, jobs: Vec<Job>, now: Instant) -> Vec<Job> {
        let mut out = Vec::new();
        for j in jobs {
            if self.inflight.len() >= self.max_queued {
                break;
            }
            if self.store.get(&j.key, &j.hash).is_some() || self.inflight.contains(&j.key) {
                continue;
            }
            if let Some((h, at)) = self.failed.get(&j.key) {
                if *h == j.hash && now.duration_since(*at) < RETRY_AFTER {
                    continue;
                }
            }
            self.inflight.insert(j.key.clone());
            out.push(j);
        }
        out
    }
}

impl App {
    /// Turns judgments on from `[judge]`. A missing key or an unreadable cache is an error.
    pub fn enable_judge(&mut self) -> Result<()> {
        let Some(cfg) = self.cfg.judge.clone() else {
            return Ok(());
        };
        let provider = Provider::from_config(&cfg)?;
        let path = self
            .persist_agents
            .then(|| runner::state_dir().join("judgments.json"));
        self.judging = Some(Judging::new(provider, Store::open(path)?, &cfg));
        Ok(())
    }

    pub fn judge_on(&self) -> bool {
        self.judging.is_some()
    }

    /// Starts the jobs that are not already answered for their current inputs.
    pub fn submit_jobs(&mut self, jobs: Vec<Job>) {
        let Some(j) = self.judging.as_mut() else {
            return;
        };
        for job in j.plan(jobs, Instant::now()) {
            let tx = self.tx.clone();
            judgments::spawn(j.provider.clone(), j.gate.clone(), job, move |d| {
                let _ = tx.send(Msg::Judged(d));
            });
        }
    }

    pub fn on_judged(&mut self, d: Done) {
        let Some(j) = self.judging.as_mut() else {
            return;
        };
        j.inflight.remove(&d.key);
        let problem = match d.result {
            Ok((outcome, usage)) => {
                j.failed.remove(&d.key);
                j.usage.add(usage);
                j.calls += 1;
                j.store.put(&d.key, &d.hash, outcome);
                j.store.save().err().map(|e| format!("{e:#}"))
            }
            Err(e) => {
                j.failed.insert(d.key, (d.hash, Instant::now()));
                Some(format!("judge: {e}"))
            }
        };
        let fresh = problem.is_some() && j.error != problem;
        j.error = problem.clone();
        if let (true, Some(text)) = (fresh, problem) {
            self.set_status(text, true);
        }
        self.apply_judgments();
    }

    /// `judge 12 calls · 31k tokens`, with the number running, for the footer.
    pub fn judge_summary(&self) -> Option<String> {
        let j = self.judging.as_ref()?;
        let tokens = (j.usage.input + j.usage.output) / 1000;
        let running = match j.inflight.len() {
            0 => String::new(),
            n => format!(" · {n} running"),
        };
        Some(format!(
            "judge {} calls · {tokens}k tokens{running}",
            j.calls
        ))
    }

    /// Reads the saved outcome for `key` that was made for these inputs.
    pub fn judged(&self, key: &str, hash: &str) -> Option<&Outcome> {
        self.judging.as_ref()?.store.get(key, hash)
    }

    /// Folds new judgments into what the lists show.
    fn apply_judgments(&mut self) {
        self.apply_titles();
    }
}

#[cfg(test)]
pub mod tests_support {
    use super::*;

    /// A `Judging` that never calls out; for tests that only read its store.
    pub fn judging() -> Judging {
        std::env::set_var("PANE_TEST_KEY", "x");
        let cfg = JudgeCfg {
            api_key_env: "PANE_TEST_KEY".into(),
            ..JudgeCfg::default()
        };
        Judging::new(Provider::from_config(&cfg).unwrap(), Store::default(), &cfg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::judgments::Work;

    fn judging(max: usize) -> Judging {
        std::env::set_var("PANE_TEST_KEY", "x");
        let cfg = JudgeCfg {
            api_key_env: "PANE_TEST_KEY".into(),
            max_queued: max,
            ..JudgeCfg::default()
        };
        Judging::new(Provider::from_config(&cfg).unwrap(), Store::default(), &cfg)
    }

    fn job(key: &str, hash: &str) -> Job {
        Job {
            key: key.into(),
            hash: hash.into(),
            work: Work::Write {
                system: String::new(),
                user: String::new(),
                max_tokens: 10,
            },
        }
    }

    #[test]
    fn answered_running_and_over_cap_jobs_are_not_sent() {
        let mut j = judging(2);
        j.store.put("a", "h", Outcome::Text("done".into()));
        let now = Instant::now();
        let got = j.plan(
            vec![job("a", "h"), job("b", "h"), job("c", "h"), job("d", "h")],
            now,
        );
        let keys: Vec<_> = got.iter().map(|j| j.key.as_str()).collect();
        assert_eq!(keys, ["b", "c"]);
        assert!(j.plan(vec![job("b", "h")], now).is_empty(), "b is running");
    }

    #[test]
    fn changed_inputs_are_sent_again() {
        let mut j = judging(5);
        j.store.put("a", "old", Outcome::Text("x".into()));
        assert_eq!(j.plan(vec![job("a", "new")], Instant::now()).len(), 1);
    }

    #[test]
    fn a_failed_job_waits_unless_its_inputs_change() {
        let mut j = judging(5);
        let t0 = Instant::now();
        j.failed.insert("a".into(), ("h".into(), t0));
        assert!(j.plan(vec![job("a", "h")], t0).is_empty());
        assert_eq!(j.plan(vec![job("a", "h2")], t0).len(), 1);
        j.inflight.clear();
        let later = t0 + RETRY_AFTER + Duration::from_secs(1);
        assert_eq!(j.plan(vec![job("a", "h")], later).len(), 1);
    }

    fn app() -> App {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            crate::config::Config::default(),
            tx,
            Arc::new(tokio::sync::Notify::new()),
        );
        app.judging = Some(judging(5));
        app
    }

    fn done(key: &str, result: Result<(Outcome, Usage), String>) -> Done {
        Done {
            key: key.into(),
            hash: "h".into(),
            result,
        }
    }

    #[tokio::test]
    async fn a_finished_judgment_is_stored_and_counted() {
        let mut app = app();
        let usage = Usage {
            input: 10,
            output: 2,
        };
        app.on_judged(done("t", Ok((Outcome::Text("A title".into()), usage))));
        assert_eq!(app.judged("t", "h"), Some(&Outcome::Text("A title".into())));
        let j = app.judging.as_ref().unwrap();
        assert_eq!((j.calls, j.usage), (1, usage));
    }

    #[tokio::test]
    async fn a_failed_judgment_is_shown_once_and_not_stored() {
        let mut app = app();
        app.on_judged(done("t", Err("OpenAI: bad key".into())));
        assert!(app.status.as_ref().is_some_and(|s| s.error));
        app.status = None;
        app.on_judged(done("u", Err("OpenAI: bad key".into())));
        assert!(app.status.is_none(), "the same error is not repeated");
        assert!(app.judged("t", "h").is_none());
    }
}
