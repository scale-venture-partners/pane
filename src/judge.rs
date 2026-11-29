//! Small-model judgments: yes/no and pick-one questions about sessions, pull requests and
//! issues, and short generated text. A provider is chosen by name in `[judge]`; each one maps
//! the two calls below onto its API. Nothing here runs unless `[judge]` is configured.

use crate::config::JudgeCfg;
use crate::http;
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// One option of a pick-one question.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub value: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    /// Part of the provider contract; no judgment asks a yes/no question yet.
    #[allow(dead_code)]
    Predicate,
    Pick(Vec<Choice>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Question {
    pub name: String,
    pub instructions: String,
    pub kind: Kind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Answer {
    Predicate {
        probability: f64,
    },
    Pick {
        choice: String,
        /// Every option with its probability, in the order asked.
        probabilities: Vec<(String, f64)>,
    },
}

impl Answer {
    pub fn probability_of(&self, value: &str) -> Option<f64> {
        match self {
            Answer::Pick { probabilities, .. } => probabilities
                .iter()
                .find(|(v, _)| v == value)
                .map(|(_, p)| *p),
            Answer::Predicate { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
}

impl Usage {
    pub fn add(&mut self, other: Usage) {
        self.input += other.input;
        self.output += other.output;
    }
}

/// The configured provider. A new provider is a new variant with its own `decide` and `write`.
#[derive(Debug, Clone)]
pub enum Provider {
    OpenAi(OpenAi),
}

impl Provider {
    pub fn from_config(cfg: &JudgeCfg) -> Result<Self> {
        match cfg.provider.as_str() {
            "openai" => Ok(Provider::OpenAi(OpenAi::from_config(cfg)?)),
            other => bail!("unknown judge provider {other:?} (supported: openai)"),
        }
    }

    /// Answers each question about `input`, in question order. A refused question fails the call.
    pub async fn decide(
        &self,
        input: &str,
        questions: &[Question],
    ) -> Result<(Vec<Answer>, Usage)> {
        match self {
            Provider::OpenAi(p) => p.decide(input, questions).await,
        }
    }

    /// Short generated text.
    pub async fn write(
        &self,
        system: &str,
        user: &str,
        max_tokens: u32,
    ) -> Result<(String, Usage)> {
        match self {
            Provider::OpenAi(p) => p.write(system, user, max_tokens).await,
        }
    }
}

#[derive(Debug, Clone)]
pub struct OpenAi {
    key: String,
    base_url: String,
    decide_model: String,
    write_model: String,
}

impl OpenAi {
    pub fn from_config(cfg: &JudgeCfg) -> Result<Self> {
        let key = std::env::var(&cfg.api_key_env)
            .ok()
            .filter(|k| !k.trim().is_empty())
            .ok_or_else(|| anyhow!("no judge key: set ${}", cfg.api_key_env))?;
        Ok(Self {
            key: key.trim().to_string(),
            base_url: cfg.base_url.trim_end_matches('/').to_string(),
            decide_model: cfg.decide_model.clone(),
            write_model: cfg.write_model.clone(),
        })
    }

    async fn post(&self, path: &str, body: &Value) -> Result<Value> {
        let url = format!("{}/{path}", self.base_url);
        let auth = format!("Bearer {}", self.key);
        let text = http::post_json("OpenAI", &url, &auth, &body.to_string()).await?;
        let v: Value = serde_json::from_str(&text).map_err(|_| {
            anyhow!(
                "OpenAI returned something that is not JSON: {}",
                clip(&text)
            )
        })?;
        if let Some(e) = v.get("error").filter(|e| !e.is_null()) {
            let msg = e["message"].as_str().unwrap_or("unknown error");
            bail!("OpenAI: {msg}");
        }
        Ok(v)
    }

    async fn decide(&self, input: &str, questions: &[Question]) -> Result<(Vec<Answer>, Usage)> {
        let v = self
            .post(
                "decisions",
                &decide_body(&self.decide_model, input, questions),
            )
            .await?;
        let usage = Usage {
            input: v["usage"]["input_tokens"].as_u64().unwrap_or(0),
            output: v["usage"]["output_tokens"].as_u64().unwrap_or(0),
        };
        Ok((parse_decisions(&v, questions)?, usage))
    }

    async fn write(&self, system: &str, user: &str, max_tokens: u32) -> Result<(String, Usage)> {
        let body = json!({
            "model": self.write_model,
            "reasoning_effort": "none",
            "max_completion_tokens": max_tokens,
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": user},
            ],
        });
        let v = self.post("chat/completions", &body).await?;
        let usage = Usage {
            input: v["usage"]["prompt_tokens"].as_u64().unwrap_or(0),
            output: v["usage"]["completion_tokens"].as_u64().unwrap_or(0),
        };
        Ok((parse_chat(&v)?, usage))
    }
}

fn clip(s: &str) -> String {
    s.chars().take(200).collect()
}

fn decide_body(model: &str, input: &str, questions: &[Question]) -> Value {
    let qs: Vec<Value> = questions
        .iter()
        .map(|q| match &q.kind {
            Kind::Predicate => json!({
                "type": "predicate", "name": q.name, "instructions": q.instructions,
            }),
            Kind::Pick(choices) => json!({
                "type": "choice", "name": q.name, "instructions": q.instructions,
                "choices": choices.iter()
                    .map(|c| json!({"value": c.value, "description": c.description}))
                    .collect::<Vec<_>>(),
            }),
        })
        .collect();
    json!({ "model": model, "input": input, "questions": qs })
}

/// Matches answers to the questions asked, by name. A refusal, a missing answer or an answer of
/// the wrong kind is an error, never a low probability.
fn parse_decisions(v: &Value, questions: &[Question]) -> Result<Vec<Answer>> {
    let answers = v["answers"]
        .as_array()
        .context("Decisions response has no answers")?;
    questions
        .iter()
        .map(|q| {
            let a = answers
                .iter()
                .find(|a| a["name"].as_str() == Some(&q.name))
                .ok_or_else(|| anyhow!("Decisions gave no answer to {:?}", q.name))?;
            match (a["type"].as_str(), &q.kind) {
                (Some("predicate"), Kind::Predicate) => Ok(Answer::Predicate {
                    probability: a["probability"]
                        .as_f64()
                        .ok_or_else(|| anyhow!("answer to {:?} has no probability", q.name))?,
                }),
                (Some("choice"), Kind::Pick(_)) => {
                    let probabilities = a["probabilities"]
                        .as_array()
                        .map(|ps| {
                            ps.iter()
                                .filter_map(|p| {
                                    Some((
                                        p["value"].as_str()?.to_string(),
                                        p["probability"].as_f64()?,
                                    ))
                                })
                                .collect::<Vec<_>>()
                        })
                        .filter(|ps| !ps.is_empty())
                        .ok_or_else(|| anyhow!("answer to {:?} has no probabilities", q.name))?;
                    let choice = a["choice"]
                        .as_str()
                        .ok_or_else(|| anyhow!("answer to {:?} has no choice", q.name))?
                        .to_string();
                    Ok(Answer::Pick {
                        choice,
                        probabilities,
                    })
                }
                (Some("refusal"), _) => bail!("Decisions refused the question {:?}", q.name),
                (other, _) => bail!("unexpected answer type {other:?} for {:?}", q.name),
            }
        })
        .collect()
}

fn parse_chat(v: &Value) -> Result<String> {
    let choice = &v["choices"][0];
    if let Some(r) = choice["message"]["refusal"].as_str() {
        bail!("OpenAI refused: {}", clip(r));
    }
    let text = choice["message"]["content"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| anyhow!("OpenAI returned no text"))?;
    Ok(text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Value {
        let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn pick() -> Question {
        Question {
            name: "pr".into(),
            instructions: "which?".into(),
            kind: Kind::Pick(vec![
                Choice {
                    value: "p1".into(),
                    description: "one".into(),
                },
                Choice {
                    value: "none".into(),
                    description: "none".into(),
                },
            ]),
        }
    }

    fn predicate() -> Question {
        Question {
            name: "needs_user".into(),
            instructions: "waiting?".into(),
            kind: Kind::Predicate,
        }
    }

    #[test]
    fn a_live_decisions_response_parses_into_answers_in_question_order() {
        let got =
            parse_decisions(&fixture("openai_decisions.json"), &[pick(), predicate()]).unwrap();
        match &got[0] {
            Answer::Pick {
                choice,
                probabilities,
            } => {
                assert_eq!(choice, "p1");
                assert_eq!(probabilities.len(), 3);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(got[0].probability_of("none"), Some(0.26));
        assert_eq!(got[1], Answer::Predicate { probability: 0.75 });
    }

    #[test]
    fn a_refused_question_is_an_error_not_a_low_probability() {
        let v = json!({"answers": [{"type": "refusal", "name": "pr"}]});
        let e = parse_decisions(&v, &[pick()]).unwrap_err().to_string();
        assert!(e.contains("refused"), "{e}");
    }

    #[test]
    fn a_missing_or_mismatched_answer_is_an_error() {
        let v = json!({"answers": [{"type": "predicate", "name": "pr", "probability": 0.5}]});
        assert!(parse_decisions(&v, &[pick()]).is_err());
        assert!(parse_decisions(&v, &[predicate()]).is_err());
        assert!(parse_decisions(&json!({}), &[pick()]).is_err());
    }

    #[test]
    fn the_request_body_names_the_kind_of_each_question() {
        let b = decide_body("m", "text", &[pick(), predicate()]);
        assert_eq!(b["model"], "m");
        assert_eq!(b["questions"][0]["type"], "choice");
        assert_eq!(b["questions"][0]["choices"][1]["value"], "none");
        assert_eq!(b["questions"][1]["type"], "predicate");
    }

    #[test]
    fn a_live_chat_response_yields_its_text() {
        assert_eq!(
            parse_chat(&fixture("openai_chat.json")).unwrap(),
            "CI Passing: Draft PR Merge"
        );
    }

    #[test]
    fn a_chat_refusal_or_empty_reply_is_an_error() {
        let refused = json!({"choices": [{"message": {"content": null, "refusal": "no"}}]});
        assert!(parse_chat(&refused).is_err());
        let empty = json!({"choices": [{"message": {"content": "  "}}]});
        assert!(parse_chat(&empty).is_err());
    }

    #[test]
    fn an_unknown_provider_is_an_error() {
        let cfg = JudgeCfg {
            provider: "nope".into(),
            ..JudgeCfg::default()
        };
        assert!(Provider::from_config(&cfg)
            .unwrap_err()
            .to_string()
            .contains("unknown judge provider"));
    }

    // Calls the real API; run with PANE_LIVE_JUDGE=1 and OPENAI_API_KEY set.
    #[tokio::test]
    async fn live_provider_answers() {
        if std::env::var("PANE_LIVE_JUDGE").is_err() {
            return;
        }
        let p = Provider::from_config(&JudgeCfg::default()).unwrap();
        let (a, u) = p
            .decide(
                "Session: fix the login bug. Last reply: PR is open.",
                &[predicate()],
            )
            .await
            .unwrap();
        assert!(matches!(a[0], Answer::Predicate { .. }));
        assert!(u.input > 0);
        let (t, _) = p
            .write("Reply with one word.", "Say hi.", 20)
            .await
            .unwrap();
        assert!(!t.is_empty());
    }
}
