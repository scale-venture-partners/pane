//! Sessions started outside pane, read from each CLI's own store so they appear beside pane's runs.
//!
//! Claude Code is read through `claude agents --json`; Codex and pi are read from their session
//! files. Anything unreadable is skipped, and a CLI that is missing contributes nothing.

use crate::agents::{now_secs, Agent, Origin, State, Turn};
use crate::config::Config;
use crate::runner;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::BufRead;
use std::path::{Path, PathBuf};

/// A run that was last written to this recently is taken to be still going.
const ACTIVE_SECS: u64 = 180;
/// How many messages of a conversation are kept, and how much of each.
const MAX_TURNS: usize = 8;
const TURN_CHARS: usize = 4000;
/// How much of the end of a transcript is read.
const TAIL_BYTES: u64 = 512 * 1024;

/// A session as found in a store, before it is matched to a repository.
#[derive(Debug)]
pub struct Raw {
    pub backend: String,
    pub id: String,
    pub cwd: PathBuf,
    pub started: u64,
    /// Last activity; equal to `started` when the store does not say.
    pub updated: u64,
    pub state: State,
    pub title: String,
    pub summary: Option<String>,
    pub source: PathBuf,
    /// The id of the transcript file, for stores that name files by it.
    pub session: Option<String>,
    pub turns: Vec<Turn>,
    /// `owner/name` and branch when the source says them; otherwise they come from `cwd`.
    pub repo_full: Option<String>,
    pub branch: Option<String>,
}

/// The whole conversation, for the session on screen: more messages, each kept longer.
const FULL_TURNS: usize = 2000;
const FULL_TURN_CHARS: usize = 30_000;
const FULL_TAIL_BYTES: u64 = 64 * 1024 * 1024;

thread_local! {
    /// How many messages `push_turn` keeps and how much of each; the list view keeps few.
    static LIMITS: std::cell::Cell<(usize, usize)> =
        const { std::cell::Cell::new((MAX_TURNS, TURN_CHARS)) };
}

/// Adds a message to a conversation, keeping only the last few.
fn push_turn(turns: &mut Vec<Turn>, role: &str, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    let (max_turns, max_chars) = LIMITS.with(std::cell::Cell::get);
    let text: String = text.chars().take(max_chars).collect();
    turns.push(Turn {
        role: role.into(),
        text,
    });
    if turns.len() > max_turns {
        turns.remove(0);
    }
}

/// Runs `f` with the limits of a whole-conversation read, on this thread only.
fn with_full_limits<T>(f: impl FnOnce() -> T) -> T {
    let before = LIMITS.with(|l| l.replace((FULL_TURNS, FULL_TURN_CHARS)));
    let out = f();
    LIMITS.with(|l| l.set(before));
    out
}

/// A session's whole conversation, read from its own transcript file. Sources that give the
/// conversation inline (custom ones) have nothing to read here.
pub fn full_thread(backend: &str, path: &Path) -> Vec<Turn> {
    with_full_limits(|| match backend {
        "claude" => claude_turns_in(path, FULL_TAIL_BYTES),
        "codex" => parse_codex_file(path, now_secs(), Path::new(""))
            .map(|r| r.turns)
            .unwrap_or_default(),
        "pi" => parse_pi_file(path, now_secs(), Path::new(""))
            .map(|r| r.turns)
            .unwrap_or_default(),
        _ => vec![],
    })
}

fn text_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Array(parts) => {
            let t: Vec<&str> = parts
                .iter()
                .filter(|p| {
                    matches!(
                        p["type"].as_str(),
                        Some("text" | "input_text" | "output_text")
                    )
                })
                .filter_map(|p| p["text"].as_str())
                .collect();
            (!t.is_empty()).then(|| t.join("\n"))
        }
        _ => None,
    }
}

/// The first user message that is a real request rather than injected context.
fn is_request(text: &str) -> bool {
    let t = text.trim_start();
    !t.is_empty() && !t.starts_with('<') && !t.starts_with("# AGENTS.md")
}

fn one_line(s: &str, max: usize) -> String {
    let joined = s.split_whitespace().collect::<Vec<_>>().join(" ");
    crate::ui::truncate(&joined, max)
}

fn mtime_secs(path: &Path) -> Option<u64> {
    std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

fn parse_time(s: &str) -> Option<u64> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.timestamp().max(0) as u64)
}

/// Sessions from the JSON that `claude agents --json --all` prints.
pub fn parse_claude(text: &str) -> Result<Vec<Raw>, String> {
    let list: Vec<Value> = serde_json::from_str(text).map_err(|e| format!("bad JSON: {e}"))?;
    Ok(list
        .iter()
        .filter_map(|s| {
            let id = s["id"].as_str()?;
            let started = s["startedAt"].as_u64()? / 1000;
            let state = match s["state"].as_str() {
                Some("working") => State::Running,
                Some("blocked") => State::NeedsInput,
                Some("stopped") => State::Failed,
                _ => State::Done,
            };
            Some(Raw {
                backend: "claude".into(),
                id: format!("claude:{id}"),
                cwd: PathBuf::from(s["cwd"].as_str().unwrap_or("")),
                started,
                updated: started,
                state,
                title: s["name"].as_str().unwrap_or("claude session").to_string(),
                summary: None,
                source: PathBuf::new(),
                session: s["sessionId"].as_str().map(str::to_string),
                turns: vec![],
                repo_full: None,
                branch: None,
            })
        })
        .collect())
}

/// The last messages of a Claude Code transcript (`<project>/<session>.jsonl`), read from the end
/// of the file. Injected context, tool results and sub-agent chatter are left out.
pub fn claude_turns(path: &Path) -> Vec<Turn> {
    claude_turns_in(path, TAIL_BYTES)
}

/// As `claude_turns`, reading at most the last `tail_bytes` of the file.
fn claude_turns_in(path: &Path, tail_bytes: u64) -> Vec<Turn> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else {
        return vec![];
    };
    let len = f.metadata().map_or(0, |m| m.len());
    let start = len.saturating_sub(tail_bytes);
    let mut bytes = vec![];
    if f.seek(SeekFrom::Start(start)).is_err() || f.read_to_end(&mut bytes).is_err() {
        return vec![];
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut turns = vec![];
    for line in text.lines().skip(usize::from(start > 0)) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if v["isSidechain"] == true || v["isMeta"] == true {
            continue;
        }
        let role = match v["type"].as_str() {
            Some("user") => "user",
            Some("assistant") => "assistant",
            _ => continue,
        };
        let Some(body) = text_of(&v["message"]["content"]) else {
            continue;
        };
        if role == "user" && !is_request(&body) {
            continue;
        }
        push_turn(&mut turns, role, &body);
    }
    turns
}

/// Maps transcript file names to paths for every project under `<claude dir>/projects`.
fn claude_transcripts(claude_dir: &Path) -> HashMap<String, PathBuf> {
    let mut out = HashMap::new();
    for project in dirs_in(&claude_dir.join("projects")) {
        let Ok(files) = std::fs::read_dir(&project) else {
            continue;
        };
        for f in files.flatten().map(|e| e.path()) {
            if f.extension().is_some_and(|x| x == "jsonl") {
                if let Some(stem) = f.file_stem().and_then(|s| s.to_str()) {
                    out.insert(stem.to_string(), f.clone());
                }
            }
        }
    }
    out
}

/// Dates each Claude Code session by its transcript's last write, drops the ones untouched since
/// `since`, and reads the end of the conversation of those that remain.
#[cfg(test)]
fn enrich_claude(raws: Vec<Raw>, claude_dir: &Path, since: u64) -> Vec<Raw> {
    enrich_claude_with(raws, claude_dir, since, &HashSet::new())
}

/// As `enrich_claude`, but sessions whose id is in `keep` stay however old they are.
fn enrich_claude_with(
    raws: Vec<Raw>,
    claude_dir: &Path,
    since: u64,
    keep: &HashSet<String>,
) -> Vec<Raw> {
    let index = claude_transcripts(claude_dir);
    raws.into_iter()
        .filter_map(|mut r| {
            if let Some(path) = r.session.as_ref().and_then(|s| index.get(s)) {
                r.updated = mtime_secs(path).unwrap_or(r.started).max(r.started);
                r.source = path.clone();
            }
            if r.updated < since && !keep.contains(&r.id) {
                return None;
            }
            if r.source.as_os_str().is_empty() {
                return Some(r);
            }
            r.turns = claude_turns(&r.source);
            r.summary = r
                .turns
                .iter()
                .rev()
                .find(|t| t.role == "assistant")
                .map(|t| t.text.clone());
            Some(r)
        })
        .collect()
}

/// Sessions from a custom source: a JSON array of objects with `id`, `name`, `state` (`working`,
/// `blocked`, `done`, `stopped` or `failed`) and `startedAt` in milliseconds, and optionally
/// `updatedAt` (ms), `cwd`, `repo` (`owner/name`), `branch`, `summary` and `thread` (a list of
/// `{role, text}`).
pub fn parse_source(backend: &str, text: &str) -> Result<Vec<Raw>, String> {
    let list: Vec<Value> = serde_json::from_str(text).map_err(|e| format!("bad JSON: {e}"))?;
    Ok(list
        .iter()
        .filter_map(|s| {
            let id = s["id"].as_str()?;
            let started = s["startedAt"].as_u64()? / 1000;
            let state = match s["state"].as_str() {
                Some("working" | "running") => State::Running,
                Some("blocked" | "needs_input") => State::NeedsInput,
                Some("stopped" | "failed") => State::Failed,
                _ => State::Done,
            };
            let mut turns = vec![];
            for t in s["thread"].as_array().into_iter().flatten() {
                if let (Some(role), Some(text)) = (t["role"].as_str(), t["text"].as_str()) {
                    push_turn(
                        &mut turns,
                        if role == "user" { "user" } else { "assistant" },
                        text,
                    );
                }
            }
            Some(Raw {
                backend: backend.to_string(),
                id: format!("{backend}:{id}"),
                cwd: PathBuf::from(s["cwd"].as_str().unwrap_or("")),
                started,
                updated: s["updatedAt"]
                    .as_u64()
                    .map_or(started, |u| (u / 1000).max(started)),
                state,
                title: one_line(s["name"].as_str().unwrap_or("session"), 200),
                summary: s["summary"].as_str().map(str::to_string),
                source: PathBuf::new(),
                session: None,
                turns,
                repo_full: s["repo"].as_str().map(str::to_string),
                branch: s["branch"].as_str().map(str::to_string),
            })
        })
        .collect())
}

fn custom_sessions(backend: &str, command: &[String]) -> Result<Vec<Raw>, String> {
    let Some((program, args)) = command.split_first() else {
        return Ok(vec![]);
    };
    let out = std::process::Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("{backend}: could not run `{program}`: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "{backend} source failed: {}",
            err.lines().next().unwrap_or("no output")
        ));
    }
    parse_source(backend, &String::from_utf8_lossy(&out.stdout))
        .map_err(|e| format!("{backend} source: {e}"))
}

fn claude_sessions() -> Result<Vec<Raw>, String> {
    if !runner::on_path("claude") {
        return Ok(vec![]);
    }
    let out = std::process::Command::new("claude")
        .args(["agents", "--json", "--all"])
        .output()
        .map_err(|e| format!("claude agents: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "claude agents failed: {}",
            err.lines().next().unwrap_or("no output")
        ));
    }
    parse_claude(&String::from_utf8_lossy(&out.stdout)).map_err(|e| format!("claude agents: {e}"))
}

/// One Codex rollout file. Pane's own runs and Codex's internal reviewer sessions are skipped.
fn parse_codex_file(path: &Path, mtime: u64, skip_under: &Path) -> Option<Raw> {
    let file = std::fs::File::open(path).ok()?;
    let mut meta: Option<Value> = None;
    let mut title: Option<String> = None;
    let mut running = false;
    let mut summary: Option<String> = None;
    let mut turns: Vec<Turn> = vec![];
    for line in std::io::BufReader::new(file).lines() {
        let Ok(line) = line else { break };
        let wanted = line.contains("\"session_meta\"")
            || line.contains("\"role\":\"assistant\"")
            || line.contains("\"task_started\"")
            || line.contains("\"task_complete\"")
            || line.contains("\"role\":\"user\"")
            || line.contains("\"user_message\"");
        if !wanted {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let p = &v["payload"];
        match (v["type"].as_str(), p["type"].as_str()) {
            (Some("session_meta"), _) => meta = Some(p.clone()),
            (Some("event_msg"), Some("task_started")) => running = true,
            (Some("event_msg"), Some("task_complete")) => {
                running = false;
                summary = p["last_agent_message"].as_str().map(str::to_string);
            }
            (Some("event_msg"), Some("user_message")) if title.is_none() => {
                title = p["message"]
                    .as_str()
                    .filter(|t| is_request(t))
                    .map(str::to_string);
            }
            (Some("response_item"), Some("message")) => {
                let role = p["role"].as_str().unwrap_or("");
                if let Some(text) = text_of(&p["content"]) {
                    if role == "user" && is_request(&text) {
                        if title.is_none() {
                            title = Some(text.clone());
                        }
                        push_turn(&mut turns, "user", &text);
                    } else if role == "assistant" {
                        push_turn(&mut turns, "assistant", &text);
                    }
                }
            }
            _ => {}
        }
    }
    let meta = meta?;
    if meta["source"].get("subagent").is_some() {
        return None;
    }
    let cwd = PathBuf::from(meta["cwd"].as_str()?);
    if cwd.starts_with(skip_under) {
        return None;
    }
    let started = meta["timestamp"]
        .as_str()
        .and_then(parse_time)
        .unwrap_or(mtime);
    let active = running && now_secs().saturating_sub(mtime) < ACTIVE_SECS;
    Some(Raw {
        backend: "codex".into(),
        id: format!("codex:{}", meta["id"].as_str()?),
        cwd,
        started,
        updated: mtime.max(started),
        state: if active { State::Running } else { State::Done },
        title: one_line(&title.unwrap_or_else(|| "codex session".into()), 200),
        summary,
        source: path.to_path_buf(),
        session: None,
        turns,
        repo_full: None,
        branch: None,
    })
}

fn dirs_in(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect()
        })
        .unwrap_or_default()
}

/// Codex sessions modified since `since`, from `<root>/sessions/YYYY/MM/DD/rollout-*.jsonl`.
#[cfg(test)]
pub fn read_codex(root: &Path, since: u64, skip_under: &Path) -> Vec<Raw> {
    read_codex_with(root, since, skip_under, &HashSet::new())
}

/// Whether a session file belongs to one of the ids in `keep`: both CLIs put the session's uuid
/// in the file name.
fn is_kept(file_name: &str, keep: &HashSet<String>) -> bool {
    keep.iter()
        .filter_map(|id| id.split_once(':').map(|(_, u)| u))
        .any(|uuid| !uuid.is_empty() && file_name.contains(uuid))
}

/// As `read_codex`, but files of the sessions in `keep` are read however old they are.
pub fn read_codex_with(
    root: &Path,
    since: u64,
    skip_under: &Path,
    keep: &HashSet<String>,
) -> Vec<Raw> {
    let mut out = vec![];
    for y in dirs_in(&root.join("sessions")) {
        for m in dirs_in(&y) {
            for d in dirs_in(&m) {
                let Ok(files) = std::fs::read_dir(&d) else {
                    continue;
                };
                for f in files.flatten().map(|e| e.path()) {
                    let name = f.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    if !(name.starts_with("rollout-") && name.ends_with(".jsonl")) {
                        continue;
                    }
                    let Some(mt) = mtime_secs(&f).filter(|t| *t >= since || is_kept(name, keep))
                    else {
                        continue;
                    };
                    out.extend(parse_codex_file(&f, mt, skip_under));
                }
            }
        }
    }
    out
}

/// One pi session file.
fn parse_pi_file(path: &Path, mtime: u64, skip_under: &Path) -> Option<Raw> {
    let file = std::fs::File::open(path).ok()?;
    let mut head: Option<Value> = None;
    let mut title: Option<String> = None;
    let mut last_reply: Option<String> = None;
    let mut last_role = String::new();
    let mut turns: Vec<Turn> = vec![];
    for line in std::io::BufReader::new(file).lines() {
        let Ok(line) = line else { break };
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match v["type"].as_str() {
            Some("session") => head = Some(v),
            Some("message") => {
                let m = &v["message"];
                let role = m["role"].as_str().unwrap_or("");
                if role == "user" {
                    if let Some(t) = text_of(&m["content"]).filter(|t| is_request(t)) {
                        push_turn(&mut turns, "user", &t);
                        title.get_or_insert(t);
                    }
                }
                if role == "assistant" {
                    if let Some(t) = text_of(&m["content"]) {
                        push_turn(&mut turns, "assistant", &t);
                        last_reply = Some(t);
                    }
                }
                if role != "system" {
                    last_role = role.to_string();
                }
            }
            _ => {}
        }
    }
    let head = head?;
    let cwd = PathBuf::from(head["cwd"].as_str()?);
    if cwd.starts_with(skip_under) {
        return None;
    }
    let started = head["timestamp"]
        .as_str()
        .and_then(parse_time)
        .unwrap_or(mtime);
    let active = last_role != "assistant" && now_secs().saturating_sub(mtime) < ACTIVE_SECS;
    Some(Raw {
        backend: "pi".into(),
        id: format!("pi:{}", head["id"].as_str()?),
        cwd,
        started,
        updated: mtime.max(started),
        state: if active { State::Running } else { State::Done },
        title: one_line(&title.unwrap_or_else(|| "pi session".into()), 200),
        summary: last_reply,
        source: path.to_path_buf(),
        session: None,
        turns,
        repo_full: None,
        branch: None,
    })
}

/// Pi sessions modified since `since`, from `<root>/sessions/<project>/*.jsonl`.
#[cfg(test)]
pub fn read_pi(root: &Path, since: u64, skip_under: &Path) -> Vec<Raw> {
    read_pi_with(root, since, skip_under, &HashSet::new())
}

/// As `read_pi`, but files of the sessions in `keep` are read however old they are.
pub fn read_pi_with(
    root: &Path,
    since: u64,
    skip_under: &Path,
    keep: &HashSet<String>,
) -> Vec<Raw> {
    let mut out = vec![];
    for project in dirs_in(&root.join("sessions")) {
        let Ok(files) = std::fs::read_dir(&project) else {
            continue;
        };
        for f in files.flatten().map(|e| e.path()) {
            if f.extension().is_none_or(|x| x != "jsonl") {
                continue;
            }
            let name = f.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let Some(mt) = mtime_secs(&f).filter(|t| *t >= since || is_kept(name, keep)) else {
                continue;
            };
            out.extend(parse_pi_file(&f, mt, skip_under));
        }
    }
    out
}

/// Which repository and branch a session's directory belongs to.
#[derive(Clone, Default)]
struct GitInfo {
    repo: String,
    repo_full: String,
    branch: Option<String>,
}

fn git_out(dir: &Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

fn git_info(cwd: &Path, cache: &mut HashMap<PathBuf, GitInfo>) -> GitInfo {
    if let Some(g) = cache.get(cwd) {
        return g.clone();
    }
    let info = if cwd.is_dir() {
        let full = git_out(cwd, &["config", "--get", "remote.origin.url"])
            .and_then(|u| runner::repo_from_remote(&u));
        match full {
            Some(full) => GitInfo {
                repo: full.rsplit('/').next().unwrap_or(&full).to_string(),
                branch: git_out(cwd, &["branch", "--show-current"])
                    .filter(|b| b != "main" && b != "master"),
                repo_full: full,
            },
            None => GitInfo::default(),
        }
    } else {
        GitInfo::default()
    };
    cache.insert(cwd.to_path_buf(), info.clone());
    info
}

fn into_agent(r: Raw, mut g: GitInfo) -> Agent {
    if let Some(full) = r.repo_full.clone() {
        g.repo = full.rsplit('/').next().unwrap_or(&full).to_string();
        g.repo_full = full;
    }
    if r.branch.is_some() {
        g.branch = r.branch.clone();
    }
    let origin = Origin {
        item_id: String::new(),
        repo: g.repo,
        repo_full: g.repo_full,
        number: 0,
        is_pr: false,
        url: String::new(),
    };
    let session = r
        .session
        .clone()
        .or_else(|| r.id.split_once(':').map(|(_, s)| s.to_string()));
    let mut a = Agent::new(r.id, r.backend, r.title, origin, r.source, r.started);
    a.state = r.state;
    a.external = true;
    a.branch = g.branch;
    a.cwd = Some(r.cwd);
    a.thread = r.turns;
    a.session = session;
    a.finished_at = Some(r.updated.max(r.started));
    if r.state == State::Failed {
        a.error = Some("stopped".into());
    }
    // Only the title and the last reply count, so a passing mention long ago does not link a
    // session to an unrelated PR.
    let mut seen_text = a.prompt.clone();
    if let Some(text) = &r.summary {
        seen_text.push('\n');
        seen_text.push_str(text);
    }
    a.refs = crate::gh::url_refs(&seen_text);
    if let Some(text) = r.summary {
        a.report = runner::parse_report(&text).map(|(_, t)| t).or_else(|| {
            text.lines()
                .find(|l| !l.trim().is_empty())
                .map(str::to_string)
        });
        a.summary = Some(text);
    }
    a
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
}

/// Every session the installed CLIs know about: all that are going or waiting, finished ones
/// from the last `days` days, and any older ones in `keep` (the pinned ones). The second value lists sources that could not be read.
pub fn import(cfg: &Config, keep: &HashSet<String>) -> (Vec<Agent>, Vec<String>) {
    if !cfg.import_sessions {
        return (vec![], vec![]);
    }
    let since = now_secs().saturating_sub(cfg.import_days * 86_400);
    let skip = runner::state_dir().join("worktrees");
    let mut raws: Vec<Raw> = vec![];
    let mut errors = vec![];
    let claude_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".claude"));
    match claude_sessions() {
        Ok(list) => raws.extend(enrich_claude_with(list, &claude_dir, since, keep)),
        Err(e) => errors.push(e),
    }
    let codex_home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".codex"));
    raws.extend(read_codex_with(&codex_home, since, &skip, keep));
    let pi_dir = std::env::var_os("PI_CODING_AGENT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".pi/agent"));
    raws.extend(read_pi_with(&pi_dir, since, &skip, keep));
    for (name, src) in &cfg.sources {
        let backend = src.backend.clone().unwrap_or_else(|| name.clone());
        match custom_sessions(&backend, &src.command) {
            Ok(list) => raws.extend(
                list.into_iter()
                    .filter(|r| r.updated >= since || keep.contains(&r.id)),
            ),
            Err(e) => errors.push(e),
        }
    }
    raws.sort_by_key(|r| r.started);
    let mut cache = HashMap::new();
    let agents = raws
        .into_iter()
        .map(|r| {
            let g = git_info(&r.cwd, &mut cache);
            into_agent(r, g)
        })
        .collect();
    (agents, errors)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pane-sessions-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn claude_sessions_map_their_states() {
        let json = r#"[
          {"pid":1,"id":"aa","cwd":"/w","kind":"background","startedAt":1700000000000,"name":"fix the thing","state":"working"},
          {"id":"bb","cwd":"/w","startedAt":1700000100000,"name":"needs you","state":"blocked"},
          {"id":"cc","cwd":"/w","startedAt":1700000200000,"name":"finished","state":"done"},
          {"id":"dd","cwd":"/w","startedAt":1700000300000,"name":"killed","state":"stopped"},
          {"cwd":"/w","startedAt":1}
        ]"#;
        let raws = parse_claude(json).unwrap();
        let states: Vec<State> = raws.iter().map(|r| r.state).collect();
        assert_eq!(
            states,
            [
                State::Running,
                State::NeedsInput,
                State::Done,
                State::Failed
            ]
        );
        assert_eq!(raws[0].id, "claude:aa");
        assert_eq!(raws[0].started, 1_700_000_000);
        assert_eq!(raws[1].title, "needs you");
        assert!(parse_claude("not json").is_err());
    }

    fn write(dir: &Path, rel: &str, lines: &[&str]) -> PathBuf {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, lines.join("\n")).unwrap();
        p
    }

    fn codex_lines(cwd: &str, source: &str, complete: bool) -> Vec<String> {
        let mut v = vec![
            format!(r#"{{"type":"session_meta","payload":{{"id":"c1","timestamp":"2026-11-20T10:00:00Z","cwd":"{cwd}","source":{source}}}}}"#),
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>x</environment_context>"}]}}"#.into(),
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"add a retry\nto the client"}]}}"#.into(),
            r#"{"type":"event_msg","payload":{"type":"task_started"}}"#.into(),
        ];
        if complete {
            v.push(r#"{"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"Added it.\n\nresult: retry added"}}"#.into());
        }
        v
    }

    #[test]
    fn codex_sessions_get_a_title_a_summary_and_a_state() {
        let root = scratch("codex");
        let lines = codex_lines("/work/r", r#""cli""#, true);
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        write(&root, "sessions/2026/11/20/rollout-a.jsonl", &refs);
        let raws = read_codex(&root, 0, Path::new("/nowhere"));
        assert_eq!(raws.len(), 1);
        let r = &raws[0];
        assert_eq!(r.id, "codex:c1");
        assert_eq!(
            r.title, "add a retry to the client",
            "injected context is skipped"
        );
        assert_eq!(r.state, State::Done);
        assert!(r.summary.as_deref().unwrap().contains("retry added"));
        assert_eq!(r.started, parse_time("2026-11-20T10:00:00Z").unwrap());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_codex_turn_that_never_finished_is_running_only_while_the_file_is_fresh() {
        let root = scratch("codex-run");
        let lines = codex_lines("/work/r", r#""cli""#, false);
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let p = write(&root, "sessions/2026/11/20/rollout-a.jsonl", &refs);
        let fresh = parse_codex_file(&p, now_secs(), Path::new("/nowhere")).unwrap();
        assert_eq!(fresh.state, State::Running);
        let stale = parse_codex_file(&p, now_secs() - 3600, Path::new("/nowhere")).unwrap();
        assert_eq!(
            stale.state,
            State::Done,
            "an abandoned turn is not still running"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_pinned_session_is_read_however_old_it_is() {
        let root = scratch("codex-keep");
        let lines = codex_lines("/work/r", r#""cli""#, true);
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        write(
            &root,
            "sessions/2026/11/20/rollout-2026-11-20T10-00-00-c1.jsonl",
            &refs,
        );
        let future = now_secs() + 100;
        let nowhere = Path::new("/nowhere");
        assert!(read_codex(&root, future, nowhere).is_empty(), "too old");
        let keep: HashSet<String> = ["codex:c1".to_string()].into();
        assert_eq!(read_codex_with(&root, future, nowhere, &keep).len(), 1);
        let other: HashSet<String> = ["codex:c2".to_string()].into();
        assert!(read_codex_with(&root, future, nowhere, &other).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn codex_reviewer_sessions_and_pane_runs_are_skipped() {
        let root = scratch("codex-skip");
        let sub = codex_lines("/work/r", r#"{"subagent":{"other":"guardian"}}"#, true);
        let refs: Vec<&str> = sub.iter().map(String::as_str).collect();
        write(&root, "sessions/2026/11/20/rollout-sub.jsonl", &refs);
        let own = codex_lines("/state/worktrees/run1", r#""exec""#, true);
        let refs: Vec<&str> = own.iter().map(String::as_str).collect();
        write(&root, "sessions/2026/11/20/rollout-own.jsonl", &refs);
        assert!(read_codex(&root, 0, Path::new("/state/worktrees")).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn old_codex_files_are_not_read() {
        let root = scratch("codex-old");
        let lines = codex_lines("/work/r", r#""cli""#, true);
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        write(&root, "sessions/2026/11/20/rollout-a.jsonl", &refs);
        assert!(read_codex(&root, now_secs() + 100, Path::new("/x")).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pi_sessions_get_a_title_and_the_last_reply() {
        let root = scratch("pi");
        write(
            &root,
            "sessions/--work-r--/2026-11-20T10-00-00Z_p1.jsonl",
            &[
                r#"{"type":"session","id":"p1","timestamp":"2026-11-20T10:00:00Z","cwd":"/work/r"}"#,
                r#"{"type":"message","message":{"role":"system","content":"You are an expert"}}"#,
                r#"{"type":"message","message":{"role":"user","content":[{"type":"text","text":"refactor the parser"}]}}"#,
                r#"{"type":"message","message":{"role":"assistant","content":[{"type":"thinking","thinking":"hm"},{"type":"text","text":"Done, see the diff."}]}}"#,
            ],
        );
        let raws = read_pi(&root, 0, Path::new("/nowhere"));
        assert_eq!(raws.len(), 1);
        assert_eq!(raws[0].id, "pi:p1");
        assert_eq!(raws[0].title, "refactor the parser");
        assert_eq!(raws[0].summary.as_deref(), Some("Done, see the diff."));
        assert_eq!(
            raws[0].state,
            State::Done,
            "the last word was the assistant's"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_pi_session_waiting_on_a_tool_result_is_running_while_fresh() {
        let root = scratch("pi-run");
        let p = write(
            &root,
            "sessions/a/x.jsonl",
            &[
                r#"{"type":"session","id":"p2","timestamp":"2026-11-20T10:00:00Z","cwd":"/work/r"}"#,
                r#"{"type":"message","message":{"role":"user","content":"go"}}"#,
                r#"{"type":"message","message":{"role":"toolResult","content":[]}}"#,
            ],
        );
        assert_eq!(
            parse_pi_file(&p, now_secs(), Path::new("/n"))
                .unwrap()
                .state,
            State::Running
        );
        assert_eq!(
            parse_pi_file(&p, now_secs() - 9999, Path::new("/n"))
                .unwrap()
                .state,
            State::Done
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_whole_conversation_can_be_read_where_the_list_keeps_only_the_end() {
        let dir = scratch("full-thread");
        let lines: Vec<String> = (0..30)
            .map(|n| {
                format!(r#"{{"type":"user","message":{{"role":"user","content":"message {n}"}}}}"#)
            })
            .collect();
        let p = dir.join("s.jsonl");
        std::fs::write(&p, lines.join("\n")).unwrap();
        assert_eq!(claude_turns(&p).len(), MAX_TURNS);
        let full = full_thread("claude", &p);
        assert_eq!(full.len(), 30);
        assert_eq!(full[0].text, "message 0");
        assert_eq!(
            claude_turns(&p).len(),
            MAX_TURNS,
            "reading it in full does not change the list's limit"
        );
        assert!(full_thread("someone-else", &p).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_very_long_message_is_kept_far_longer_in_the_full_read() {
        let dir = scratch("full-long");
        let body = "x".repeat(10_000);
        let line = format!(
            r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"{body}"}}]}}}}"#
        );
        let p = dir.join("s.jsonl");
        std::fs::write(&p, line).unwrap();
        assert_eq!(claude_turns(&p)[0].text.len(), TURN_CHARS);
        assert_eq!(full_thread("claude", &p)[0].text.len(), 10_000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn claude_turns_keep_the_conversation_and_skip_noise() {
        let dir = scratch("turns");
        let mut lines = vec![
            r#"{"type":"user","message":{"role":"user","content":"please fix the build"}}"#.to_string(),
            r#"{"type":"user","isMeta":true,"message":{"role":"user","content":"meta text"}}"#.to_string(),
            r#"{"type":"user","message":{"role":"user","content":"<command-name>/clear</command-name>"}}"#.to_string(),
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","name":"Bash"}]}}"#.to_string(),
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"ok"}]}}"#.to_string(),
            r#"{"type":"assistant","isSidechain":true,"message":{"role":"assistant","content":[{"type":"text","text":"sub-agent chatter"}]}}"#.to_string(),
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"The build was failing on lint.\n\nShould I fix it or skip it?"}]}}"#.to_string(),
            r#"{"type":"summary","summary":"x"}"#.to_string(),
        ];
        let p = dir.join("s.jsonl");
        std::fs::write(&p, lines.join("\n")).unwrap();
        let t = claude_turns(&p);
        let roles: Vec<&str> = t.iter().map(|t| t.role.as_str()).collect();
        assert_eq!(roles, ["user", "assistant"]);
        assert_eq!(t[0].text, "please fix the build");
        assert!(t[1].text.ends_with("fix it or skip it?"));

        lines.clear();
        for n in 0..20 {
            lines.push(format!(
                r#"{{"type":"user","message":{{"role":"user","content":"message {n}"}}}}"#
            ));
        }
        std::fs::write(&p, lines.join("\n")).unwrap();
        let t = claude_turns(&p);
        assert_eq!(t.len(), MAX_TURNS, "only the last few are kept");
        assert_eq!(t.last().unwrap().text, "message 19");
        assert_eq!(t[0].text, "message 12");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_the_end_of_a_large_transcript_is_read() {
        let dir = scratch("tail");
        let p = dir.join("big.jsonl");
        let filler = format!(
            r#"{{"type":"user","message":{{"role":"user","content":"{}"}}}}"#,
            "x".repeat(700 * 1024)
        );
        let last = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"the end"}]}}"#;
        std::fs::write(&p, format!("{filler}\n{last}\n")).unwrap();
        let t = claude_turns(&p);
        assert_eq!(t.len(), 1, "the cut-off first line is dropped, not parsed");
        assert_eq!(t[0].text, "the end");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn raw_claude(id: &str, session: &str, started: u64) -> Raw {
        Raw {
            backend: "claude".into(),
            id: format!("claude:{id}"),
            cwd: "/w".into(),
            started,
            updated: started,
            state: State::NeedsInput,
            title: id.into(),
            summary: None,
            source: PathBuf::new(),
            session: Some(session.into()),
            turns: vec![],
            repo_full: None,
            branch: None,
        }
    }

    #[test]
    fn claude_sessions_are_dated_by_their_transcript_and_stale_ones_are_dropped() {
        let dir = scratch("enrich");
        let now = now_secs();
        let line = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"which one?"}]}}"#;
        for (name, age) in [("fresh", 60u64), ("stale", 40 * 86_400)] {
            let p = dir.join(format!("projects/p/{name}.jsonl"));
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, line).unwrap();
            let t = std::time::SystemTime::now() - std::time::Duration::from_secs(age);
            std::fs::File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(t)
                .unwrap();
        }
        let started_long_ago = now - 100 * 86_400;
        let raws = vec![
            raw_claude("fresh", "fresh", started_long_ago),
            raw_claude("stale", "stale", started_long_ago),
            raw_claude("no-transcript", "missing", started_long_ago),
        ];
        let kept = enrich_claude(raws, &dir, now - 7 * 86_400);
        let ids: Vec<&str> = kept.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            ["claude:fresh"],
            "a session started long ago but active now stays"
        );
        assert!(
            kept[0].updated >= now - 120,
            "dated by the last write, not the start"
        );
        assert_eq!(kept[0].summary.as_deref(), Some("which one?"));
        assert_eq!(kept[0].turns.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn codex_and_pi_sessions_keep_the_end_of_their_conversation() {
        let root = scratch("conv");
        let mut lines = codex_lines("/work/r", r#""cli""#, true);
        lines.push(r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"I added the retry."}]}}"#.into());
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        write(&root, "sessions/2026/11/20/rollout-a.jsonl", &refs);
        let c = read_codex(&root, 0, Path::new("/n"));
        let roles: Vec<&str> = c[0].turns.iter().map(|t| t.role.as_str()).collect();
        assert_eq!(roles, ["user", "assistant"]);
        write(
            &root,
            "sessions/x/p.jsonl",
            &[
                r#"{"type":"session","id":"p9","timestamp":"2026-11-20T10:00:00Z","cwd":"/w"}"#,
                r#"{"type":"message","message":{"role":"user","content":"go"}}"#,
                r#"{"type":"message","message":{"role":"assistant","content":[{"type":"text","text":"gone"}]}}"#,
            ],
        );
        let p = read_pi(&root, 0, Path::new("/n"));
        assert_eq!(p[0].turns.len(), 2);
        assert_eq!(p[0].turns[1].text, "gone");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn custom_sources_give_state_repo_branch_summary_and_thread() {
        let json = r#"[
          {"id":"r1","name":"summarise the incident","state":"blocked","startedAt":1700000000000,
           "updatedAt":1700000600000,"repo":"o/r","branch":"feat/x","summary":"Which region?",
           "thread":[{"role":"user","text":"go"},{"role":"agent","text":"Which region?"}]},
          {"id":"r2","name":"done one","state":"done","startedAt":1700000000000},
          {"name":"no id","startedAt":1}
        ]"#;
        let raws = parse_source("mine", json).unwrap();
        assert_eq!(raws.len(), 2);
        assert_eq!(raws[0].id, "mine:r1");
        assert_eq!(raws[0].backend, "mine");
        assert_eq!(raws[0].state, State::NeedsInput);
        assert_eq!(raws[0].updated, 1_700_000_600);
        assert_eq!(raws[0].turns.len(), 2);
        assert_eq!(raws[0].turns[1].role, "assistant");
        let a = into_agent(
            parse_source("mine", json).unwrap().remove(0),
            GitInfo::default(),
        );
        assert_eq!(a.origin.repo_full, "o/r");
        assert_eq!(a.branch.as_deref(), Some("feat/x"));
        assert!(parse_source("mine", "nope").is_err());
        assert!(parse_source("mine", "[]").unwrap().is_empty());
    }

    #[test]
    fn a_custom_source_command_is_run_and_its_failures_are_reported() {
        let ok = custom_sessions(
            "mine",
            &[
                "sh".into(),
                "-c".into(),
                r#"echo '[{"id":"a","name":"n","state":"working","startedAt":5000}]'"#.into(),
            ],
        )
        .unwrap();
        assert_eq!(ok[0].state, State::Running);
        let err = custom_sessions(
            "mine",
            &["sh".into(), "-c".into(), "echo boom >&2; exit 3".into()],
        )
        .unwrap_err();
        assert!(err.contains("mine source failed: boom"), "{err}");
        let err = custom_sessions("mine", &["pane-no-such-binary".into()]).unwrap_err();
        assert!(err.contains("could not run"), "{err}");
    }

    #[test]
    fn a_session_is_linked_to_what_its_title_and_last_reply_mention() {
        let raw = |summary: &str, older: &str| Raw {
            backend: "claude".into(),
            id: "claude:z".into(),
            cwd: "/w".into(),
            started: 1,
            updated: 2,
            state: State::Done,
            title: "fix org/api#12".into(),
            summary: Some(summary.into()),
            source: PathBuf::new(),
            session: None,
            turns: vec![Turn {
                role: "assistant".into(),
                text: older.into(),
            }],
            repo_full: None,
            branch: None,
        };
        let a = into_agent(
            raw(
                "Opened https://github.com/org/api/pull/33 for it.",
                "earlier I looked at other/old#1",
            ),
            GitInfo::default(),
        );
        let mut refs = a.refs.clone();
        refs.sort();
        assert_eq!(refs, ["org/api#12", "org/api#33"]);
        assert!(
            !a.refs.iter().any(|r| r.contains("old")),
            "older messages do not count"
        );
    }

    #[test]
    fn a_missing_store_contributes_nothing() {
        let none = Path::new("/definitely/not/here");
        assert!(read_codex(none, 0, none).is_empty());
        assert!(read_pi(none, 0, none).is_empty());
    }

    #[test]
    fn git_info_reads_the_repo_and_branch_and_ignores_plain_directories() {
        let dir = scratch("git");
        let run = |args: &[&str]| {
            assert!(std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .status()
                .unwrap()
                .success());
        };
        run(&["init", "-q", "-b", "feature/x"]);
        run(&["remote", "add", "origin", "git@github.com:o/some.repo.git"]);
        let mut cache = HashMap::new();
        let g = git_info(&dir, &mut cache);
        assert_eq!(g.repo_full, "o/some.repo");
        assert_eq!(g.repo, "some.repo");
        assert_eq!(g.branch.as_deref(), Some("feature/x"));
        let plain = scratch("plain");
        let g = git_info(&plain, &mut cache);
        assert!(g.repo_full.is_empty() && g.branch.is_none());
        let g = git_info(Path::new("/gone/away"), &mut cache);
        assert!(g.repo.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&plain);
    }

    #[test]
    fn imported_sessions_are_external_and_carry_their_branch() {
        let raw = Raw {
            backend: "codex".into(),
            id: "codex:x".into(),
            cwd: "/w".into(),
            started: 100,
            updated: 500,
            state: State::Done,
            title: "t".into(),
            summary: Some("All done.\nresult: shipped it".into()),
            source: "/s.jsonl".into(),
            session: None,
            turns: vec![Turn {
                role: "user".into(),
                text: "do it".into(),
            }],
            repo_full: None,
            branch: None,
        };
        let a = into_agent(
            raw,
            GitInfo {
                repo: "r".into(),
                repo_full: "o/r".into(),
                branch: Some("feat".into()),
            },
        );
        assert!(a.external);
        assert_eq!(a.branch.as_deref(), Some("feat"));
        assert_eq!(a.report.as_deref(), Some("shipped it"));
        assert_eq!(a.finished_at, Some(500));
        assert_eq!(a.thread.len(), 1);
        assert!(a.refs.is_empty());
        assert_eq!(a.origin.label(), "r");
        assert!(a.origin.item_id.is_empty());
    }
}
