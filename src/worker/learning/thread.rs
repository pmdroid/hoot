use super::{App, DateTime, Error, Fact, Turn, Utc, extract::Batch, privacy};
use crate::{Operation, queue, worker};
use std::time::Duration;

struct Evidence {
    text: String,
    at: DateTime<Utc>,
    investigation: bool,
    current: bool,
    root: bool,
}

#[derive(Default)]
pub(super) struct Thread(Vec<Evidence>);

impl Thread {
    pub(super) async fn load(app: &App, turn: &Turn, key: &[u8]) -> Result<Self, Error> {
        let (job, history, since) = queue::history::learning(app, turn.id, turn.token, key)
            .await
            .map_err(|_| Error::Denied)?;
        let mut thread = Self::default();
        if let Some(since) = since.filter(|_| worker::follow_up(&job)) {
            worker::authorized(
                app,
                &job,
                &[
                    Operation::History,
                    Operation::SlackRead,
                    Operation::ModelInput,
                ],
            )
            .await
            .map_err(|_| Error::Denied)?;
            if let Ok(Some(mut snapshot)) =
                tokio::time::timeout(Duration::from_secs(3), app.slack.expanded_thread(&job)).await
            {
                snapshot
                    .filter(app, &job, &[])
                    .await
                    .map_err(|_| Error::Denied)?;
                for (at, text) in snapshot.human_messages().filter(|(at, _)| *at > since) {
                    thread.add(at, text, false, false, false);
                }
            }
        }
        for (at, prior) in history {
            thread.add(at, &prior.question, false, false, prior.ts == job.root);
            thread.add(at, &prior.answer, true, false, prior.ts == job.root);
        }
        thread.add(turn.received_at, &turn.text, false, true, false);
        if job.recalled.lock().unwrap().is_empty() {
            thread.add(
                turn.received_at,
                job.answer.as_deref().unwrap_or_default(),
                true,
                true,
                false,
            );
        }
        // Prefer current, root, then newest complete statements within budget.
        thread.0.sort_by_key(|e| (e.current, e.root, e.at));
        thread.0.reverse();
        let mut remaining = 6144usize;
        thread.0.retain(|e| {
            let Some(left) = remaining.checked_sub(e.line().len() + 1) else {
                return false;
            };
            remaining = left;
            true
        });
        thread.0.reverse();
        thread.0.sort_by_key(|e| (e.current, e.at));
        Ok(thread)
    }

    fn add(
        &mut self,
        at: DateTime<Utc>,
        text: &str,
        investigation: bool,
        current: bool,
        root: bool,
    ) {
        for line in privacy::statements(text) {
            if investigation && !Fact::is_finding(line) {
                continue;
            }
            self.0.push(Evidence {
                text: line.to_owned(),
                at,
                investigation,
                current,
                root,
            });
        }
    }

    pub(super) fn prompt(&self) -> String {
        self.0
            .iter()
            .map(Evidence::line)
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub(super) fn validate(&self, batch: Batch) -> Vec<(Fact, bool, DateTime<Utc>)> {
        if batch.candidates.len() > 2 {
            return vec![];
        }
        let mut accepted = Vec::new();
        for candidate in batch.candidates {
            let Some(index) = self.0.iter().rposition(|e| candidate.in_bounds(&e.text)) else {
                continue;
            };
            let e = &self.0[index];
            let Some(mut fact) = Fact::validate(
                &e.text,
                Batch {
                    candidates: vec![candidate],
                },
            )
            .pop() else {
                continue;
            };
            if e.investigation && !fact.conclusion() {
                continue;
            }
            fact.investigation = e.investigation;
            // Do not revive an old claim contradicted by a later statement,
            // even if the extractor omitted the later one.
            if self.0[index + 1..]
                .iter()
                .any(|other| fact.contradicted_by(&other.text))
            {
                continue;
            }
            if !accepted
                .iter()
                .any(|(f, _, _): &(Fact, bool, _)| f.path() == fact.path())
            {
                accepted.push((fact, e.current, e.at));
            }
        }
        accepted
    }
}

impl Evidence {
    fn line(&self) -> String {
        if self.investigation {
            format!("[investigation] {}", self.text)
        } else {
            self.text.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rejects_superseded_cross_message_and_unsupported_findings() {
        let mut thread = Thread::default();
        for (text, answer) in [
            ("Redis caused timeouts.", false),
            ("Root cause: Kafka caused timeouts.", true),
            ("Billing runs on Redis.", true),
            ("Maybe backoff fixed timeouts.", true),
            ("Private token: xyz\nRetries fixed timeouts.", true),
        ] {
            thread.add(Utc::now(), text, answer, true, false);
        }
        assert_eq!(
            thread.prompt(),
            "Redis caused timeouts.\n[investigation] Kafka caused timeouts."
        );
        for evidence in [
            "Redis caused timeouts.",
            "Redis caused timeouts.\n[investigation] Kafka caused timeouts.",
            "Kafka caused timeouts.",
        ] {
            let batch=serde_json::from_value(json!({"candidates":[{
                "kind":"troubleshooting","subject":"timeouts","value":"redis","correction":false,"evidence":evidence
            }]})).unwrap();
            assert!(thread.validate(batch).is_empty());
        }
    }
}
