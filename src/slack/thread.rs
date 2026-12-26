//! Ephemeral evidence for one admitted Slack event. No model-supplied selectors.
use super::{Client, Job, Value, json, read, timestamp, valid_id};
use crate::Turn;
use std::collections::{BTreeMap, BTreeSet};

#[cfg(test)]
mod tests;

const REPLIES: usize = 8;
const ROOT_BYTES: usize = 4000;
const REPLY_BYTES: usize = 1000;

#[derive(Default, Clone)]
pub struct Thread {
    messages: BTreeMap<u64, Value>,
    incomplete: bool,
    filtered_root: bool,
}

/// One live message as it is quoted to the model.
pub(crate) struct Quoted {
    pub(crate) ts: String,
    pub(crate) author: String,
    pub(crate) text: String,
}

impl Quoted {
    pub(crate) fn before(&self, ts: &str) -> bool {
        time(&self.ts) < time(ts)
    }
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
            || super::private_message(item)
            || item["is_msg_unfurl"] == true
            || item["is_app_unfurl"] == true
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

/// The text of a message as Hoot reads a thread's first post.
pub(super) fn root_text(m: &Value) -> String {
    readable(m, ROOT_BYTES).0
}

fn has_more(page: &Value) -> bool {
    page["has_more"] == true
        || page["response_metadata"]["next_cursor"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
}

fn slack_time(at: u64) -> String {
    format!("{}.{:06}", at / 1_000_000, at % 1_000_000)
}

// Slack can signal another time-based page without returning a cursor. Use
// only a timestamp from the server's scoped response, and advance past it.
fn next_oldest(job: &Job, page: &Value, oldest: &str) -> Option<String> {
    let lower = time(oldest)?;
    let cutoff = time(&job.ts)?;
    let next = page["messages"]
        .as_array()?
        .iter()
        .take(100)
        .filter(|m| {
            (m["ts"] == job.root || m["thread_ts"] == job.root)
                && m.get("thread_ts").is_none_or(|ts| ts == &job.root)
                && m.get("channel")
                    .is_none_or(|channel| channel == &job.channel)
                && ["team", "source_team", "user_team"]
                    .iter()
                    .all(|key| m.get(*key).is_none_or(|team| team == &job.team_id))
        })
        .filter_map(|m| m["ts"].as_str().and_then(time))
        .filter(|at| *at >= lower && *at < cutoff)
        .max()?
        .checked_add(1)?;
    (next < cutoff).then(|| slack_time(next))
}

impl Thread {
    pub(crate) fn from_page(job: &Job, page: &Value, bot: &str) -> Self {
        let mut result = Self {
            incomplete: page["messages"].as_array().is_none(),
            ..Self::default()
        };
        let mention = format!("<@{bot}>");
        let messages = page["messages"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        result.incomplete |= messages.len() > 100;
        for m in messages.iter().take(100) {
            let Some(ts) = m["ts"].as_str() else { continue };
            let Some(at) = time(ts) else { continue };
            let root = ts == job.root;
            let automated = m.get("bot_id").is_some()
                || m.get("bot_profile").is_some()
                || m.get("app_id").is_some()
                || m["subtype"] == "bot_message";
            if super::private_message(m)
                || m["blocks"][0]["block_id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("hoot:"))
                || m["user"] == "USLACKBOT"
                || time(&job.ts).is_none_or(|end| at >= end)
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
                || m.get("edited").is_some_and(|e| {
                    e["ts"]
                        .as_str()
                        .and_then(time)
                        .is_none_or(|t| Some(t) >= time(&job.ts))
                })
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
            // Explicit requests belong to the retained conversation even
            // after Slack retry identifiers have aged out.
            if (!automated && m["text"].as_str().is_some_and(|s| s.contains(&mention)))
                || automated
                    && (text.to_lowercase().contains("pull request") || text.contains("/pull/"))
            {
                result.filtered_root |= root;
                result.incomplete = true;
                continue;
            }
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

    pub(crate) fn partial(&mut self) {
        self.filtered_root = true;
        self.incomplete = true;
    }

    pub(crate) fn context(mut self, job: &Job, history: &[Turn]) -> Option<Value> {
        // Limit live Slack replies separately. Applying this after merge
        // would silently cap a configured 50-turn window at four pairs.
        let root_key = time(&job.root)?;
        let keep = REPLIES + usize::from(self.has_root(job));
        while self.messages.len() > keep {
            let at = *self.messages.keys().find(|at| **at != root_key)?;
            self.messages.remove(&at);
            self.incomplete = true;
        }
        self.merge(job, history)?;
        let root = if self.has_root(job) {
            self.messages.pop_first()?.1
        } else if self.filtered_root {
            Value::Null
        } else {
            return None;
        };
        let replies: Vec<_> = self.messages.into_values().collect();
        Some(json!({"root":root,"replies":replies,"incomplete":self.incomplete}))
    }

    /// The root and the newest live replies in order, and whether some are
    /// missing.
    pub(crate) fn messages(self, job: &Job) -> (Vec<Quoted>, bool) {
        let Some(found) = self.context(job, &[]) else {
            return (Vec::new(), false);
        };
        let text = |m: &Value, key: &str| m[key].as_str().unwrap_or_default().to_owned();
        let messages = std::iter::once(&found["root"])
            .chain(found["replies"].as_array().into_iter().flatten())
            .filter(|m| m.is_object())
            .map(|m| Quoted {
                ts: text(m, "ts"),
                author: text(m, "author"),
                text: text(m, "text"),
            })
            .collect();
        (messages, found["incomplete"] == true)
    }

    pub(crate) async fn filter(
        &mut self,
        app: &crate::App,
        job: &Job,
        history: &[Turn],
    ) -> anyhow::Result<()> {
        let times: Vec<_> = self
            .messages
            .values()
            .filter(|m| {
                m["author"]
                    .as_str()
                    .is_some_and(|a| a.starts_with(['U', 'W']))
            })
            .filter_map(|m| m["ts"].as_str().map(String::from))
            .collect();
        for ts in crate::queue::queued(app, job, &times).await? {
            if let Some(at) = time(&ts) {
                self.filtered_root |= ts == job.root;
                self.messages.remove(&at);
                self.incomplete |= !history.iter().any(|turn| turn.ts == ts);
            }
        }
        Ok(())
    }

    pub(crate) fn merge(&mut self, job: &Job, history: &[Turn]) -> Option<()> {
        let cutoff = time(&job.ts)?;
        let start = time(&job.root)?;
        for turn in history {
            for (ts, author, text) in [
                (&turn.ts, turn.actor.as_str(), &turn.question),
                (&turn.reply_ts, "Hoot", &turn.answer),
            ] {
                if let Some(at) = time(ts).filter(|at| *at >= start && *at < cutoff) {
                    self.messages
                        .entry(at)
                        .or_insert_with(|| json!({"ts":ts,"author":author,"text":text}));
                }
            }
        }
        Some(())
    }

    pub(crate) fn expanded(
        mut self,
        job: &Job,
        unavailable: bool,
        mut reference: impl FnMut(&str) -> Option<String>,
    ) -> Value {
        // One token per UTF-8 byte is a conservative byte-tokenizer bound.
        // Reserve space for the coverage envelope and JSON delimiters.
        const MAX_TOKENS: usize = 12_288;
        const MAX_BYTES: usize = 16_384;
        let mut left = MAX_BYTES.min(MAX_TOKENS) - 512;
        let mut messages = Vec::new();
        let mut truncated = false;
        let has_root = self.has_root(job);
        let root = has_root.then(|| self.messages.pop_first().unwrap().1);
        for mut m in root.into_iter().chain(self.messages.into_values().rev()) {
            if messages.len() == 48 {
                truncated = true;
                break;
            }
            // Account for the fixed-length ID before registering a citation.
            m["evidence_id"] = json!("0000000000000000");
            let text = m["text"].as_str().unwrap();
            if text.len() > ROOT_BYTES {
                m["text"] = json!(&text[..text.floor_char_boundary(ROOT_BYTES)]);
                truncated = true;
            }
            let Some(rest) = left.checked_sub(m.to_string().len() + 1) else {
                truncated = true;
                break;
            };
            m["evidence_id"] = json!(reference(m["ts"].as_str().unwrap()));
            left = rest;
            messages.push(m);
        }
        let offset = usize::from(has_root && !messages.is_empty());
        messages[offset..].reverse();
        json!({"coverage":{"from":messages.first().map(|m| &m["ts"]),"before":job.ts},
            "truncated":truncated || self.incomplete,"history_unavailable":unavailable,
            "root_unavailable": !has_root && job.ts != job.root,
            "gaps":unavailable || (!has_root && job.ts!=job.root) || self.incomplete || truncated,"messages":messages})
    }
}

impl Client {
    pub(super) async fn read_thread(&self, job: &Job, expanded: bool) -> Option<Thread> {
        if job.team_id != self.config.team_id
            || job.generation != self.config.generation
            || !valid_id(&job.channel, "C")
            || job.actor == self.config.bot_user_id
            || time(&job.root)? >= time(&job.ts)?
        {
            return None;
        }
        let bot = &self.config.bot_user_id;
        let mut result = Thread::default();
        // Slack pages run oldest first. On overflow sample a narrow tail as
        // well, without walking an arbitrarily long incident thread.
        let end = time(&job.ts)?;
        let window = ((end - time(&job.root)?) / 10).clamp(1, 3_600_000_000);
        let tail = slack_time(end - window);
        let mut cursor = String::new();
        let mut seen_cursors = BTreeSet::new();
        let mut oldest = job.root.clone();
        let pages = if expanded { 4 } else { 1 };
        for n in 0..=pages {
            let mut request = self.get("conversations.replies").query(&[
                ("channel", &*job.channel),
                ("ts", &job.root),
                ("latest", &job.ts),
                ("oldest", &oldest),
                ("inclusive", "true"),
                ("limit", "100"),
            ]);
            if !cursor.is_empty() {
                request = request.query(&[("cursor", &cursor)]);
            }
            let Ok(page) = read(request).await else {
                result.incomplete = true;
                break;
            };
            let batch = Thread::from_page(job, &page, bot);
            result.filtered_root |= batch.filtered_root;
            result.messages.extend(batch.messages);
            result.incomplete |= batch.incomplete;
            if !has_more(&page) {
                break;
            }
            if n + 1 < pages {
                let next_cursor = page["response_metadata"]["next_cursor"]
                    .as_str()
                    .unwrap_or_default();
                if (1..=512).contains(&next_cursor.len())
                    && !next_cursor.trim().is_empty()
                    && seen_cursors.insert(next_cursor.to_owned())
                {
                    cursor = next_cursor.to_owned();
                    continue;
                }
                if next_cursor.is_empty()
                    && let Some(next) = next_oldest(job, &page, &oldest)
                {
                    oldest = next;
                    cursor.clear();
                    continue;
                }
            }
            result.incomplete = true;
            if n == pages || time(&tail)? <= time(&oldest)? {
                break;
            }
            oldest = tail.clone();
            cursor.clear();
        }
        if !result.has_root(job) && !result.filtered_root {
            // The channel history fallback is only for the exact root. If it
            // is unavailable, preserve already filtered replies for explicit
            // expansion, but do not inject rootless automatic context.
            let root = read(self.get("conversations.history").query(&[
                ("channel", &*job.channel),
                ("latest", &job.root),
                ("inclusive", "true"),
                ("limit", "1"),
            ]))
            .await
            .ok()
            .and_then(|page| Thread::from_page(job, &page, bot).exact(&job.root));
            if let Some(root) = root {
                result.messages.insert(time(&job.root)?, root);
            } else if !expanded || result.messages.is_empty() {
                return None;
            }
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
