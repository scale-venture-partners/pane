use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// How to run one agent backend: a command that takes the prompt and works in the current
/// directory. `{prompt}` in an argument is replaced by the prompt; without it, the prompt is
/// written to stdin.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentCmd {
    pub command: Vec<String>,
    /// How to send a message to an existing session of this agent. `{session}` and `{prompt}` are
    /// replaced. Built-in for claude, codex and pi.
    pub resume: Option<Vec<String>>,
}

/// A command that prints a JSON list of sessions to show beside pane's own agents; see
/// `docs/agents.md` for the format.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceCmd {
    pub command: Vec<String>,
    /// Starts a new run there: `{prompt}`, `{repo}` (`owner/name`), `{branch}`, `{url}` and
    /// `{number}` are replaced. With it, the source also appears as an agent to start.
    pub spawn: Option<Vec<String>>,
    /// Sends `{prompt}` to the existing run `{session}`. Without it, a message starts a follow-up
    /// with `spawn`.
    pub resume: Option<Vec<String>>,
    /// Name shown on its rows and used for the two-letter tag; defaults to the source's name.
    pub backend: Option<String>,
}

/// Linear as a second source of issues, next to GitHub's. Turned on by having a `[linear]` table.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LinearCfg {
    /// Environment variable that holds a Linear API key.
    pub api_key_env: String,
    /// A command that prints the key, used instead of the environment variable when set.
    pub api_key_cmd: Option<Vec<String>>,
    /// Show the open issues assigned to the owner of the API key.
    pub assigned_to_me: bool,
    /// Also show the open issues assigned to these people, by email, which counts as yours. For
    /// when the key belongs to a service account.
    pub assignees: Vec<String>,
    /// Also show every open issue of these team keys (`SCA`).
    pub teams: Vec<String>,
    /// The GitHub repository (`owner/name`) agents work in for a team's issues, for issues with
    /// no attached pull request that says so.
    pub team_repos: BTreeMap<String, String>,
}

impl Default for LinearCfg {
    fn default() -> Self {
        Self {
            api_key_env: "LINEAR_API_KEY".into(),
            api_key_cmd: None,
            assigned_to_me: true,
            assignees: vec![],
            teams: vec![],
            team_repos: BTreeMap::new(),
        }
    }
}

/// Small-model judgments that infer links, title sessions and tag issues. Turned on by having a
/// `[judge]` table; session names, last replies and item titles, labels and states are sent to
/// the provider.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct JudgeCfg {
    /// Only `openai` is built in.
    pub provider: String,
    /// Environment variable that holds the provider's API key.
    pub api_key_env: String,
    pub base_url: String,
    /// Model for yes/no and pick-one questions.
    pub decide_model: String,
    /// Model for generated titles.
    pub write_model: String,
    /// Most judgments queued or running at once; the rest wait for the next batch.
    pub max_queued: usize,
}

impl Default for JudgeCfg {
    fn default() -> Self {
        Self {
            provider: "openai".into(),
            api_key_env: "OPENAI_API_KEY".into(),
            base_url: "https://api.openai.com/v1".into(),
            decide_model: "gpt-6-luna".into(),
            write_model: "gpt-5.4-nano".into(),
            max_queued: 40,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub refresh_secs: u64,
    pub merge_method: String,
    /// Every open item in these orgs is shown.
    pub orgs: Vec<String>,
    /// Individual `owner/name` repos shown in addition to `orgs`.
    /// With both lists empty, pane shows everything that involves you.
    pub repos: Vec<String>,
    /// Prompt sent to `claude -p` by the Claude action; editable before it runs.
    pub claude_prompt: String,
    /// Branches (exact, or `prefix*`) PRs may be merged into even without an open PR for them,
    /// besides the default branch. Meant for long-lived branches such as `release/*`.
    pub allow_merge_into: Vec<String>,
    /// Prompt for the CodeRabbit action: have Claude work through unresolved CodeRabbit threads.
    pub coderabbit_prompt: String,
    /// Extra arguments for `claude`. `claude -p` has nobody to approve prompts, so the default
    /// is auto mode, which approves routine actions on its own.
    pub claude_args: Vec<String>,
    /// Run agents in their own git worktree so your checkout is left alone.
    pub claude_worktree: bool,
    /// Backend used when a prompt does not start with `@name`.
    pub agent: String,
    /// Backends by name, added to (or overriding) the built-in `claude`, `codex` and `pi`.
    pub agents: BTreeMap<String, AgentCmd>,
    /// Default prompt when starting an agent on an issue.
    pub issue_prompt: String,
    /// Extra session sources by name, read the same way as the built-in ones.
    pub sources: BTreeMap<String, SourceCmd>,
    /// Linear issues next to GitHub's; absent means off.
    pub linear: Option<LinearCfg>,
    /// Model judgments; absent means off.
    pub judge: Option<JudgeCfg>,
    /// Show sessions started outside pane, from Claude Code, Codex and pi.
    pub import_sessions: bool,
    /// Finished sessions older than this many days are not shown.
    pub import_days: u64,
    /// Directories searched for local checkouts of the repos you act on.
    pub repo_roots: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            refresh_secs: 90,
            merge_method: "squash".into(),
            orgs: vec![],
            repos: vec![],
            claude_prompt: "Rebase this PR on its base branch and fix any failing checks.".into(),
            allow_merge_into: vec![],
            coderabbit_prompt: "Work through the unresolved CodeRabbit review threads on this PR. List them with `gh api graphql` (reviewThreads); each CodeRabbit comment has a 'Prompt for AI Agents' section you can follow. For each thread decide whether the comment is valid: fix the valid ones in code, and reply on the thread in one sentence saying what you changed or why you disagree. Resolve every thread you handled (the `resolveReviewThread` mutation), run the project's checks, then push.".into(),
            claude_args: vec!["--permission-mode".into(), "auto".into()],
            claude_worktree: true,
            agent: "claude".into(),
            agents: BTreeMap::new(),
            issue_prompt: "Implement this issue on a new branch and open a pull request for it."
                .into(),
            sources: BTreeMap::new(),
            linear: None,
            judge: None,
            import_sessions: true,
            import_days: 7,
            repo_roots: [
                "~/code",
                "~/src",
                "~/dev",
                "~/projects",
                "~/GitHub",
                "~/Documents/GitHub",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        }
    }
}

pub fn path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_default();
    base.join("pane").join("config.toml")
}

pub fn load() -> Result<Config> {
    let p = path();
    let cfg = match std::fs::read_to_string(&p) {
        Ok(text) => toml::from_str(&text).with_context(|| format!("parsing {}", p.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", p.display())),
    };
    cfg.validate()?;
    Ok(cfg)
}

impl Config {
    /// Whether `branch` is listed in `allow_merge_into` (exact name, or `prefix*`).
    pub fn allows_merge_into(&self, branch: &str) -> bool {
        self.allow_merge_into
            .iter()
            .any(|pat| match pat.strip_suffix('*') {
                Some(prefix) => branch.starts_with(prefix),
                None => pat == branch,
            })
    }

    /// The command for backend `name`: a configured one, else a built-in preset.
    pub fn backend(&self, name: &str) -> Option<Vec<String>> {
        if let Some(c) = self.agents.get(name) {
            return Some(c.command.clone());
        }
        if let Some(spawn) = self.source_named(name).and_then(|s| s.spawn.clone()) {
            return Some(spawn);
        }
        let strs = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        match name {
            "claude" => {
                let mut v = strs(&["claude", "-p"]);
                v.extend(self.claude_args.iter().cloned());
                Some(v)
            }
            "codex" => Some(strs(&["codex", "exec", "--approve-for-me", "-"])),
            "pi" => Some(strs(&["pi", "-p", "{prompt}"])),
            _ => None,
        }
    }

    /// The command that sends `{prompt}` to the existing session `{session}` of a backend.
    pub fn resume_command(&self, name: &str) -> Option<Vec<String>> {
        if let Some(r) = self.agents.get(name).and_then(|c| c.resume.clone()) {
            return Some(r);
        }
        if let Some(src) = self.source_named(name) {
            return src.resume.clone();
        }
        let strs = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        match name {
            "claude" => {
                let mut v = strs(&["claude", "--bg", "--resume", "{session}"]);
                v.extend(self.claude_args.iter().cloned());
                v.push("{prompt}".into());
                Some(v)
            }
            "codex" => Some(strs(&["codex", "exec", "resume", "{session}", "{prompt}"])),
            "pi" => Some(strs(&["pi", "-p", "--session", "{session}", "{prompt}"])),
            _ => None,
        }
    }

    /// The source whose rows are labelled `name`.
    fn source_named(&self, name: &str) -> Option<&SourceCmd> {
        self.sources
            .iter()
            .find(|(key, s)| s.backend.as_deref().unwrap_or(key) == name)
            .map(|(_, s)| s)
    }

    /// A backend that runs elsewhere (a source's `spawn`): there is no local checkout or worktree.
    pub fn is_remote(&self, name: &str) -> bool {
        !self.agents.contains_key(name)
            && self.source_named(name).is_some_and(|s| s.spawn.is_some())
    }

    /// Names of every usable backend, for messages.
    pub fn backend_names(&self) -> Vec<String> {
        let mut v: Vec<String> = ["claude", "codex", "pi"].map(String::from).to_vec();
        v.extend(self.agents.keys().cloned());
        v.extend(
            self.sources
                .iter()
                .filter(|(_, s)| s.spawn.is_some())
                .map(|(k, s)| s.backend.clone().unwrap_or_else(|| k.clone())),
        );
        v.sort();
        v.dedup();
        v
    }

    pub fn validate(&self) -> Result<()> {
        if self.backend(&self.agent).is_none() {
            bail!(
                "agent {:?} is not defined; add an [agents.{}] table or use one of {}",
                self.agent,
                self.agent,
                self.backend_names().join(", ")
            );
        }
        if let Some((name, _)) = self.agents.iter().find(|(_, c)| c.command.is_empty()) {
            bail!("agents.{name}.command must not be empty");
        }
        if let Some((name, _)) = self.sources.iter().find(|(_, s)| s.command.is_empty()) {
            bail!("sources.{name}.command must not be empty");
        }
        if let Some((name, _)) = self.sources.iter().find(|(_, s)| {
            s.spawn.as_ref().is_some_and(Vec::is_empty)
                || s.resume.as_ref().is_some_and(Vec::is_empty)
        }) {
            bail!("sources.{name}.spawn and resume must not be empty");
        }
        if let Some(l) = &self.linear {
            if l.api_key_cmd.as_ref().is_some_and(Vec::is_empty) {
                bail!("linear.api_key_cmd must not be empty");
            }
            if !l.assigned_to_me && l.teams.is_empty() && l.assignees.is_empty() {
                bail!("linear shows nothing: set assigned_to_me, assignees or teams");
            }
            if let Some(bad) = l.assignees.iter().find(|a| !a.contains('@')) {
                bail!("linear.assignees entries are email addresses, got {bad:?}");
            }
            if let Some((team, repo)) = l.team_repos.iter().find(|(_, r)| !r.contains('/')) {
                bail!("linear.team_repos.{team} must be owner/name, got {repo:?}");
            }
        }
        if self.import_days == 0 {
            bail!("import_days must be at least 1");
        }
        if self.issue_prompt.trim().is_empty() {
            bail!("issue_prompt must not be empty");
        }
        if self.refresh_secs < 15 {
            bail!("refresh_secs must be at least 15 to stay within GitHub rate limits");
        }
        if !["squash", "merge", "rebase"].contains(&self.merge_method.as_str()) {
            bail!("merge_method must be squash, merge or rebase");
        }
        if self.claude_prompt.trim().is_empty() || self.coderabbit_prompt.trim().is_empty() {
            bail!("claude_prompt and coderabbit_prompt must not be empty");
        }
        if self.allow_merge_into.iter().any(|b| b.trim().is_empty()) {
            bail!("allow_merge_into entries must not be empty");
        }
        if let Some(bad) = self.repos.iter().find(|r| !r.contains('/')) {
            bail!("repos entries must be owner/name, got {bad:?}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_valid() {
        Config::default().validate().unwrap();
    }

    #[test]
    fn rejects_fast_refresh() {
        let c = Config {
            refresh_secs: 5,
            ..Config::default()
        };
        assert!(c.validate().is_err());
    }

    #[test]
    fn rejects_unknown_keys() {
        assert!(toml::from_str::<Config>("bogus = 1").is_err());
    }

    #[test]
    fn partial_file_keeps_defaults() {
        let c: Config = toml::from_str("refresh_secs = 30").unwrap();
        assert_eq!(c.refresh_secs, 30);
        assert_eq!(c.merge_method, "squash");
    }

    #[test]
    fn claude_defaults() {
        let c = Config::default();
        assert!(c.claude_prompt.contains("Rebase"));
        assert!(c.coderabbit_prompt.contains("CodeRabbit"));
        assert!(c.claude_worktree);
        assert_eq!(c.claude_args, ["--permission-mode", "auto"]);
        assert!(!c.repo_roots.is_empty());
    }

    #[test]
    fn rejects_empty_claude_prompt() {
        let c = Config {
            claude_prompt: "  ".into(),
            ..Config::default()
        };
        assert!(c.validate().is_err());
    }

    #[test]
    fn rejects_bad_merge_method() {
        let c = Config {
            merge_method: "yolo".into(),
            ..Config::default()
        };
        assert!(c.validate().is_err());
    }

    #[test]
    fn rejects_repo_without_owner() {
        let c = Config {
            repos: vec!["just-a-name".into()],
            ..Config::default()
        };
        assert!(c.validate().is_err());
    }

    #[test]
    fn parses_full_file() {
        let c: Config =
            toml::from_str("orgs = [\"acme\"]\nrepos = [\"acme/tool\"]\nmerge_method = \"rebase\"")
                .unwrap();
        c.validate().unwrap();
        assert_eq!(c.orgs, ["acme"]);
        assert_eq!(c.repos, ["acme/tool"]);
    }

    #[test]
    fn allow_merge_into_matches_exact_names_and_prefixes() {
        let c = Config {
            allow_merge_into: vec!["staging".into(), "release/*".into()],
            ..Config::default()
        };
        assert!(c.allows_merge_into("staging"));
        assert!(c.allows_merge_into("release/1.2"));
        assert!(c.allows_merge_into("release/"));
        assert!(!c.allows_merge_into("staging-2"));
        assert!(!c.allows_merge_into("releases/1"));
        assert!(!Config::default().allows_merge_into("anything"));
    }

    #[test]
    fn rejects_empty_allow_entries() {
        let c = Config {
            allow_merge_into: vec![" ".into()],
            ..Config::default()
        };
        assert!(c.validate().is_err());
    }

    #[test]
    fn presets_cover_the_common_clis() {
        let c = Config::default();
        assert_eq!(
            c.backend("claude").unwrap(),
            ["claude", "-p", "--permission-mode", "auto"]
        );
        assert_eq!(c.backend("codex").unwrap()[0], "codex");
        assert!(c.backend("pi").unwrap().contains(&"{prompt}".to_string()));
        assert!(c.backend("nope").is_none());
    }

    #[test]
    fn a_configured_backend_overrides_a_preset_and_adds_new_ones() {
        let c: Config = toml::from_str(
            "agent = \"mine\"\n[agents.mine]\ncommand = [\"my-agent\", \"--go\"]\n[agents.pi]\ncommand = [\"pi\", \"-p\"]",
        )
        .unwrap();
        c.validate().unwrap();
        assert_eq!(c.backend("mine").unwrap(), ["my-agent", "--go"]);
        assert_eq!(c.backend("pi").unwrap(), ["pi", "-p"]);
        assert!(c.backend_names().contains(&"mine".to_string()));
    }

    #[test]
    fn an_undefined_default_agent_is_rejected() {
        let c = Config {
            agent: "ghost".into(),
            ..Config::default()
        };
        let e = c.validate().unwrap_err().to_string();
        assert!(e.contains("ghost") && e.contains("claude"), "{e}");
    }

    #[test]
    fn resume_commands_exist_for_the_presets_and_can_be_configured() {
        let c = Config::default();
        let claude = c.resume_command("claude").unwrap();
        assert_eq!(&claude[..4], ["claude", "--bg", "--resume", "{session}"]);
        assert_eq!(claude.last().unwrap(), "{prompt}");
        assert!(claude.contains(&"--permission-mode".to_string()));
        assert!(c
            .resume_command("codex")
            .unwrap()
            .contains(&"resume".to_string()));
        assert!(c
            .resume_command("pi")
            .unwrap()
            .contains(&"--session".to_string()));
        assert!(c.resume_command("mine").is_none());
        let c: Config = toml::from_str(
            "[agents.mine]\ncommand = [\"m\"]\nresume = [\"m\", \"--to\", \"{session}\", \"{prompt}\"]",
        )
        .unwrap();
        assert_eq!(c.resume_command("mine").unwrap()[2], "{session}");
    }

    #[test]
    fn an_empty_backend_command_is_rejected() {
        let c: Config = toml::from_str("[agents.x]\ncommand = []").unwrap();
        assert!(c.validate().is_err());
    }

    #[test]
    fn sources_are_parsed_and_must_have_a_command() {
        let c: Config = toml::from_str(
            "[sources.runs]\ncommand = [\"my-cli\", \"runs\", \"--json\"]\nbackend = \"mine\"",
        )
        .unwrap();
        c.validate().unwrap();
        assert_eq!(c.sources["runs"].backend.as_deref(), Some("mine"));
        let bad: Config = toml::from_str("[sources.x]\ncommand = []").unwrap();
        assert!(bad.validate().is_err());
    }

    #[test]
    fn a_source_with_spawn_is_a_remote_backend_and_without_it_is_not() {
        let c: Config = toml::from_str(
            "[sources.runs]\ncommand = [\"l\"]\nbackend = \"hosted\"\nspawn = [\"s\", \"{prompt}\"]\nresume = [\"r\", \"{session}\"]\n[sources.plain]\ncommand = [\"p\"]",
        )
        .unwrap();
        c.validate().unwrap();
        assert_eq!(c.backend("hosted").unwrap(), ["s", "{prompt}"]);
        assert!(c.is_remote("hosted"));
        assert_eq!(c.resume_command("hosted").unwrap()[0], "r");
        assert!(c.backend_names().contains(&"hosted".to_string()));
        assert!(c.backend("plain").is_none());
        assert!(!c.is_remote("plain") && !c.is_remote("claude"));
        let bad: Config = toml::from_str("[sources.x]\ncommand = [\"l\"]\nspawn = []").unwrap();
        assert!(bad.validate().is_err());
    }

    #[test]
    fn judge_is_off_without_its_table_and_on_with_defaults_for_an_empty_one() {
        assert!(Config::default().judge.is_none());
        let c: Config = toml::from_str("[judge]").unwrap();
        let j = c.judge.unwrap();
        assert_eq!(j.provider, "openai");
        assert_eq!(j.api_key_env, "OPENAI_API_KEY");
        assert!(toml::from_str::<Config>("[judge]\nbogus = 1").is_err());
    }

    #[test]
    fn a_linear_table_turns_linear_on_with_sensible_defaults() {
        assert!(Config::default().linear.is_none());
        let c: Config =
            toml::from_str("[linear]\nteams = [\"SCA\"]\n[linear.team_repos]\nSCA = \"o/api\"")
                .unwrap();
        c.validate().unwrap();
        let l = c.linear.unwrap();
        assert_eq!(l.api_key_env, "LINEAR_API_KEY");
        assert!(l.assigned_to_me);
        assert_eq!(l.team_repos["SCA"], "o/api");
        let none: Config = toml::from_str("[linear]\nassigned_to_me = false").unwrap();
        assert!(none.validate().is_err(), "it would show nothing");
        let bad: Config = toml::from_str("[linear.team_repos]\nSCA = \"api\"").unwrap();
        assert!(bad.validate().is_err());
        assert!(toml::from_str::<Config>("[linear]\nbogus = 1").is_err());
    }

    #[test]
    fn linear_assignees_are_emails_and_count_as_something_to_show() {
        let c: Config =
            toml::from_str("[linear]\nassigned_to_me = false\nassignees = [\"a@b.co\"]").unwrap();
        c.validate().unwrap();
        let bad: Config = toml::from_str("[linear]\nassignees = [\"will\"]").unwrap();
        assert!(bad.validate().is_err());
    }
}
