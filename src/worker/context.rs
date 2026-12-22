use super::*;
use crate::{Turn, providers::openrouter::history, slack::Thread};
use rig_agent::completion::Message;
use serde_json::{Value, json};

#[derive(Default)]
pub(crate) struct Initial {
    history: Vec<Turn>,
    thread: Option<Thread>,
    checkpoint: Option<String>,
    project: Option<Value>,
    discovery: Option<Value>,
    pub(crate) remote: Vec<(String, String, Value)>,
    /// Host-recorded MCP routes that ran earlier in this thread.
    pub(crate) used: Vec<(String, String)>,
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
    context.discovery =
        match discovery::context(app, job, &mut context.remote, &mut context.used).await {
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
    for (seq, t) in page.turns {
        if t.ts == job.root {
            root = Some(t.clone());
        }
        if seq > through {
            context.history.push(t);
        }
    }
    if follow_up(job) && !page.forgotten {
        if let Some(handoff) = crate::slack::handoff::continuation(app, job).await? {
            context.history.push(handoff);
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

impl Initial {
    pub(super) fn pending(&self, job: &Job) -> Option<&str> {
        self.history
            .last()
            .filter(|t| t.actor == job.actor && pending_reply(&t.answer, &job.text))
            .map(|t| t.ts.as_str())
    }
    /// Whether any attached context was written by someone or something
    /// other than the requester's current message. The gap flag is host-made.
    pub(crate) fn outside(&self) -> bool {
        self.active()
            || self.thread.is_some()
            || self.project.is_some()
            || self.discovery.is_some()
            || !self.remote.is_empty()
    }
    pub(super) fn active(&self) -> bool {
        !self.history.is_empty() || self.checkpoint.is_some()
    }
    // Attach only after tool schemas and independently scoped Notes are on
    // the wire. The original user message may include explicit lookup data.
    pub(crate) fn attach(&self, job: &Job, body: &mut Value, cap: usize, smart: bool) {
        self.attach_with(job, body, cap, smart, None);
    }

    pub(crate) fn attach_with(
        &self,
        job: &Job,
        body: &mut Value,
        cap: usize,
        smart: bool,
        history_tokens: Option<usize>,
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
                input["untrusted_slack_thread"] = json!(snapshot.clone().context(job, turns));
            } else {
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
        let n = self.history.len();
        let messages: Vec<_> = self
            .history
            .iter()
            .flat_map(|t| {
                [
                    Arc::new(Message::user(format!("{}: {}", t.actor, t.question))),
                    Arc::new(Message::assistant(&t.answer)),
                ]
            })
            .collect();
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
    fn any_attached_context_is_outside_content_and_a_bare_request_is_not() {
        let turn = Turn {
            ts: "110.000001".into(),
            reply_ts: "110.000002".into(),
            actor: "U1".into(),
            question: "earlier".into(),
            answer: "what an earlier run read".into(),
        };
        assert!(!Initial::default().outside());
        // A gap is the host's own note that history is missing.
        assert!(
            !Initial {
                gap: true,
                missing: true,
                count: 12,
                ..Default::default()
            }
            .outside()
        );
        for attached in [
            Initial {
                history: vec![turn],
                ..Default::default()
            },
            Initial {
                thread: Some(Thread::default()),
                ..Default::default()
            },
            Initial {
                checkpoint: Some("summary".into()),
                ..Default::default()
            },
            Initial {
                project: Some(json!({"goal":"ship"})),
                ..Default::default()
            },
            Initial {
                discovery: Some(json!({"known_tools":[]})),
                ..Default::default()
            },
            Initial {
                remote: vec![("mcp".into(), "shared".into(), json!({"name":"search"}))],
                ..Default::default()
            },
        ] {
            assert!(attached.outside());
        }
    }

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
}
