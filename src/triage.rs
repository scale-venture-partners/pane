//! Ordering and searching long issue lists: what needs attention first, which items are stale,
//! the views that group them, and the `key:value` search terms.

use crate::gh::{Item, Source};
use chrono::{DateTime, Utc};

/// Workflow facts about an issue that GitHub's list does not carry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Triage {
    /// The tracker's state name, such as `In Progress`; empty for GitHub.
    pub state: String,
    /// `triage`, `backlog`, `unstarted` or `started`; empty for GitHub.
    pub stage: String,
    /// Linear's numbering: 0 none, 1 urgent, 2 high, 3 medium, 4 low.
    pub priority: u8,
    /// Who it is assigned to; empty when nobody.
    pub assignee: String,
}

/// Untouched this long, an unstarted item is stale.
const STALE_DAYS: i64 = 30;

/// How the issues column groups and orders its rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum View {
    /// Most in need of a look first, stale items hidden.
    #[default]
    Attention,
    /// By team or repo.
    Team,
    /// By workflow state.
    State,
    Priority,
    /// Newest first, one list.
    Recent,
}

impl View {
    pub const ALL: [View; 5] = [
        View::Attention,
        View::Team,
        View::State,
        View::Priority,
        View::Recent,
    ];

    pub fn next(self) -> View {
        let i = Self::ALL.iter().position(|v| *v == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }

    pub fn name(self) -> &'static str {
        match self {
            View::Attention => "attention",
            View::Team => "team",
            View::State => "state",
            View::Priority => "priority",
            View::Recent => "recent",
        }
    }

    pub fn from_name(s: &str) -> Option<View> {
        Self::ALL.into_iter().find(|v| v.name() == s)
    }
}

/// What the search and the scores need to know about an item beyond its own fields.
#[derive(Debug, Clone, Copy)]
pub struct Ctx {
    pub now: DateTime<Utc>,
    pub mine: bool,
    pub linked: bool,
    /// An agent working on it is waiting for the user.
    pub waiting: bool,
    /// The model-judged kind, when there is one.
    pub kind: Option<&'static str>,
}

fn age_days(i: &Item, now: DateTime<Utc>) -> i64 {
    (now - i.updated_at).num_days().max(0)
}

pub fn is_stale(i: &Item, c: &Ctx) -> bool {
    let idle = !matches!(i.triage.stage.as_str(), "started");
    idle && !c.linked && !c.waiting && age_days(i, c.now) >= STALE_DAYS
}

/// Higher means look sooner.
pub fn attention(i: &Item, c: &Ctx) -> i32 {
    let mut s = 0;
    if c.waiting {
        s += 50;
    }
    if c.mine {
        s += 10;
    }
    s += match i.triage.stage.as_str() {
        "started" => 30,
        "triage" => 20,
        "unstarted" => 10,
        "backlog" => 0,
        _ => 10,
    };
    s += match i.triage.priority {
        1 => 25,
        2 => 18,
        3 => 10,
        4 => 4,
        _ => 0,
    };
    if c.linked {
        s += 15;
    }
    s += match age_days(i, c.now) {
        0..=1 => 20,
        2..=6 => 12,
        7..=29 => 5,
        _ => 0,
    };
    s
}

/// The band a score falls in, as a sort rank and a header.
pub fn band(score: i32) -> (u8, &'static str) {
    match score {
        60.. => (0, "Needs a look"),
        30..=59 => (1, "Active"),
        _ => (2, "Everything else"),
    }
}

pub fn stage_group(i: &Item) -> (u8, &'static str) {
    match i.triage.stage.as_str() {
        "started" => (0, "In progress"),
        "unstarted" => (1, "Todo"),
        "triage" => (2, "Triage"),
        "backlog" => (3, "Backlog"),
        _ => (1, "Open"),
    }
}

pub fn priority_group(i: &Item) -> (u8, &'static str) {
    match i.triage.priority {
        1 => (0, "Urgent"),
        2 => (1, "High"),
        3 => (2, "Medium"),
        4 => (3, "Low"),
        _ => (4, "No priority"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Is {
    Linked,
    Mine,
    Stale,
    Draft,
}

#[derive(Debug, Clone, PartialEq)]
enum Pred {
    State(String),
    Team(String),
    Repo(String),
    Label(String),
    Assignee(String),
    Priority(u8),
    Is(Is),
    Kind(String),
    /// Newer than (`<`) or older than (`>`) this many seconds.
    Age(bool, i64),
    Word(String),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Query {
    preds: Vec<(bool, Pred)>,
}

fn parse_age(v: &str) -> Option<(bool, i64)> {
    let newer = v.starts_with('<');
    if !newer && !v.starts_with('>') {
        return None;
    }
    let rest = &v[1..];
    let unit = rest.chars().last()?;
    let n: i64 = rest[..rest.len() - unit.len_utf8()].parse().ok()?;
    let secs = match unit {
        'm' => 60,
        'h' => 3600,
        'd' => 86_400,
        'w' => 7 * 86_400,
        _ => return None,
    };
    Some((newer, n * secs))
}

fn parse_priority(v: &str) -> Option<u8> {
    match v {
        "none" | "0" => Some(0),
        "urgent" | "1" => Some(1),
        "high" | "2" => Some(2),
        "medium" | "med" | "3" => Some(3),
        "low" | "4" => Some(4),
        _ => None,
    }
}

impl Query {
    /// Splits `text` into terms; the second value lists terms that were not understood.
    pub fn parse(text: &str) -> (Query, Vec<String>) {
        let mut q = Query::default();
        let mut bad = vec![];
        for raw in text.split_whitespace() {
            let (neg, tok) = match raw.strip_prefix('-') {
                Some(t) if t.contains(':') => (true, t),
                _ => (false, raw),
            };
            let Some((key, val)) = tok.split_once(':') else {
                q.preds.push((false, Pred::Word(raw.to_lowercase())));
                continue;
            };
            let val = val.to_lowercase();
            let pred = match key.to_lowercase().as_str() {
                "state" | "stage" if !val.is_empty() => Some(Pred::State(val)),
                "team" if !val.is_empty() => Some(Pred::Team(val)),
                "repo" if !val.is_empty() => Some(Pred::Repo(val)),
                "label" if !val.is_empty() => Some(Pred::Label(val)),
                "assignee" if !val.is_empty() => Some(Pred::Assignee(val)),
                "kind" if !val.is_empty() => Some(Pred::Kind(val)),
                "priority" => parse_priority(&val).map(Pred::Priority),
                "age" => parse_age(&val).map(|(n, s)| Pred::Age(n, s)),
                "is" => match val.as_str() {
                    "linked" => Some(Pred::Is(Is::Linked)),
                    "mine" => Some(Pred::Is(Is::Mine)),
                    "stale" => Some(Pred::Is(Is::Stale)),
                    "draft" => Some(Pred::Is(Is::Draft)),
                    _ => None,
                },
                _ => None,
            };
            match pred {
                Some(p) => q.preds.push((neg, p)),
                None => bad.push(raw.to_string()),
            }
        }
        (q, bad)
    }

    pub fn matches(&self, i: &Item, c: &Ctx, viewer: Option<&str>) -> bool {
        self.preds
            .iter()
            .all(|(neg, p)| p.test(i, c, viewer) != *neg)
    }
}

impl Pred {
    fn test(&self, i: &Item, c: &Ctx, viewer: Option<&str>) -> bool {
        let has = |hay: &str, needle: &str| hay.to_lowercase().contains(needle);
        match self {
            Pred::State(v) => {
                if i.triage.state.is_empty() && i.triage.stage.is_empty() {
                    v == "open"
                } else {
                    has(&i.triage.state, v) || has(&i.triage.stage, v)
                }
            }
            Pred::Team(v) => i.repo.to_lowercase() == *v,
            Pred::Repo(v) => has(&i.repo_full, v) || has(&i.repo, v),
            Pred::Label(v) => i.labels.iter().any(|l| has(&l.name, v)),
            Pred::Assignee(v) => {
                if v == "me" {
                    c.mine
                } else if v == "none" {
                    i.source == Source::Linear && i.triage.assignee.is_empty()
                } else {
                    has(&i.triage.assignee, v)
                        || (i.source == Source::Github && has(&i.author, v))
                        || viewer.is_some_and(|me| v == "me" && me == i.author)
                }
            }
            Pred::Kind(v) => c.kind == Some(v.as_str()),
            Pred::Priority(p) => i.triage.priority == *p,
            Pred::Is(Is::Linked) => c.linked,
            Pred::Is(Is::Mine) => c.mine,
            Pred::Is(Is::Stale) => is_stale(i, c),
            Pred::Is(Is::Draft) => i.draft,
            Pred::Age(newer, secs) => {
                let age = (c.now - i.updated_at).num_seconds();
                if *newer {
                    age < *secs
                } else {
                    age > *secs
                }
            }
            Pred::Word(w) => {
                let labels: Vec<&str> = i.labels.iter().map(|l| l.name.as_str()).collect();
                format!(
                    "{} {} {} {} #{} {}",
                    i.title,
                    i.repo_full,
                    i.author,
                    i.ident,
                    i.number,
                    labels.join(" ")
                )
                .to_lowercase()
                .contains(w)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn item(stage: &str, priority: u8, days: i64) -> Item {
        let mut i = Item::sample_issue();
        i.triage = Triage {
            state: "In Progress".into(),
            stage: stage.into(),
            priority,
            assignee: "Will".into(),
        };
        i.updated_at = Utc::now() - Duration::days(days);
        i
    }

    fn ctx(mine: bool, linked: bool) -> Ctx {
        Ctx {
            now: Utc::now(),
            mine,
            linked,
            waiting: false,
            kind: None,
        }
    }

    #[test]
    fn started_urgent_recent_work_outranks_an_old_backlog_item() {
        let hot = attention(&item("started", 1, 0), &ctx(true, true));
        let cold = attention(&item("backlog", 0, 90), &ctx(true, false));
        assert!(hot >= 60 && cold < 30, "{hot} {cold}");
        assert_eq!(band(hot).0, 0);
        assert_eq!(band(cold).0, 2);
    }

    #[test]
    fn only_idle_unlinked_old_items_are_stale() {
        let old = item("backlog", 0, 60);
        assert!(is_stale(&old, &ctx(false, false)));
        assert!(
            is_stale(&old, &ctx(true, false)),
            "an old backlog item of mine is stale"
        );
        assert!(!is_stale(&old, &ctx(false, true)), "linked is never stale");
        assert!(!is_stale(&item("started", 0, 60), &ctx(false, false)));
        assert!(!is_stale(&item("backlog", 0, 3), &ctx(false, false)));
    }

    #[test]
    fn query_terms_filter_by_field() {
        let (q, bad) = Query::parse("state:progress priority:high is:linked age:<7d login");
        assert!(bad.is_empty());
        let mut i = item("started", 2, 2);
        i.title = "Fix login".into();
        assert!(q.matches(&i, &ctx(false, true), None));
        assert!(!q.matches(&i, &ctx(false, false), None), "not linked");
        i.triage.priority = 3;
        assert!(!q.matches(&i, &ctx(false, true), None), "wrong priority");
    }

    #[test]
    fn a_minus_negates_and_age_compares_both_ways() {
        let i = item("backlog", 0, 40);
        let (q, _) = Query::parse("-is:linked age:>30d");
        assert!(q.matches(&i, &ctx(false, false), None));
        let (q, _) = Query::parse("age:<7d");
        assert!(!q.matches(&i, &ctx(false, false), None));
    }

    #[test]
    fn assignee_me_means_mine() {
        let i = item("started", 0, 1);
        let (q, _) = Query::parse("assignee:me");
        assert!(q.matches(&i, &ctx(true, false), None));
        assert!(!q.matches(&i, &ctx(false, false), None));
    }

    #[test]
    fn terms_that_are_not_understood_are_reported() {
        let (_, bad) = Query::parse("foo:bar priority:huge age:7d is:nice state: ok");
        assert_eq!(
            bad,
            ["foo:bar", "priority:huge", "age:7d", "is:nice", "state:"]
        );
    }

    #[test]
    fn views_cycle_and_round_trip_by_name() {
        let mut v = View::Attention;
        for _ in 0..View::ALL.len() {
            assert_eq!(View::from_name(v.name()), Some(v));
            v = v.next();
        }
        assert_eq!(v, View::Attention);
    }
}
