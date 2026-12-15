//! Ephemeral evidence for one admitted Slack event. No model-supplied selectors.
use super::{Client, Job, Value, json, read, timestamp, valid_id};
use crate::Turn;
use std::collections::BTreeMap;

#[cfg(test)]
mod tests;

const REPLIES: usize = 8;
const ROOT_BYTES: usize = 4000;
const REPLY_BYTES: usize = 1000;

#[derive(Default)]
pub struct Thread {
    messages: BTreeMap<u64, Value>,
    incomplete: bool,
}

fn time(ts: &str) -> Option<u64> {
    timestamp(ts).then(|| ts.replace('.', "").parse().ok())?
}

fn readable(m: &Value, limit: usize) -> (String, bool) {
    let mut parts = Vec::new();
    fn collect<'a>(item: &'a Value, parts: &mut Vec<&'a str>) {
        if parts.len() >= 128 {
            return;
        }
        if let Some(text) = item.as_str() {
            let text = text.trim();
            if !text.is_empty() && !parts.contains(&text) {
                parts.push(text);
            }
            return;
        }
        if !item.is_object()
            || matches!(item["type"].as_str(), Some("actions" | "button" | "input"))
        {
            return;
        }
        for key in [
            "pretext",
            "title",
            "text",
            "value",
            "fields",
            "blocks",
            "elements",
            "attachments",
            "fallback",
        ] {
            if let Some(children) = item[key].as_array() {
                for child in children {
                    collect(child, parts);
                }
            } else if key != "value" || item.get("title").is_some() {
                collect(&item[key], parts);
            }
        }
    }
    collect(m, &mut parts);
    let mut text = parts.join("\n");
    text.retain(|c| !c.is_control() || c == '\n' || c == '\t');
    let clipped = text.len() > limit || parts.len() >= 128;
    text.truncate(text.floor_char_boundary(limit));
    (text, clipped)
}

fn has_more(page: &Value) -> bool {
    page["has_more"] == true
        || page["response_metadata"]["next_cursor"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
}

impl Thread {
    pub(crate) fn from_page(job: &Job, page: &Value, bot: &str) -> Self {
        let mut result = Self {
            incomplete: has_more(page),
            ..Self::default()
        };
        for m in page["messages"].as_array().into_iter().flatten() {
            let Some(ts) = m["ts"].as_str() else { continue };
            let Some(at) = time(ts) else { continue };
            let root = ts == job.root;
            if time(&job.ts).is_none_or(|end| at >= end)
                || (!root
                    && (time(&job.root).is_none_or(|start| at <= start)
                        || m["thread_ts"] != job.root))
                || m.get("thread_ts").is_some_and(|v| v != &job.root)
                || m.get("channel").is_some_and(|v| v != &job.channel)
                || ["team", "source_team", "user_team"]
                    .iter()
                    .any(|key| m.get(*key).is_some_and(|v| v != &job.team_id))
                || m["user"] == bot
                || m["hidden"] == true
                || m["subtype"].as_str().is_some_and(|s| {
                    !matches!(s, "bot_message" | "thread_broadcast" | "file_share")
                })
                || m["edited"]
                    .get("ts")
                    .is_some_and(|v| v.as_str().and_then(time) >= time(&job.ts))
            {
                continue;
            }
            let Some(author) = ["bot_id", "user", "app_id"]
                .iter()
                .filter_map(|k| m[*k].as_str())
                .find(|id| valid_id(id, "BUWA"))
            else {
                continue;
            };
            let (text, clipped) = readable(m, if root { ROOT_BYTES } else { REPLY_BYTES });
            result.incomplete |= clipped || text.is_empty();
            if !text.is_empty() {
                result
                    .messages
                    .insert(at, json!({"ts":ts,"author":author,"text":text}));
            }
        }
        result
    }

    fn has_root(&self, job: &Job) -> bool {
        self.messages
            .first_key_value()
            .is_some_and(|(_, m)| m["ts"] == job.root)
    }

    pub(crate) fn context(mut self, job: &Job, history: &[Turn]) -> Option<Value> {
        if !self.has_root(job) {
            return None;
        }
        let cutoff = time(&job.ts)?;
        let start = time(&job.root)?;
        for turn in history {
            for (ts, author, text) in [
                (&turn.ts, turn.actor.as_str(), &turn.question),
                (&turn.reply_ts, "Hoot", &turn.answer),
            ] {
                if let Some(at) = time(ts).filter(|at| *at > start && *at < cutoff) {
                    self.messages
                        .entry(at)
                        .or_insert_with(|| json!({"ts":ts,"author":author,"text":text}));
                }
            }
        }
        let (_, root) = self.messages.pop_first()?;
        self.incomplete |= self.messages.len() > REPLIES;
        let mut replies: Vec<_> = self.messages.into_values().rev().take(REPLIES).collect();
        replies.reverse();
        tracing::info!(
            event = "slack.thread",
            count = replies.len(),
            "Slack replies selected"
        );
        Some(json!({"root":root,"replies":replies,"incomplete":self.incomplete}))
    }
}

impl Client {
    pub(super) async fn read_thread(&self, job: &Job) -> Option<Thread> {
        if job.team_id != self.config.team_id
            || job.generation != self.config.generation
            || !valid_id(&job.channel, "C")
            || job.actor == self.config.bot_user_id
            || time(&job.root)? >= time(&job.ts)?
        {
            return None;
        }
        let bot = &self.config.bot_user_id;
        let mut result = Thread {
            incomplete: true,
            ..Thread::default()
        };
        // Slack pages run oldest first. On overflow sample a narrow tail as
        // well, without walking an arbitrarily long incident thread.
        let end = time(&job.ts)?;
        let window = ((end - time(&job.root)?) / 10).clamp(1, 3_600_000_000);
        let tail = format!(
            "{}.{:06}",
            (end - window) / 1_000_000,
            (end - window) % 1_000_000
        );
        for oldest in [&job.root, &tail] {
            let request = self.get("conversations.replies").query(&[
                ("channel", &*job.channel),
                ("ts", &job.root),
                ("latest", &job.ts),
                ("oldest", oldest),
                ("inclusive", "true"),
                ("limit", "100"),
            ]);
            let Ok(page) = read(request).await else { break };
            let batch = Thread::from_page(job, &page, bot);
            if oldest == &job.root {
                result = batch;
                if !has_more(&page) || time(&tail)? <= time(&job.root)? {
                    break;
                }
            } else {
                result.messages.extend(batch.messages);
            }
        }
        if !result.has_root(job) {
            let page = read(self.get("conversations.history").query(&[
                ("channel", &*job.channel),
                ("latest", &job.root),
                ("inclusive", "true"),
                ("limit", "1"),
            ]))
            .await
            .ok()?;
            let mut exact = Thread::from_page(job, &page, bot);
            if !exact.has_root(job) {
                return None;
            }
            result
                .messages
                .insert(time(&job.root)?, exact.messages.pop_first()?.1);
            result.incomplete = true;
        }
        Some(result)
    }
}

impl Thread {
    pub(super) fn exact(mut self, ts: &str) -> Option<Value> {
        self.messages.remove(&time(ts)?).filter(|m| m["ts"] == ts)
    }
}
