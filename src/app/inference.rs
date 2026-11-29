//! Inferred links: a model matches a session to the open PR or issue it is about, when nothing
//! in the session says so outright. Inferred links show in Linked and in a focus, marked as
//! guesses, and never decide an agent's group or a row's badge.

use super::App;
use crate::agents::{now_secs, Agent};
use crate::gh::{Item, Kind};
use crate::judge::{Answer, Choice, Kind as QKind, Question};
use crate::judgments::{self, Job, Outcome, Work};
use std::collections::{HashMap, HashSet};

/// Sessions idle for longer than this are not matched.
const WINDOW_SECS: u64 = 14 * 86_400;
/// Options offered besides "none".
const MAX_CANDIDATES: usize = 12;
/// The chosen item needs at least this probability, and "none" less than `MAX_NONE`.
const MIN_PICK: f64 = 0.6;
const MAX_NONE: f64 = 0.3;

const NONE: &str = "none";

/// A link a model chose, with how sure it was.
#[derive(Debug, Clone, PartialEq)]
pub struct Inferred {
    pub item_id: String,
    pub p: f64,
}

pub fn link_key(agent_id: &str) -> String {
    format!("link:{agent_id}")
}

const STOP: [&str; 24] = [
    "this", "that", "with", "from", "into", "have", "will", "your", "what", "when", "then", "than",
    "there", "their", "about", "please", "should", "would", "could", "need", "also", "make",
    "just", "like",
];

fn words(text: &str) -> HashSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 4)
        .map(str::to_lowercase)
        .filter(|w| !STOP.contains(&w.as_str()))
        .collect()
}

fn clip(s: &str, n: usize) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(n)
        .collect()
}

fn latest_reply(a: &Agent) -> String {
    a.thread
        .iter()
        .rev()
        .find(|t| t.role == "assistant")
        .map(|t| t.text.as_str())
        .or(a.summary.as_deref())
        .map(|t| clip(t, 400))
        .unwrap_or_default()
}

fn dir_name(a: &Agent) -> String {
    a.cwd
        .as_ref()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The open PRs and issues worth offering for a session: those in a repo it worked in, or whose
/// title shares words with what it says. Best first, at most `MAX_CANDIDATES`.
fn shortlist<'a>(a: &Agent, items: &[(&'a Item, HashSet<String>)]) -> Vec<&'a Item> {
    let text = format!(
        "{} {} {} {} {}",
        a.prompt,
        latest_reply(a),
        a.summary.as_deref().unwrap_or(""),
        a.origin.repo,
        a.branch.as_deref().unwrap_or("")
    );
    let lower = text.to_lowercase();
    let have = words(&text);
    let dir = dir_name(a).to_lowercase();
    let mut scored: Vec<(usize, &Item)> = items
        .iter()
        .filter_map(|(i, title_words)| {
            let repo = i.repo.to_lowercase();
            let in_repo = (!a.origin.repo_full.is_empty() && a.origin.repo_full == i.repo_full)
                || (!dir.is_empty() && dir == repo)
                || (repo.len() >= 4
                    && i.source == crate::gh::Source::Github
                    && lower.contains(&repo));
            let overlap = title_words.intersection(&have).count();
            let ok = overlap >= 2 || (in_repo && overlap >= 1);
            ok.then_some((overlap * 2 + usize::from(in_repo) * 3, *i))
        })
        .collect();
    scored.sort_by(|x, y| {
        y.0.cmp(&x.0)
            .then_with(|| y.1.updated_at.cmp(&x.1.updated_at))
    });
    scored
        .into_iter()
        .take(MAX_CANDIDATES)
        .map(|(_, i)| i)
        .collect()
}

fn describe(i: &Item) -> String {
    let what = if i.kind == Kind::Pr { "PR" } else { "issue" };
    format!("{what} {}: {}", i.short(), clip(&i.title, 120))
}

fn link_job(a: &Agent, cands: &[&Item]) -> Job {
    let first = clip(&a.prompt, 500);
    let latest = latest_reply(a);
    let input = format!(
        "Coding-agent session in directory {:?}, branch {:?}.\nFirst message: {first}\nLatest reply: {latest}",
        dir_name(a),
        a.branch.as_deref().unwrap_or("")
    );
    let mut choices: Vec<Choice> = cands
        .iter()
        .map(|i| Choice {
            value: i.id.clone(),
            description: describe(i),
        })
        .collect();
    choices.push(Choice {
        value: NONE.into(),
        description: "none of these".into(),
    });
    let listing: String = choices.iter().map(|c| c.description.as_str()).collect();
    Job {
        key: link_key(&a.id),
        hash: judgments::hash(&["link", &first, &latest, &listing]),
        work: Work::Decide {
            input,
            questions: vec![Question {
                name: "link".into(),
                instructions: "Which pull request or issue is this session working on? Answer none unless one clearly matches.".into(),
                kind: QKind::Pick(choices),
            }],
        },
    }
}

/// The item a saved answer picked, when the model was sure enough.
pub fn accept(outcome: &Outcome) -> Option<Inferred> {
    let Outcome::Answers(answers) = outcome else {
        return None;
    };
    let a = answers.first()?;
    let Answer::Pick { choice, .. } = a else {
        return None;
    };
    let p = a.probability_of(choice)?;
    let none = a.probability_of(NONE).unwrap_or(0.0);
    (choice != NONE && p >= MIN_PICK && none < MAX_NONE).then(|| Inferred {
        item_id: choice.clone(),
        p,
    })
}

impl App {
    /// Whether the session has a link that does not depend on a model.
    fn has_certain_link(&self, a: &Agent) -> bool {
        let l = self.certain_links_of_agent(a);
        !l.issues.is_empty() || !l.prs.is_empty()
    }

    /// Reads the saved matches, and asks for the sessions that have none for their current inputs.
    pub fn refresh_inferred(&mut self) {
        if self.demo {
            return;
        }
        if !self.judge_on() {
            self.inferred.clear();
            return;
        }
        let now = now_secs();
        let mut jobs = vec![];
        let mut found: HashMap<String, Inferred> = HashMap::new();
        let items: Vec<(&Item, HashSet<String>)> = self
            .prs
            .iter()
            .chain(&self.issues)
            .filter(|i| i.gone.is_none())
            .map(|i| (i, words(&i.title)))
            .collect();
        for a in self.agents.iter().filter(|a| !a.archived) {
            if a.age_secs(now) > WINDOW_SECS || self.has_certain_link(a) {
                continue;
            }
            let cands = shortlist(a, &items);
            if cands.is_empty() {
                continue;
            }
            let job = link_job(a, &cands);
            if let Some(out) = self.judged(&job.key, &job.hash) {
                if let Some(inf) = accept(out) {
                    if cands.iter().any(|c| c.id == inf.item_id) {
                        found.insert(a.id.clone(), inf);
                    }
                }
            } else {
                jobs.push(job);
            }
        }
        drop(items);
        self.inferred = found;
        self.submit_jobs(jobs);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::Origin;

    fn agent(prompt: &str) -> Agent {
        let origin = Origin {
            item_id: String::new(),
            repo: "svp-infra".into(),
            repo_full: "o/svp-infra".into(),
            number: 0,
            is_pr: false,
            url: String::new(),
        };
        Agent::new(
            "s1".into(),
            "claude".into(),
            prompt.into(),
            origin,
            "/tmp/x".into(),
            1,
        )
    }

    fn pr(n: u64, title: &str) -> Item {
        let mut i = Item::sample_issue();
        i.id = format!("pr{n}");
        i.kind = Kind::Pr;
        i.number = n;
        i.title = title.into();
        i.repo = "svp-infra".into();
        i.repo_full = "o/svp-infra".into();
        i
    }

    fn tokenized(items: &[Item]) -> Vec<(&Item, HashSet<String>)> {
        items.iter().map(|i| (i, words(&i.title))).collect()
    }

    #[test]
    fn the_shortlist_offers_items_that_share_words_and_drops_the_rest() {
        let a = agent("upgrade the bedrock quota alarm thresholds");
        let items = vec![
            pr(1, "Raise bedrock quota alarm thresholds"),
            pr(2, "Pin the install step"),
            pr(3, "Bedrock docs"),
        ];
        let got: Vec<u64> = shortlist(&a, &tokenized(&items))
            .iter()
            .map(|i| i.number)
            .collect();
        assert_eq!(
            got,
            [1, 3],
            "#3 shares one word and the repo; #2 shares nothing"
        );
    }

    #[test]
    fn at_most_twelve_candidates_are_offered() {
        let a = agent("bedrock quota alarm");
        let items: Vec<Item> = (1..=30)
            .map(|n| pr(n, "bedrock quota alarm thing"))
            .collect();
        assert_eq!(shortlist(&a, &tokenized(&items)).len(), MAX_CANDIDATES);
    }

    #[test]
    fn a_pick_counts_only_when_it_is_confident_and_none_is_unlikely() {
        let pick = |choice: &str, p1: f64, none: f64| {
            Outcome::Answers(vec![Answer::Pick {
                choice: choice.into(),
                probabilities: vec![("pr1".into(), p1), (NONE.into(), none)],
            }])
        };
        assert_eq!(accept(&pick("pr1", 0.8, 0.1)).unwrap().item_id, "pr1");
        assert!(accept(&pick("pr1", 0.5, 0.1)).is_none(), "not sure enough");
        assert!(
            accept(&pick("pr1", 0.71, 0.26 + 0.05)).is_none(),
            "none is too likely"
        );
        assert!(accept(&pick(NONE, 0.1, 0.9)).is_none());
        assert!(accept(&Outcome::Text("x".into())).is_none());
    }

    #[test]
    fn the_job_changes_when_the_candidates_change() {
        let a = agent("bedrock quota alarm");
        let one = [pr(1, "bedrock quota alarm")];
        let two = [pr(1, "bedrock quota alarm"), pr(2, "bedrock quota alarm 2")];
        let h1 = link_job(&a, &one.iter().collect::<Vec<_>>()).hash;
        let h2 = link_job(&a, &two.iter().collect::<Vec<_>>()).hash;
        assert_ne!(h1, h2);
    }
}
