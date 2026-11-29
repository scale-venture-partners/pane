//! Linear as a second source of issues. Requests go through `curl`, with the key and the body
//! passed on stdin as a curl config so the key never shows in the process list.

use crate::config::LinearCfg;
use crate::gh::{self, Comment, Detail, Item, Kind, Label, Source};
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::process::Stdio;
use std::time::Instant;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

const ENDPOINT: &str = "https://api.linear.app/graphql";
/// Issue states that are over.
const CLOSED_TYPES: [&str; 2] = ["completed", "canceled"];

const ISSUE_FIELDS: &str = r#"
  id identifier number title url updatedAt
  state{name type color}
  team{key}
  assignee{name displayName}
  creator{name displayName}
  labels{nodes{name color}}
  attachments{nodes{url}}
"#;

/// The value of the `Authorization` header: an API key from `api_key_cmd` or the environment, or
/// a bearer token from `pane login linear`, renewed when it is about to expire.
pub async fn authorization(cfg: &LinearCfg) -> Result<String> {
    if let Some(cmd) = &cfg.api_key_cmd {
        let (program, args) = cmd.split_first().context("api_key_cmd is empty")?;
        let out = Command::new(program)
            .args(args)
            .output()
            .await
            .with_context(|| format!("running `{program}` for the Linear key"))?;
        if !out.status.success() {
            bail!("the Linear key command failed ({})", out.status);
        }
        let key = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if key.is_empty() {
            bail!("the Linear key command printed nothing");
        }
        return Ok(key);
    }
    if let Ok(k) = std::env::var(&cfg.api_key_env) {
        if !k.trim().is_empty() {
            return Ok(k.trim().to_string());
        }
    }
    if let Some(token) = crate::oauth::access_token(cfg.oauth_client_id.as_deref()).await? {
        return Ok(format!("Bearer {token}"));
    }
    match &cfg.oauth_client_id {
        Some(_) => bail!("not signed in to Linear: run `pane login linear`"),
        None => bail!(
            "no Linear key: set ${} or linear.api_key_cmd, or set linear.oauth_client_id and run `pane login linear`",
            cfg.api_key_env
        ),
    }
}

/// Quotes a string for curl's config-file syntax.
pub fn curl_quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A curl config that posts `body` with the key, escaped for curl's quoted-string syntax.
pub fn curl_config(authorization: &str, body: &str) -> String {
    format!(
        "url = {}\nheader = {}\nheader = \"Content-Type: application/json\"\nrequest = \"POST\"\ndata-binary = {}\nsilent\nshow-error\nmax-time = 30\n",
        curl_quote(ENDPOINT),
        curl_quote(&format!("Authorization: {authorization}")),
        curl_quote(body)
    )
}

async fn graphql(key: &str, query: &str, vars: Value) -> Result<Value> {
    let body = json!({ "query": query, "variables": vars }).to_string();
    let mut child = Command::new("curl")
        .args(["--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting curl (is it installed?)")?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(curl_config(key, &body).as_bytes()).await?;
    }
    let out = child.wait_with_output().await?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("Linear request failed: {}", err.trim());
    }
    parse_response(&String::from_utf8_lossy(&out.stdout))
}

/// The `data` of a GraphQL response, or its first error.
pub fn parse_response(text: &str) -> Result<Value> {
    let v: Value = serde_json::from_str(text).with_context(|| {
        format!(
            "Linear sent something that is not JSON: {}",
            text.chars().take(120).collect::<String>()
        )
    })?;
    if let Some(msg) = v
        .pointer("/errors/0/message")
        .and_then(Value::as_str)
        .map(str::to_string)
    {
        bail!("Linear: {msg}");
    }
    v.get("data").cloned().context("Linear sent no data")
}

fn person(n: &Value, key: &str) -> Option<String> {
    let p = n.get(key)?;
    ["displayName", "name"]
        .iter()
        .find_map(|f| p.get(f).and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn labels(n: &Value) -> Vec<Label> {
    let mut out = vec![];
    if let (Some(name), color) = (
        n.pointer("/state/name").and_then(Value::as_str),
        n.pointer("/state/color").and_then(Value::as_str),
    ) {
        out.push(Label {
            name: name.to_string(),
            rgb: gh::parse_hex(color.unwrap_or("#888888")),
        });
    }
    for l in n
        .pointer("/labels/nodes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(name) = l.get("name").and_then(Value::as_str) {
            out.push(Label {
                name: name.to_string(),
                rgb: gh::parse_hex(l.get("color").and_then(Value::as_str).unwrap_or("#888888")),
            });
        }
    }
    out
}

/// One Linear issue as an item. `mine` says it came from the viewer's assigned issues.
pub fn parse_issue(n: &Value, cfg: &LinearCfg, mine: bool) -> Option<Item> {
    let ident = n.get("identifier")?.as_str()?.to_string();
    let team = n
        .pointer("/team/key")
        .and_then(Value::as_str)
        .unwrap_or_else(|| ident.split('-').next().unwrap_or(""))
        .to_string();
    let prs: Vec<String> = n
        .pointer("/attachments/nodes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|a| a.get("url").and_then(Value::as_str))
        .flat_map(gh::url_refs)
        .filter(|k| k.contains('/'))
        .collect();
    let repo_full = cfg
        .team_repos
        .get(&team)
        .cloned()
        .or_else(|| {
            prs.first()
                .and_then(|k| k.split('#').next())
                .map(str::to_string)
        })
        .unwrap_or_default();
    Some(Item {
        id: n.get("id")?.as_str()?.to_string(),
        kind: Kind::Issue,
        number: n.get("number").and_then(Value::as_u64).unwrap_or(0),
        title: n.get("title")?.as_str()?.to_string(),
        url: n.get("url")?.as_str()?.to_string(),
        repo: team,
        repo_full,
        author: person(n, "assignee")
            .or_else(|| person(n, "creator"))
            .unwrap_or_else(|| "unassigned".into()),
        updated_at: n
            .get("updatedAt")
            .and_then(Value::as_str)
            .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
            .map_or_else(Utc::now, |t| t.with_timezone(&Utc)),
        draft: false,
        review: None,
        ci: gh::Ci::None,
        gone: None,
        labels: labels(n),
        head: String::new(),
        base: String::new(),
        comments: 0,
        default_branch: String::new(),
        rabbit: None,
        closes: prs,
        source: Source::Linear,
        ident,
        mine,
    })
}

/// Open issues for the configured filters, newest activity last.
pub async fn fetch(cfg: &LinearCfg) -> Result<Vec<Item>> {
    let key = authorization(cfg).await?;
    let open = json!({ "state": { "type": { "nin": CLOSED_TYPES } } });
    let mut items: Vec<Item> = vec![];
    let add = |nodes: &Value, mine: bool, items: &mut Vec<Item>| {
        for n in nodes.as_array().into_iter().flatten() {
            if let Some(i) = parse_issue(n, cfg, mine) {
                match items.iter_mut().find(|x| x.id == i.id) {
                    Some(old) => old.mine |= mine,
                    None => items.push(i),
                }
            }
        }
    };
    if cfg.assigned_to_me {
        let q = format!(
            "query($after:String,$filter:IssueFilter){{ viewer{{ assignedIssues(first:100,after:$after,filter:$filter){{ pageInfo{{hasNextPage endCursor}} nodes{{ {ISSUE_FIELDS} }} }} }} }}"
        );
        let mut after = Value::Null;
        for _ in 0..5 {
            let d = graphql(&key, &q, json!({ "after": after, "filter": open })).await?;
            let page = d
                .pointer("/viewer/assignedIssues")
                .context("Linear sent no assigned issues")?;
            add(&page["nodes"], true, &mut items);
            if page.pointer("/pageInfo/hasNextPage") != Some(&Value::Bool(true)) {
                break;
            }
            after = page
                .pointer("/pageInfo/endCursor")
                .cloned()
                .unwrap_or_default();
        }
    }
    if !cfg.teams.is_empty() {
        let q = format!(
            "query($after:String,$filter:IssueFilter){{ issues(first:100,after:$after,filter:$filter){{ pageInfo{{hasNextPage endCursor}} nodes{{ {ISSUE_FIELDS} }} }} }}"
        );
        let filter = json!({
            "team": { "key": { "in": cfg.teams } },
            "state": { "type": { "nin": CLOSED_TYPES } }
        });
        let mut after = Value::Null;
        for _ in 0..5 {
            let d = graphql(&key, &q, json!({ "after": after, "filter": filter })).await?;
            let page = d.get("issues").context("Linear sent no issues")?;
            add(&page["nodes"], false, &mut items);
            if page.pointer("/pageInfo/hasNextPage") != Some(&Value::Bool(true)) {
                break;
            }
            after = page
                .pointer("/pageInfo/endCursor")
                .cloned()
                .unwrap_or_default();
        }
    }
    Ok(items)
}

/// The description, labels and comments of one issue, in the shape the details view uses.
pub fn parse_detail(n: &Value) -> Detail {
    let comments = n
        .pointer("/comments/nodes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|c| Comment {
            author: person(c, "user").unwrap_or_else(|| "someone".into()),
            body: c
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            created_at: c
                .get("createdAt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        })
        .collect();
    Detail {
        state: n
            .pointer("/state/name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_uppercase(),
        created_at: n
            .get("createdAt")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        body: n
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        head: String::new(),
        base: String::new(),
        mergeable: String::new(),
        merge_state: String::new(),
        additions: 0,
        deletions: 0,
        files: 0,
        labels: labels(n),
        assignees: person(n, "assignee").into_iter().collect(),
        requested: vec![],
        reviews: vec![],
        checks: vec![],
        comments,
        rabbit_threads: vec![],
        fetched: Instant::now(),
    }
}

pub async fn fetch_detail(cfg: &LinearCfg, item: &Item) -> Result<Detail> {
    let key = authorization(cfg).await?;
    let q = r#"query($id:String!){ issue(id:$id){
        description createdAt state{name type color} assignee{name displayName}
        labels{nodes{name color}}
        comments(first:30){nodes{body createdAt user{name displayName}}}
      } }"#;
    let d = graphql(&key, q, json!({ "id": item.id })).await?;
    let n = d.get("issue").context("Linear sent no such issue")?;
    Ok(parse_detail(n))
}

pub async fn comment(cfg: &LinearCfg, item: &Item, body: &str) -> Result<String> {
    let key = authorization(cfg).await?;
    let q = "mutation($id:String!,$body:String!){ commentCreate(input:{issueId:$id,body:$body}){ success } }";
    let d = graphql(&key, q, json!({ "id": item.id, "body": body })).await?;
    if d.pointer("/commentCreate/success") != Some(&Value::Bool(true)) {
        bail!("Linear did not accept the comment");
    }
    Ok(format!("commented on {}", item.ident))
}

/// Moves the issue to its team's first `completed` state.
pub async fn close(cfg: &LinearCfg, item: &Item) -> Result<String> {
    let key = authorization(cfg).await?;
    let states = graphql(
        &key,
        "query($id:String!){ issue(id:$id){ team{ states{ nodes{ id type position } } } } }",
        json!({ "id": item.id }),
    )
    .await?;
    let sid = pick_done_state(&states).context("this team has no completed state")?;
    let q = "mutation($id:String!,$s:String!){ issueUpdate(id:$id,input:{stateId:$s}){ success } }";
    let d = graphql(&key, q, json!({ "id": item.id, "s": sid })).await?;
    if d.pointer("/issueUpdate/success") != Some(&Value::Bool(true)) {
        bail!("Linear did not accept the change");
    }
    Ok(format!("{} marked done", item.ident))
}

/// The id of the first `completed` state in a team-states response, by board position.
pub fn pick_done_state(d: &Value) -> Option<String> {
    let mut states: Vec<&Value> = d
        .pointer("/issue/team/states/nodes")?
        .as_array()?
        .iter()
        .filter(|s| s.get("type").and_then(Value::as_str) == Some("completed"))
        .collect();
    states.sort_by(|a, b| {
        let p = |s: &Value| s.get("position").and_then(Value::as_f64).unwrap_or(0.0);
        p(a).total_cmp(&p(b))
    });
    states
        .first()
        .and_then(|s| s.get("id")?.as_str())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> LinearCfg {
        let mut c = LinearCfg::default();
        c.team_repos.insert("SCA".into(), "o/mapped".into());
        c
    }

    fn issue_json() -> Value {
        json!({
            "id": "uuid-1", "identifier": "SCA-2101", "number": 2101,
            "title": "MCP housekeeping", "url": "https://linear.app/x/issue/SCA-2101",
            "updatedAt": "2026-11-27T10:00:00.000Z",
            "state": {"name": "In Progress", "type": "started", "color": "#f2c94c"},
            "team": {"key": "SCA"},
            "assignee": {"name": "Will McGinnis", "displayName": "will"},
            "creator": {"name": "Other"},
            "labels": {"nodes": [{"name": "backend", "color": "#0e8a16"}]},
            "attachments": {"nodes": [
                {"url": "https://github.com/o/api/pull/652"},
                {"url": "https://example.com/doc"}
            ]}
        })
    }

    #[test]
    fn an_issue_becomes_an_item_with_its_state_labels_and_attached_prs() {
        let i = parse_issue(&issue_json(), &cfg(), true).unwrap();
        assert_eq!(i.source, Source::Linear);
        assert_eq!(
            (i.ident.as_str(), i.number, i.repo.as_str()),
            ("SCA-2101", 2101, "SCA")
        );
        assert_eq!(i.key(), "SCA-2101");
        assert_eq!(i.ref_label(), "SCA-2101");
        assert_eq!(i.short(), "SCA-2101");
        assert_eq!(i.group(), "linear:SCA");
        assert_eq!(i.author, "will", "the assignee's display name");
        assert!(i.mine && i.kind == Kind::Issue);
        assert_eq!(
            i.closes,
            ["o/api#652"],
            "an attached pull request links back"
        );
        assert_eq!(i.repo_full, "o/mapped", "a configured team repository wins");
        let names: Vec<&str> = i.labels.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(
            names,
            ["In Progress", "backend"],
            "the state leads the labels"
        );
    }

    #[test]
    fn without_a_team_repository_the_attached_prs_repository_is_used() {
        let i = parse_issue(&issue_json(), &LinearCfg::default(), false).unwrap();
        assert_eq!(i.repo_full, "o/api");
        let mut bare = issue_json();
        bare["attachments"] = json!({"nodes": []});
        let i = parse_issue(&bare, &LinearCfg::default(), false).unwrap();
        assert_eq!(i.repo_full, "", "no repository is known");
        assert!(!i.mine);
    }

    #[test]
    fn an_issue_missing_required_fields_is_skipped() {
        assert!(parse_issue(&json!({"identifier": "SCA-1"}), &cfg(), false).is_none());
    }

    #[test]
    fn details_carry_the_description_comments_and_assignee() {
        let n = json!({
            "description": "Fix the thing.", "createdAt": "2026-11-20T09:00:00Z",
            "state": {"name": "Todo"},
            "assignee": {"displayName": "will"},
            "labels": {"nodes": []},
            "comments": {"nodes": [{"body": "on it", "createdAt": "2026-11-21T09:00:00Z", "user": {"name": "Sam"}}]}
        });
        let d = parse_detail(&n);
        assert_eq!(d.state, "TODO");
        assert_eq!(d.body, "Fix the thing.");
        assert_eq!(d.assignees, ["will"]);
        assert_eq!(
            (d.comments[0].author.as_str(), d.comments[0].body.as_str()),
            ("Sam", "on it")
        );
    }

    #[test]
    fn responses_give_their_data_or_their_first_error() {
        assert_eq!(parse_response(r#"{"data":{"a":1}}"#).unwrap()["a"], 1);
        let e = parse_response(r#"{"errors":[{"message":"bad key"}]}"#).unwrap_err();
        assert!(e.to_string().contains("bad key"));
        assert!(parse_response("<html>")
            .unwrap_err()
            .to_string()
            .contains("not JSON"));
        assert!(parse_response("{}").is_err());
    }

    #[test]
    fn the_curl_config_escapes_the_body_and_keeps_the_key_out_of_arguments() {
        let c = curl_config("lin_key", "{\"q\":\"a \\\"b\\\"\\nc\"}");
        assert!(c.contains("header = \"Authorization: lin_key\""));
        assert!(
            c.contains(r#"data-binary = "{\"q\":\"a \\\"b\\\"\\nc\"}""#),
            "{c}"
        );
        assert!(c.contains("url = \"https://api.linear.app/graphql\""));
        assert!(!c.contains('\r'));
    }

    #[test]
    fn the_first_completed_state_by_position_is_chosen() {
        let d = json!({"issue": {"team": {"states": {"nodes": [
            {"id": "a", "type": "started", "position": 1},
            {"id": "c", "type": "completed", "position": 5},
            {"id": "b", "type": "completed", "position": 3},
            {"id": "x", "type": "canceled", "position": 4}
        ]}}}});
        assert_eq!(pick_done_state(&d).as_deref(), Some("b"));
        assert!(pick_done_state(&json!({"issue": {"team": {"states": {"nodes": []}}}})).is_none());
    }

    #[tokio::test]
    async fn the_key_comes_from_the_command_or_the_environment() {
        let mut c = LinearCfg {
            api_key_cmd: Some(vec!["sh".into(), "-c".into(), "echo  lin_from_cmd ".into()]),
            ..LinearCfg::default()
        };
        assert_eq!(authorization(&c).await.unwrap(), "lin_from_cmd");
        c.api_key_cmd = Some(vec!["false".into()]);
        assert!(authorization(&c).await.is_err());
        c.api_key_cmd = None;
        c.api_key_env = "PANE_TEST_NO_SUCH_LINEAR_KEY".into();
        let e = authorization(&c).await.unwrap_err().to_string();
        assert!(e.contains("PANE_TEST_NO_SUCH_LINEAR_KEY"), "{e}");
    }
}
