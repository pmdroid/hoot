use super::*;
use crate::{Turn, providers::openrouter::history, slack::Thread};
use rig_agent::completion::Message;
use serde_json::{Value, json};

#[derive(Default)]
pub(crate) struct Initial {
    history: Vec<Turn>,
    /// Stored tool messages of each turn in `history`.
    tools: Vec<Vec<Message>>,
    thread: Option<Thread>,
    checkpoint: Option<String>,
    project: Option<Value>,
    discovery: Option<Value>,
    pub(crate) remote: Vec<(String, String, Value)>,
    gap: bool,
    pub(super) missing: bool,
    count: usize,
}

pub(super) async fn initial(app: &App, job: &Job) -> Result<Arc<Initial>> {
    let mut context = Initial {
        count: app.config.threads.turns as usize,
        ..Default::default()
    };
    if job.watch_parent.is_some() || job.ts.starts_with("button:") {
        return Ok(Arc::new(context));
    }
    let page = queue::history::read(app, job, None, 50, Some(summary::FORMAT)).await?;
    context.project = page.project;
    context.discovery = match discovery::context(app, job, &mut context.remote).await {
        Ok(data) => data,
        Err(_) => {
            tracing::warn!(event = "plugin.discovery", reason = "cache_unavailable");
            None
        }
    };
    let mut root = page.root;
    let mut through = 0;
    context.gap = page.gap;
    if let Some(c) = page.checkpoint {
        match summary::Snapshot::recall(app, job, &c).await {
            Ok(text) => {
                context.checkpoint = Some(text);
                through = c.through;
            }
            Err(_) => context.gap = true,
        }
    }
    for (seq, mut t) in page.turns {
        let tools = std::mem::take(&mut t.tools);
        if t.ts == job.root {
            root = Some(t.clone());
        }
        if seq > through {
            context.history.push(t);
            context.tools.push(tools);
        }
    }
    if follow_up(job) && !page.forgotten {
        if let Some(handoff) = crate::slack::handoff::continuation(app, job).await? {
            context.history.push(handoff);
            context.tools.push(Vec::new());
        }
        let mut snapshot = timeout(Duration::from_secs(12), app.slack.thread(job))
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
        authorized(app, job, &[Operation::History, Operation::ModelInput])
            .await
            .context("job authorization lost")?;
        snapshot.filter(app, job, &context.history).await?;
        let missing_root = snapshot.clone().context(job, &[]).is_none();
        if let Some(mut t) = root {
            t.reply_ts.clear();
            snapshot.merge(job, &[t]);
        }
        if missing_root {
            snapshot.partial();
            context.gap = true;
            context.missing = context.project.is_none()
                && context.history.is_empty()
                && context.checkpoint.is_none()
                && snapshot
                    .clone()
                    .context(job, &[])
                    .is_none_or(|v| v["root"].is_null() && v["replies"] == json!([]));
        }
        context.thread = Some(snapshot);
    }
    Ok(Arc::new(context))
}

fn pair(turn: &Turn) -> [Arc<Message>; 2] {
    [
        Arc::new(Message::user(format!(
            "{} at {}: {}",
            turn.actor, turn.ts, turn.question
        ))),
        Arc::new(Message::assistant(&turn.answer)),
    ]
}

impl Initial {
    pub(super) fn pending(&self, job: &Job) -> Option<&str> {
        self.history
            .last()
            .filter(|t| t.actor == job.actor && pending_reply(&t.answer, &job.text))
            .map(|t| t.ts.as_str())
    }
    pub(super) fn active(&self) -> bool {
        !self.history.is_empty() || self.checkpoint.is_some()
    }
    /// The first turn that fits `window`: tokens and bytes.
    fn first(&self, (tokens, bytes): (usize, usize)) -> usize {
        let mut left = bytes.min(16384);
        let n = self.history.len();
        let mut first = n;
        while first > n.saturating_sub(self.count) {
            let turn = &self.history[first - 1];
            let size = turn.question.len() + turn.answer.len() + 64;
            let Some(rest) = left.checked_sub(size) else {
                break;
            };
            left = rest;
            first -= 1;
        }
        let messages: Vec<_> = self.history[first..].iter().flat_map(pair).collect();
        let boundaries: Vec<_> = (0..=n - first).map(|i| 2 * i).collect();
        first + history::recent_start(&messages, &boundaries, self.count, tokens)
    }

    /// Names of the tools the thread's stored calls used, newest first.
    pub(crate) fn recent_tools(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for message in self.tools.iter().rev().flat_map(|turn| turn.iter().rev()) {
            if let Message::Assistant(turn) = message {
                for call in turn.tool_calls() {
                    let name = call.function.name.as_str();
                    if !names.iter().any(|known| known == name) {
                        names.push(name.to_owned());
                    }
                }
            }
        }
        names
    }

    /// Earlier turns as one Rig conversation. Questions and answers come
    /// first; what the newest turns read fills the room that is left.
    pub(crate) fn conversation(
        &self,
        window: (usize, usize),
        tools: bool,
        offered: impl Fn(&str) -> bool,
    ) -> Vec<Message> {
        let first = self.first(window);
        let turns = &self.history[first..];
        let used: usize = turns
            .iter()
            .map(|t| t.question.len() + t.answer.len() + 64)
            .sum();
        let mut left = window.1.saturating_sub(used);
        let mut from = self.history.len();
        while tools && from > first {
            let size = json!(self.tools[from - 1]).to_string().len();
            let Some(rest) = left.checked_sub(size) else {
                break;
            };
            left = rest;
            from -= 1;
        }
        let mut messages = Vec::new();
        for (i, turn) in turns.iter().enumerate() {
            let [question, answer] = pair(turn);
            messages.push(Arc::unwrap_or_clone(question));
            if tools && first + i >= from {
                let read = self.tools[first + i].clone();
                messages.extend(crate::agent::exchange::renumber(read, i, &offered));
            }
            messages.push(Arc::unwrap_or_clone(answer));
        }
        messages
    }

    // Attach only after tool schemas and independently scoped Notes are on
    // the wire. The original user message may include explicit lookup data.
    pub(crate) fn attach(&self, job: &Job, body: &mut Value, cap: usize, smart: bool) {
        self.attach_with(job, body, cap, smart, None, None);
    }

    pub(crate) fn attach_with(
        &self,
        job: &Job,
        body: &mut Value,
        cap: usize,
        smart: bool,
        history_tokens: Option<usize>,
        native: Option<(usize, usize)>,
    ) {
        if (smart || self.discovery.is_none())
            && self.project.is_none()
            && self.thread.is_none()
            && self.history.is_empty()
            && self.checkpoint.is_none()
            && !self.gap
        {
            return;
        }
        let Some(messages) = body["messages"].as_array() else {
            return;
        };
        let Some(index) = messages.iter().rposition(|m| m["role"] == "user") else {
            return;
        };
        let Some(original) = messages[index]["content"].as_str() else {
            return;
        };
        let base = if smart {
            serde_json::from_str(original).unwrap_or_default()
        } else {
            json!({"current":original,"current_speaker":job.actor})
        };
        let fixed = body.to_string().len() - messages[index]["content"].to_string().len();
        let room = cap.saturating_sub(fixed);
        // Rig already carries these turns as messages. The envelope adds only
        // what is not part of the conversation with Hoot.
        let native = native.map(|window| self.first(window));
        let render = |first: usize, checkpoint: Option<&String>| {
            let mut input = base.clone();
            if !smart && let Some(project) = &self.project {
                input["untrusted_project"] = project.clone();
            }
            let turns = &self.history[first..];
            // Existing authorized Hoot answers contain the reserved footer, not
            // raw Slack messages, quoted snippets, tool output, or user input.
            if let Some(receipt) = turns
                .iter()
                .rev()
                .filter(|turn| turn.actor == job.actor)
                .find_map(|turn| {
                    turn.answer
                        .lines()
                        .find(|line| line.starts_with("Sources (Hoot): "))
                })
            {
                input["host_native_read_history"] = json!({
                    "latest_receipt": receipt,
                    "guidance": "For questions about earlier tool use, use this Hoot receipt. Returned data, empty output and unavailable reads are different. Do not run tools merely to answer what ran before."
                });
            }

            if let Some(snapshot) = &self.thread {
                input["untrusted_slack_thread"] = json!(
                    snapshot
                        .clone()
                        .context(job, if native.is_some() { &[] } else { turns })
                );
            } else if native.is_none() {
                input["recent_thread"] = json!(turns);
            }
            if let Some(text) = checkpoint {
                input["untrusted_thread_checkpoint"] = json!(text);
            }
            if self.gap || first > 0 || (checkpoint.is_none() && self.checkpoint.is_some()) {
                input["missing_history"] = json!(true);
            }
            if !smart && let Some(discovery) = &self.discovery {
                input["untrusted_discovery"] = discovery.clone();
                let enriched = json!(input.to_string());
                if enriched.to_string().len() <= room {
                    return enriched;
                }
                input.as_object_mut().unwrap().remove("untrusted_discovery");
            }
            json!(input.to_string())
        };
        if let Some(first) = native {
            let mut value = render(first, self.checkpoint.as_ref());
            if value.to_string().len() > room {
                value = render(first, None);
            }
            body["messages"][index]["content"] = value;
            return;
        }
        let n = self.history.len();
        let messages: Vec<_> = self.history.iter().flat_map(pair).collect();
        let boundaries: Vec<_> = (0..=n).map(|i| 2 * i).collect();
        let (count, tokens) = if smart {
            (self.count.min(3), 800)
        } else {
            (self.count, history_tokens.unwrap_or(summary::RECENT))
        };
        let mut checkpoint = self.checkpoint.as_ref().filter(|_| !smart);
        let mut fallback = None;
        loop {
            let reserved = render(n, checkpoint).to_string().len();
            let first = history::recent_start(
                &messages,
                &boundaries,
                count,
                tokens.min(room.saturating_sub(reserved)),
            );
            for i in first..=n {
                let value = render(i, checkpoint);
                let bytes = value.to_string().len();
                if bytes <= room
                    && bytes.saturating_sub(reserved) <= if smart { 3000 } else { 16384 }
                {
                    if i < n || n == 0 {
                        body["messages"][index]["content"] = value;
                        return;
                    }
                    fallback.get_or_insert(value);
                    break;
                }
            }
            if checkpoint.take().is_none() {
                break;
            }
        }
        body["messages"][index]["content"] = fallback.unwrap_or_else(|| render(n, None));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_envelopes_keep_complete_pairs_inside_both_limits() {
        let mut job = crate::fixtures::job("100.000001");
        job.ts = "400.000001".into();
        let history: Vec<_> = (0..60)
            .map(|i| Turn {
                ts: format!("{}.000001", 110 + i),
                reply_ts: format!("{}.000002", 110 + i),
                actor: "U1".into(),
                question: format!("question[{i}] {}", "🦉".repeat(400)),
                answer: format!("answer[{i}] {}", "語".repeat(400)),
                tools: Vec::new(),
                private: None,
            })
            .collect();
        for thread in [
            None,
            Some(Thread::from_page(
                &job,
                &json!({"messages":[
                    {"ts":job.root,"user":"U1","text":"Original goal"},
                    {"ts":"169.000001","user":"U1","thread_ts":job.root,"text":history[59].question},
                    {"ts":"401.000001","user":"U1","thread_ts":job.root,"text":"future"}
                ]}),
                "UHOOT",
            )),
        ] {
            let initial = Initial {
                thread,
                history: history.clone(),
                checkpoint: Some("chosen PR 72".into()),
                count: 12,
                ..Default::default()
            };
            let mut body = json!({"messages":[{"role":"system","content":"instructions"},
                {"role":"user","content":"approved Notes"},
                {"role":"user","content":"current question"}],"tools":["schema".repeat(400)]});
            initial.attach(&job, &mut body, 24000, false);
            let wire = body.to_string();
            assert!(wire.len() <= 24000 && wire.contains("missing_history"));
            for marker in [
                "approved Notes",
                "chosen PR 72",
                "current question",
                "U2",
                "question[59]",
                "answer[59]",
            ] {
                assert_eq!(wire.matches(marker).count(), 1, "{marker}");
            }
            assert!(!wire.contains("future") && !wire.contains("answer[48]"));
            for i in 0..60 {
                assert_eq!(
                    wire.contains(&format!("question[{i}]")),
                    wire.contains(&format!("answer[{i}]"))
                );
            }
        }
    }

    #[test]
    fn a_conversation_keeps_answers_before_tool_results() {
        use rig_agent::completion::message::{ToolCall, ToolFunction, ToolName, ToolResultContent};
        let read = |n: usize| {
            let name = ToolName::new("http_detail").unwrap();
            let call = ToolCall::from_wire("call", ToolFunction::new(name, json!({"id":n})));
            let result = call.result(vec![ToolResultContent::text("r".repeat(3000))]);
            vec![
                Message::Assistant(rig_agent::completion::message::AssistantMessage::new(vec![
                    rig_agent::completion::message::AssistantContent::ToolCall(call),
                ])),
                Message::tool_results(vec![result]),
            ]
        };
        let initial = Initial {
            count: 4,
            history: (0..6)
                .map(|i| Turn {
                    ts: format!("{}.000001", 110 + i),
                    reply_ts: format!("{}.000002", 110 + i),
                    actor: "U1".into(),
                    question: format!("question[{i}]"),
                    answer: format!("answer[{i}]"),
                    tools: Vec::new(),
                    private: None,
                })
                .collect(),
            tools: (0..6).map(read).collect(),
            ..Default::default()
        };
        let wire = |bytes, tools| {
            let messages = initial.conversation((4096, bytes), tools, |_| true);
            assert!(rig_core::conversation::pairing::validate(&messages).is_ok());
            json!(messages).to_string()
        };
        // Four turns are in the window, and only the newest two results fit.
        let full = wire(8000, true);
        assert!(!full.contains("answer[1]") && full.contains("answer[2]"));
        assert!(full.contains("question[5]") && full.contains("U1 at 115.000001"));
        assert!(full.contains("past_3_0") && full.contains("past_2_0"));
        assert!(!full.contains("past_1_0"));
        let plain = wire(8000, false);
        assert!(plain.contains("answer[2]") && !plain.contains("past_"));
    }
}
