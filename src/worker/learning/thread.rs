use super::{App, DateTime, Error, Fact, Turn, Utc, content, extract::Batch, privacy};
use crate::{Operation, notes::valid_path, queue, worker};
use std::time::Duration;

const CHUNK_BYTES: usize = 1536;

struct Evidence {
    text: String,
    at: DateTime<Utc>,
    investigation: bool,
    current: bool,
    root: bool,
}

pub(super) struct Proposal {
    pub(super) path: String,
    pub(super) markdown: String,
    pub(super) target_revision: Option<i64>,
    pub(super) at: DateTime<Utc>,
    pub(super) order: usize,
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

    pub(super) fn chunks(&self) -> Vec<Vec<usize>> {
        let mut chunks = Vec::new();
        let mut current = Vec::new();
        let mut bytes = 0usize;
        for (i, evidence) in self.0.iter().enumerate() {
            let size = evidence.line().len() + 8;
            if !current.is_empty() && bytes + size > CHUNK_BYTES {
                chunks.push(std::mem::take(&mut current));
                bytes = 0;
            }
            current.push(i);
            bytes += size;
        }
        if !current.is_empty() {
            chunks.push(current);
        }
        chunks
    }

    pub(super) fn prompt_for(&self, visible: &[usize]) -> String {
        visible
            .iter()
            .map(|&i| format!("[e{}] {}", i + 1, self.0[i].line()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub(super) fn prompt(&self) -> String {
        self.prompt_for(&(0..self.0.len()).collect::<Vec<_>>())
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
                    ..Batch::default()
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

    pub(super) fn validate_proposals(&self, batch: Batch, visible: &[usize]) -> Vec<Proposal> {
        if batch.proposals.len() > 4 {
            return Vec::new();
        }
        let mut accepted = Vec::new();
        for proposal in batch.proposals {
            if !proposal.in_bounds()
                || !valid_path(&proposal.path)
                || proposal.path.starts_with("personal/")
                || proposal.path.starts_with("workspace/")
                || content::validate_note(&proposal.markdown, 2048).is_err()
                || unsafe_text(&proposal.path)
                || unsafe_text(&proposal.markdown)
            {
                continue;
            }
            let mut indices = Vec::new();
            let mut ok = true;
            for source in &proposal.sources {
                match self.resolve(source, visible) {
                    Some(i) if !indices.contains(&i) => {
                        if unsafe_text(&self.0[i].text) || proposed(&self.0[i].text) {
                            ok = false;
                            break;
                        }
                        indices.push(i);
                    }
                    Some(_) => {}
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            if !ok || indices.is_empty() || !supported(&proposal.markdown, self, &indices) {
                continue;
            }
            let at = indices
                .iter()
                .map(|&i| self.0[i].at)
                .min()
                .unwrap_or_else(Utc::now);
            accepted.push(Proposal {
                path: proposal.path,
                markdown: proposal.markdown.trim().to_owned(),
                target_revision: proposal.target_revision,
                at,
                order: indices.iter().copied().max().unwrap_or(0),
            });
        }
        accepted
    }

    fn resolve(&self, raw: &str, visible: &[usize]) -> Option<usize> {
        let raw = raw
            .trim()
            .trim_matches(['[', ']', '<', '>'])
            .to_ascii_lowercase();
        let digits = raw
            .strip_prefix("msg")
            .or_else(|| raw.strip_prefix('m'))
            .or_else(|| raw.strip_prefix('e'))
            .unwrap_or(&raw);
        if let Ok(n) = digits.parse::<usize>()
            && n > 0
            && let Some(i) = visible.iter().copied().find(|&i| i + 1 == n)
        {
            return Some(i);
        }
        visible.iter().copied().find(|&i| {
            let line = self.0[i].line().to_ascii_lowercase();
            raw.len() >= 8 && line.contains(&raw)
        })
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

const UNSAFE: &str = "tool_calls|finish_reason|prompt_tokens|completion_tokens|raw tool|provider dump|secret token|private key|from a dm|direct message|\"choices\"";

fn unsafe_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    UNSAFE.split('|').any(|marker| lower.contains(marker))
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric() && !"-/_".contains(c))
        .map(|w| w.trim_matches('_').to_ascii_lowercase())
        .filter(|w| !w.is_empty())
        .collect()
}

const PROPOSED: &str = "suggest|propos|recommend|would|could|should|maybe|might|possibly|probably|likely|unverified|hypothesis|hypothetical|suspected|potential|plan|todo|next step|consider|perhaps|try ";

fn proposed(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    PROPOSED.split('|').any(|term| lower.contains(term))
}

const LANDED: &str = "fixed|resolved|landed|applied|deployed|shipped|merged|succeeded";

fn landed(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.starts_with("fix:")
        || lower.contains("applied fix")
        || lower.contains("fix landed")
        || words(&lower)
            .iter()
            .any(|w| LANDED.split('|').any(|x| x == w))
}

fn supported(markdown: &str, thread: &Thread, indices: &[usize]) -> bool {
    let mut allowed = std::collections::HashSet::new();
    let mut evidence = String::new();
    for &i in indices {
        evidence.push_str(&thread.0[i].text);
        evidence.push('\n');
        allowed.extend(words(&thread.0[i].text));
    }
    let evidence = evidence.to_ascii_lowercase();
    for line in markdown.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if proposed(line)
            || landed(line)
                && !indices
                    .iter()
                    .any(|&i| landed(&thread.0[i].text) && !proposed(&thread.0[i].text))
        {
            return false;
        }
        if let Some(url) = line.split_whitespace().find(|w| w.contains("://")) {
            let url = url.trim_matches(|c: char| "()[]<>,.;`\"'".contains(c));
            if !evidence.contains(&url.to_ascii_lowercase()) {
                return false;
            }
        }
        let mut line = line
            .trim_start_matches(['-', '*', '+', ' ', '\t'])
            .trim_start_matches(|c: char| c.is_ascii_digit() || ". )".contains(c))
            .trim_matches(['*', '_', '`']);
        for label in [
            "Reported:",
            "Investigation:",
            "Verified:",
            "Confirmed:",
            "Fix:",
        ] {
            if let Some(rest) = line.strip_prefix(label) {
                line = rest.trim();
            }
        }
        let tokens: Vec<_> = words(line)
            .into_iter()
            .filter(|w| {
                !"the a an to of in on for and or is are was were by at from"
                    .split(' ')
                    .any(|s| s == w)
            })
            .collect();
        if !tokens.is_empty()
            && tokens.iter().filter(|w| allowed.contains(*w)).count() * 5 < tokens.len() * 3
        {
            return false;
        }
    }
    true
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
            "[e1] Redis caused timeouts.\n[e2] [investigation] Kafka caused timeouts."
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
