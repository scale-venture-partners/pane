//! A model-judged `kind` for each open issue, so a long list can be searched by `kind:bug`.
//! Stale issues are skipped: nobody searches by kind in the old backlog.

use super::App;
use crate::gh::{Item, Kind};
use crate::judge::{Answer, Choice, Kind as QKind, Question};
use crate::judgments::{self, Job, Outcome, Work};
use crate::triage::is_stale;
use std::collections::HashMap;

/// The kinds offered, with how each is described to the model.
pub const KINDS: [(&str, &str); 5] = [
    ("bug", "something is broken or behaves wrongly"),
    ("feature", "new capability or an improvement to behaviour"),
    (
        "chore",
        "maintenance, cleanup, refactor, dependency or infrastructure work",
    ),
    ("epic", "a large umbrella item that groups other work"),
    (
        "question",
        "a question, investigation or discussion with no clear change yet",
    ),
];

const MIN_PICK: f64 = 0.6;

pub fn kind_key(id: &str) -> String {
    format!("kind:{id}")
}

fn kind_job(i: &Item) -> Job {
    let labels: Vec<&str> = i.labels.iter().map(|l| l.name.as_str()).collect();
    let input = format!(
        "Issue in {}: {}\nLabels: {}",
        if i.repo_full.is_empty() {
            &i.repo
        } else {
            &i.repo_full
        },
        i.title,
        labels.join(", ")
    );
    Job {
        key: kind_key(&i.id),
        hash: judgments::hash(&["kind", &input]),
        work: Work::Decide {
            input,
            questions: vec![Question {
                name: "kind".into(),
                instructions: "What kind of work is this issue?".into(),
                kind: QKind::Pick(
                    KINDS
                        .iter()
                        .map(|(v, d)| Choice {
                            value: (*v).into(),
                            description: (*d).into(),
                        })
                        .collect(),
                ),
            }],
        },
    }
}

/// The kind a saved answer picked, when the model was sure enough.
pub fn accept(outcome: &Outcome) -> Option<&'static str> {
    let Outcome::Answers(answers) = outcome else {
        return None;
    };
    let a = answers.first()?;
    let Answer::Pick { choice, .. } = a else {
        return None;
    };
    (a.probability_of(choice)? >= MIN_PICK)
        .then(|| KINDS.iter().find(|(k, _)| k == choice).map(|(k, _)| *k))
        .flatten()
}

impl App {
    /// Reads saved kinds, and asks for the open, non-stale issues that have none for their title.
    pub fn refresh_facets(&mut self) {
        if !self.judge_on() {
            self.facets.clear();
            return;
        }
        let now = chrono::Utc::now();
        let mut found: HashMap<String, &'static str> = HashMap::new();
        let mut jobs = vec![];
        for i in self
            .issues
            .iter()
            .filter(|i| i.kind == Kind::Issue && i.gone.is_none())
        {
            if is_stale(i, &self.ctx_of(i, now)) {
                continue;
            }
            let job = kind_job(i);
            match self.judged(&job.key, &job.hash) {
                Some(out) => {
                    if let Some(k) = accept(out) {
                        found.insert(i.id.clone(), k);
                    }
                }
                None => jobs.push(job),
            }
        }
        self.facets = found;
        self.submit_jobs(jobs);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick(choice: &str, p: f64) -> Outcome {
        Outcome::Answers(vec![Answer::Pick {
            choice: choice.into(),
            probabilities: vec![(choice.into(), p)],
        }])
    }

    #[test]
    fn a_sure_pick_of_a_known_kind_is_accepted() {
        assert_eq!(accept(&pick("bug", 0.9)), Some("bug"));
        assert_eq!(accept(&pick("bug", 0.4)), None);
        assert_eq!(accept(&pick("unknown", 0.9)), None);
    }

    #[test]
    fn the_job_depends_on_the_title_and_labels() {
        let mut i = Item::sample_issue();
        let a = kind_job(&i).hash;
        i.title = "Something else".into();
        assert_ne!(a, kind_job(&i).hash);
    }
}
