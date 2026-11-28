//! Sessions started outside pane, read from each CLI's own store so they appear beside pane's runs.
//!
//! Claude Code is read through `claude agents --json`; Codex and pi are read from their session
//! files. Anything unreadable is skipped, and a CLI that is missing contributes nothing.

use crate::agents::{now_secs, Agent, Origin, State};
use crate::config::Config;
use crate::runner;
use serde_json::Value;
use std::collections::HashMap;
use std::io::BufRead;
use std::path::{Path, PathBuf};

/// A run that was last written to this recently is taken to be still going.
const ACTIVE_SECS: u64 = 180;

/// A session as found in a store, before it is matched to a repository.
pub struct Raw {
    pub backend: &'static str,
    pub id: String,
    pub cwd: PathBuf,
    pub started: u64,
    /// Last activity; equal to `started` when the store does not say.
    pub updated: u64,
    pub state: State,
    pub title: String,
    pub summary: Option<String>,
    pub source: PathBuf,
}

fn text_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Array(parts) => {
            let t: Vec<&str> = parts
                .iter()
                .filter(|p| p["type"] == "text" || p["type"] == "input_text")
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
                backend: "claude",
                id: format!("claude:{id}"),
                cwd: PathBuf::from(s["cwd"].as_str().unwrap_or("")),
                started,
                updated: started,
                state,
                title: s["name"].as_str().unwrap_or("claude session").to_string(),
                summary: None,
                source: PathBuf::new(),
            })
        })
        .collect())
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
    for line in std::io::BufReader::new(file).lines() {
        let Ok(line) = line else { break };
        let wanted = line.contains("\"session_meta\"")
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
            (Some("response_item"), Some("message")) if title.is_none() && p["role"] == "user" => {
                title = text_of(&p["content"]).filter(|t| is_request(t));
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
        backend: "codex",
        id: format!("codex:{}", meta["id"].as_str()?),
        cwd,
        started,
        updated: mtime.max(started),
        state: if active { State::Running } else { State::Done },
        title: one_line(&title.unwrap_or_else(|| "codex session".into()), 200),
        summary,
        source: path.to_path_buf(),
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
pub fn read_codex(root: &Path, since: u64, skip_under: &Path) -> Vec<Raw> {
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
                    let Some(mt) = mtime_secs(&f).filter(|t| *t >= since) else {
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
                if role == "user" && title.is_none() {
                    title = text_of(&m["content"]).filter(|t| is_request(t));
                }
                if role == "assistant" {
                    if let Some(t) = text_of(&m["content"]) {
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
        backend: "pi",
        id: format!("pi:{}", head["id"].as_str()?),
        cwd,
        started,
        updated: mtime.max(started),
        state: if active { State::Running } else { State::Done },
        title: one_line(&title.unwrap_or_else(|| "pi session".into()), 200),
        summary: last_reply,
        source: path.to_path_buf(),
    })
}

/// Pi sessions modified since `since`, from `<root>/sessions/<project>/*.jsonl`.
pub fn read_pi(root: &Path, since: u64, skip_under: &Path) -> Vec<Raw> {
    let mut out = vec![];
    for project in dirs_in(&root.join("sessions")) {
        let Ok(files) = std::fs::read_dir(&project) else {
            continue;
        };
        for f in files.flatten().map(|e| e.path()) {
            if f.extension().is_none_or(|x| x != "jsonl") {
                continue;
            }
            let Some(mt) = mtime_secs(&f).filter(|t| *t >= since) else {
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

fn into_agent(r: Raw, g: GitInfo) -> Agent {
    let origin = Origin {
        item_id: String::new(),
        repo: g.repo,
        repo_full: g.repo_full,
        number: 0,
        is_pr: false,
        url: String::new(),
    };
    let finished = matches!(r.state, State::Done | State::Failed);
    let mut a = Agent::new(r.id, r.backend.into(), r.title, origin, r.source, r.started);
    a.state = r.state;
    a.external = true;
    a.branch = g.branch;
    a.cwd = Some(r.cwd);
    if finished && r.updated > r.started {
        a.finished_at = Some(r.updated);
    }
    if r.state == State::Failed {
        a.error = Some("stopped".into());
    }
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

/// Every session the installed CLIs know about: all that are going or waiting, and finished ones
/// from the last `days` days. The second value lists sources that could not be read.
pub fn import(cfg: &Config) -> (Vec<Agent>, Vec<String>) {
    if !cfg.import_sessions {
        return (vec![], vec![]);
    }
    let since = now_secs().saturating_sub(cfg.import_days * 86_400);
    let skip = runner::state_dir().join("worktrees");
    let mut raws: Vec<Raw> = vec![];
    let mut errors = vec![];
    match claude_sessions() {
        Ok(list) => {
            raws.extend(list.into_iter().filter(|r| {
                r.state != State::Done && r.state != State::Failed || r.started >= since
            }))
        }
        Err(e) => errors.push(e),
    }
    let codex_home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".codex"));
    raws.extend(read_codex(&codex_home, since, &skip));
    let pi_dir = std::env::var_os("PI_CODING_AGENT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".pi/agent"));
    raws.extend(read_pi(&pi_dir, since, &skip));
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
            backend: "codex",
            id: "codex:x".into(),
            cwd: "/w".into(),
            started: 100,
            updated: 500,
            state: State::Done,
            title: "t".into(),
            summary: Some("All done.\nresult: shipped it".into()),
            source: "/s.jsonl".into(),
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
        assert_eq!(a.origin.label(), "r");
        assert!(a.origin.item_id.is_empty());
    }
}
