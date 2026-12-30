//! Recall telemetry. Only Sample is serializable. Match citations and passage
//! references in memory before discarding them at the end of the run.
use crate::{App, Job};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use uuid::Uuid;

pub const TOOLS: [&str; 3] = ["memory_search", "session_search", "session_read"];
fn index(name: &str) -> Option<usize> {
    TOOLS.iter().position(|n| *n == name)
}

#[derive(Default, Serialize, Deserialize, Clone, Debug)]
pub struct Sample {
    #[serde(default)]
    pub agent_ok: Option<bool>,
    #[serde(default)]
    pub actions: Vec<AppAction>,
    pub offered: [bool; 3],
    pub automatic: bool,
    pub calls: Vec<Call>,
    pub matched_read: bool,
    pub linkable: bool,
    pub cited: Option<bool>,
    pub duration: u64,
    pub tokens: Option<u64>,
    pub micros: Option<u64>,
}
// Only host-controlled categories and registry identifiers. Do not include
// tool names, parameters, result text or any Slack user IDs.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct AppAction {
    app: String,
    kind: String,
    outcome: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Call {
    pub tool: usize,
    pub elapsed: Option<u64>,
    pub outcome: Outcome,
    pub count: u8,
    pub truncated: bool,
}
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub enum Outcome {
    Hit,
    Empty,
    Refused,
    Timeout,
    Error,
}
#[derive(Default)]
struct State {
    sample: Sample,
    references: Vec<Uuid>,
    links: Vec<String>,
    started: bool,
    unknown_price: bool,
    unknown_tokens: bool,
}
#[derive(Default, Clone)]
pub struct Recorder(Arc<Mutex<State>>);
impl std::fmt::Debug for Recorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Recorder")
    }
}
impl Recorder {
    fn update(&self, f: impl FnOnce(&mut State)) {
        if let Ok(mut s) = self.0.lock() {
            f(&mut s);
        }
    }
    pub fn automatic(&self) {
        self.update(|s| s.sample.automatic = true)
    }
    pub fn finish(&self, duration: u64, ok: bool) {
        self.update(|s| {
            s.sample.duration = duration;
            s.sample.agent_ok = Some(ok);
        })
    }
    pub fn action(&self, app: String, tool: &str, write: bool, outcome: &'static str) {
        // The exact action verb is not inferred from model text. A write
        // tool may only have prepared a draft or requested confirmation.
        let name = tool.to_ascii_lowercase();
        let kind = if write {
            "write"
        } else if name.contains("pull_request") || name.contains("pullrequest") {
            "pull_request"
        } else if name.contains("issue") {
            "issues"
        } else if name.split('_').any(|word| matches!(word, "logs" | "log")) {
            "logs"
        } else if name.contains("metric") {
            "metrics"
        } else if name.contains("search") {
            "search"
        } else if name.contains("repo") {
            "repository"
        } else {
            "read"
        };
        self.update(|s| {
            s.sample.actions.push(AppAction {
                app,
                kind: kind.into(),
                outcome: outcome.into(),
            })
        });
    }
    pub fn usage(&self, usage: Option<&Value>) {
        self.update(|s| {
            let u = usage.unwrap_or(&Value::Null);
            if let Some(n) = u["prompt_tokens"].as_u64() {
                s.sample.tokens = Some(s.sample.tokens.unwrap_or_default().saturating_add(n));
            } else {
                s.unknown_tokens = true;
            }
            if let Some(price) = u["cost"].as_f64().filter(|v| v.is_finite() && *v >= 0.0) {
                s.sample.micros = Some(
                    s.sample
                        .micros
                        .unwrap_or_default()
                        .saturating_add((price * 1e6).ceil() as u64),
                );
            } else {
                s.unknown_price = true;
            }
        });
    }
    pub fn offer(&self, tools: &[&str]) {
        self.update(|s| {
            s.started = true;
            for i in tools.iter().filter_map(|n| index(n)) {
                s.sample.offered[i] = true;
            }
        });
    }
    pub fn failure(&self, name: &str, reason: &str, elapsed: Option<u64>) {
        let Some(tool) = index(name) else { return };
        let outcome = match reason {
            "denied" | "revoked" | "refused" | "permission_denied" => Outcome::Refused,
            "timeout" | "deadline" => Outcome::Timeout,
            _ => Outcome::Error,
        };
        self.update(|s| {
            s.sample.calls.push(Call {
                tool,
                elapsed,
                outcome,
                count: 0,
                truncated: false,
            })
        });
    }
    pub fn result(&self, name: &str, text: Option<&str>, elapsed: Option<u64>) {
        let Some(tool) = index(name) else { return };
        let data = text
            .and_then(|t| serde_json::from_str::<Value>(t).ok())
            .unwrap_or(Value::Null);
        let Some(items) = data["matches"].as_array() else {
            return self.failure(name, data["status"].as_str().unwrap_or("error"), elapsed);
        };
        self.update(|s| {
            for row in items {
                if let Some(id) = row["passage"]
                    .as_str()
                    .and_then(|v| Uuid::parse_str(v).ok())
                {
                    if tool == 1 {
                        s.references.push(id)
                    }
                    if tool == 2 && s.references.contains(&id) {
                        s.sample.matched_read = true;
                    }
                }
                if let Some(link) = row["thread"]
                    .as_str()
                    .filter(|l| l.starts_with("https://slack.com/archives/"))
                {
                    s.links.push(link.to_owned());
                    s.sample.linkable = true;
                }
            }
            s.sample.calls.push(Call {
                tool,
                elapsed,
                count: items.len().min(20) as u8,
                outcome: if items.is_empty() {
                    Outcome::Empty
                } else {
                    Outcome::Hit
                },
                truncated: data["truncated"] == true,
            });
        });
    }
    fn snapshot(&self, answer: Option<&str>) -> Option<Sample> {
        let s = self.0.lock().ok()?;
        if !s.started {
            return None;
        }
        let mut sample = s.sample.clone();
        if s.unknown_price {
            sample.micros = None;
        }
        if s.unknown_tokens {
            sample.tokens = None;
        }
        if sample.linkable {
            sample.cited = answer.map(|text| {
                s.links.iter().any(|link| {
                    text.match_indices(link).any(|(i, _)| {
                        text[i + link.len()..]
                            .chars()
                            .next()
                            .is_none_or(|c| c.is_whitespace() || ">|),.?!]".contains(c))
                    })
                })
            });
        }
        Some(sample)
    }
}

// Writes are bounded and outside delivery transactions. Only the current
// lease can publish an observation. A retry replaces the snapshot by run ID.
pub async fn save(app: &App, job: &Job, answer: Option<&str>) {
    if job.channel.starts_with('D') || job.edit_of.is_some() || job.mcp_ticket.is_some() {
        return;
    }
    let Some(sample) = job.metrics.snapshot(answer) else {
        return;
    };
    // A distinct-count key only for human runs, bound to this installation.
    // It lives and is erased with the observation, never sent to the UI.
    let participant = if !job.unattended()
        && !job.ts.starts_with("button:")
        && crate::slack::valid_id(&job.actor, "UW")
    {
        use hmac::Mac;
        let mut mac = app.config.index_key().mac();
        mac.update(b"hoot/usage/participant/v1");
        mac.update(&job.generation.to_be_bytes());
        mac.update(job.team_id.as_bytes());
        mac.update(&[0]);
        mac.update(job.actor.as_bytes());
        Some(format!("{:x}", mac.finalize().into_bytes()))
    } else {
        None
    };
    let query=sqlx::query("INSERT INTO recall_metrics(run_id,team_id,generation,channel,scope_revision,epoch,background,sample)
      SELECT r.id,r.team_id,r.generation,r.channel,r.scope_revision,t.evidence_epoch,$3,$4::jsonb || jsonb_build_object('participant',$6::text)
      FROM queue_runs r JOIN queue_threads t USING(team_id,generation,channel,root,scope_revision)
      WHERE r.id=$1 AND r.cutoff>t.forgotten_through AND (r.token=$2 OR ($5 AND r.stage IN ('send','sent','reconcile')))
      ON CONFLICT(run_id) DO UPDATE SET sample=excluded.sample")
        .bind(job.id).bind(job.token).bind(job.unattended()).bind(sqlx::types::Json(sample)).bind(answer.is_some()).bind(participant);
    if !matches!(
        tokio::time::timeout(Duration::from_millis(100), query.execute(&app.db)).await,
        Ok(Ok(_))
    ) {
        tracing::warn!(event = "recall.metrics", outcome = "unavailable");
    }
}
pub async fn delivered(app: &App, id: Uuid) {
    let _ = tokio::time::timeout(
        Duration::from_millis(100),
        sqlx::query(
            "UPDATE recall_metrics m SET delivered=true,
            sample=m.sample || jsonb_build_object('response_ms',
                greatest(0,round(extract(epoch FROM clock_timestamp()-r.received_at)*1000))::bigint)
            FROM queue_runs r WHERE m.run_id=$1 AND r.id=m.run_id AND NOT m.delivered",
        )
        .bind(id)
        .execute(&app.db),
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn links_are_matched_in_memory_and_never_in_metrics() {
        let r = Recorder::default();
        r.offer(&TOOLS);
        r.offer(&TOOLS);
        r.usage(Some(&json!({"cost":0.02,"prompt_tokens":42})));
        let id = Uuid::new_v4();
        let link = "https://slack.com/archives/C123/p100000001";
        let result =
            json!({"matches":[{"passage":id,"thread":link,"answer":"not telemetry"}]}).to_string();
        r.result("session_search", Some(&result), Some(9));
        r.result("session_read", Some(&result), Some(11));
        r.result("session_search", Some(r#"{"matches":[]}"#), Some(13));
        r.failure("memory_search", "refused", None);
        r.failure("other", "error", None);
        assert_eq!(r.snapshot(None).unwrap().cited, None);
        assert_eq!(
            r.snapshot(Some(&format!("{link}1"))).unwrap().cited,
            Some(false)
        );
        let sample = r.snapshot(Some(&format!("See <{link}>"))).unwrap();
        assert_eq!(sample.cited, Some(true));
        assert!(sample.matched_read);
        assert_eq!(sample.micros, Some(20000));
        assert_eq!(sample.tokens, Some(42));
        assert_eq!(sample.calls.len(), 4);
        assert_eq!(sample.calls[2].outcome, Outcome::Empty);
        assert_eq!(sample.calls[3].outcome, Outcome::Refused);
        let wire = serde_json::to_string(&sample).unwrap();
        assert!(
            !wire.contains(link)
                && !wire.contains(&id.to_string())
                && !wire.contains("not telemetry")
        );
        r.usage(Some(&json!({"prompt_tokens":1})));
        assert_eq!(r.snapshot(None).unwrap().micros, None);
    }
}
