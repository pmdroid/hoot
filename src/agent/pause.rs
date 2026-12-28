//! A write that needs approval stops the Rig run. Rig hands back the
//! conversation, and the approval continues it with the write's result.
use super::*;
use crate::{App, Job, limits::Limits, tools::Action};
use base64::{Engine, engine::general_purpose::STANDARD};
use rig_agent::{
    agent::{CompletionCallAction, CompletionCallEvent},
    completion::{
        Message,
        message::{ToolResultContent, UserContent},
    },
};
use tokio::time::Instant;

#[derive(serde::Serialize, Deserialize)]
pub(crate) struct Saved {
    /// Everything up to the write, ending with the results of its batch.
    messages: Vec<Message>,
    /// The call that waits, as the model named it.
    call: String,
    action: Action,
    completed: Vec<Action>,
    pub(super) declined: bool,
    budget: Value,
    reads: Value,
    discovery: Value,
    limits: Limits,
    question: String,
    model: String,
    links: std::collections::BTreeMap<String, String>,
    pins: Vec<(uuid::Uuid, i64)>,
}

tokio::task_local! {
    static CONTINUE:Mutex<Option<Saved>>;
}
pub(super) fn take() -> Option<Saved> {
    CONTINUE
        .try_with(|slot| slot.lock().unwrap().take())
        .ok()
        .flatten()
}
impl Saved {
    pub(super) fn restore(
        self,
        budget: &mut openrouter::Budget,
        notes: &Shared,
        offer: &Offer,
        policy: &crate::broker::mcp::reads::Policy,
    ) -> Option<Vec<Message>> {
        budget.restore(self.budget)?;
        offer.restore_discovery(self.discovery)?;
        let mut notes = notes.lock().ok()?;
        notes.reads.restore(policy, self.reads);
        notes.links = self.links;
        notes.completed = self.completed;
        let mut messages = self.messages;
        exchange::rename(&mut messages, &|name| {
            offer.offered_name(name).unwrap_or_else(|| name.to_owned())
        });
        Some(messages)
    }
}

pub(super) struct Pause {
    notes: Shared,
    imports: Option<(Arc<Offer>, plugin::Dispatch)>,
}
impl Pause {
    pub(super) fn new(notes: Shared) -> Self {
        Self {
            notes,
            imports: None,
        }
    }

    pub(super) fn guard_imports(
        mut self,
        offer: Arc<Offer>,
        dispatch: Option<plugin::Dispatch>,
    ) -> Self {
        self.imports = dispatch.map(|dispatch| (offer, dispatch));
        self
    }
}
impl AgentHook for Pause {
    async fn on_completion_call(
        &self,
        _: &HookContext,
        event: CompletionCallEvent<'_>,
    ) -> CompletionCallAction {
        if let Some((offer, dispatch)) = &self.imports
            && let Err(error) = offer.check_imports(dispatch).await
        {
            dispatch.mark_failure(error);
            return CompletionCallAction::stop("Imported MCP reference is no longer approved");
        }
        self.notes.lock().unwrap().messages = event
            .history
            .iter()
            .cloned()
            .chain([Arc::new(event.prompt.clone())])
            .collect();
        CompletionCallAction::Continue
    }
    async fn on_outcome(&self, _: &HookContext, event: OutcomeEvent<'_>) -> OutcomeAction {
        let mut notes = self.notes.lock().unwrap();
        // Rig runs calls one after another, so this is the call that drafted.
        if let Some((Action::Plugin(_) | Action::Native(_), _)) = &notes.draft {
            notes.pending = event.call_id.map(|id| id.wire().into_owned());
            return OutcomeAction::stop("Awaiting confirmation");
        }
        OutcomeAction::proceed()
    }
}

/// Give the waiting call its result. The later calls of its batch never ran,
/// and a stale batch is not dispatched on resume.
fn settle(messages: &mut [Message], call: &str, result: &str) -> Option<()> {
    let Some(Message::User { content }) = messages.last_mut() else {
        return None;
    };
    let mut found = false;
    for part in content {
        let UserContent::ToolResult(part) = part else {
            continue;
        };
        let text = match (part.call.wire() == call, found) {
            (true, true) => return None,
            (true, false) => {
                found = true;
                part.is_error = false;
                result
            }
            (false, true) => "Deferred. This did not run. Request separately if needed.",
            (false, false) => continue,
        };
        part.content = vec![ToolResultContent::text(text)];
    }
    found.then_some(())
}

const MAX_CHECKPOINT: usize = 2 * 1024 * 1024;

/// Only shorten evidence. Keep message pairs, IDs, the pending batch, host
/// receipts, grant dependencies and the replay ledger intact.
fn compact_evidence(messages: &mut [Message], room: usize) {
    let split = messages.len().saturating_sub(1);
    for msg in &mut messages[..split] {
        if let Message::User { content } = msg {
            for part in content {
                if let UserContent::ToolResult(result) = part {
                    for item in &mut result.content {
                        match item {
                            ToolResultContent::Text(text) => {
                                text.text = openrouter::compact::evidence(&text.text, room)
                            }
                            ToolResultContent::Json { value } => {
                                let clipped =
                                    openrouter::compact::evidence(&value.to_string(), room);
                                if let Ok(data) = serde_json::from_str(&clipped) {
                                    *value = data;
                                }
                            }
                            _ => (),
                        }
                    }
                }
            }
        }
    }
}

pub(super) fn seal(
    app: &App,
    j: &Job,
    input: &Input<'_>,
    notes: &mut Notes,
    budget: &openrouter::Budget,
    offer: &Offer,
) -> Option<String> {
    if offer.imported_used() {
        // A paused write cannot carry externally imported text into a resumed turn.
        return None;
    }
    let limits = input.limits;
    let (action, _) = notes.draft.as_ref()?;
    // The names this run used may belong to other tools when it continues.
    let mut messages = std::mem::take(&mut notes.stopped);
    for message in &mut messages {
        if let Message::User { content } = message {
            for part in content {
                if let UserContent::ToolResult(result) = part {
                    for item in &mut result.content {
                        if matches!(item, ToolResultContent::Image(_)) {
                            *item = ToolResultContent::text(openrouter::vision::OMITTED);
                        }
                    }
                }
            }
        }
    }
    exchange::rename(&mut messages, &|name| offer.stored_name(name));
    let mut saved = Saved {
        call: notes.pending.take()?,
        messages,
        action: action.clone(),
        completed: notes.completed.clone(),
        declined: false,
        budget: budget.snapshot()?,
        reads: notes.reads.snapshot(&app.config.mcp_reads)?,
        discovery: offer.discovery_state()?,
        limits,
        model: j.model.clone(),
        question: input.question.into(),
        links: notes.links.clone(),
        pins: j.recalled.lock().ok()?.clone(),
    };
    let encode = |s: &Saved| serde_json::to_vec(s).ok().map(zeroize::Zeroizing::new);
    let mut bytes = encode(&saved)?;
    for cap in [8192, 1024, 256] {
        if bytes.len() <= MAX_CHECKPOINT {
            break;
        }
        compact_evidence(&mut saved.messages, cap);
        // The budget duplicates earlier tool results for local fallback.
        if let Some(results) = saved.budget["results"].as_array_mut() {
            for result in results {
                if let Some(text) = result[1].as_str() {
                    result[1] = Value::String(openrouter::compact::evidence(text, cap));
                }
            }
        }
        bytes = encode(&saved)?;
    }
    if bytes.len() > MAX_CHECKPOINT {
        return None;
    }
    Some(STANDARD.encode(crate::visuals::seal(&app.config, j.id, "rig_run", &bytes).ok()?))
}

pub(crate) async fn resume(
    app: &App,
    j: &Job,
    id: uuid::Uuid,
    p: &Value,
    data: Option<Value>,
    original: &mut String,
    outer: Instant,
) -> Result<(), &'static str> {
    let encoded = p["rig_run"].as_str().ok_or("missing_checkpoint")?;
    if p["ephemeral"] != true {
        return Err("private_receipt_required");
    }
    let bytes = zeroize::Zeroizing::new(
        crate::visuals::open_unlabelled(
            &app.config,
            id,
            "rig_run",
            &STANDARD.decode(encoded).map_err(|_| "decode")?,
        )
        .map_err(|_| "decode")?,
    );
    let mut saved: Saved = serde_json::from_slice(&bytes).map_err(|_| "decode")?;
    original.clone_from(&saved.question);
    if saved.model != j.model {
        return Err("model_changed");
    }
    if json!(saved.action) != p["action"] {
        return Err("tool_mismatch");
    }
    let tool = match &saved.action {
        Action::Plugin(call) => call.tool.clone(),
        Action::Native(call) => call.tool.clone(),
        _ => return Err("invalid_call"),
    };
    saved.declined = data.is_none();
    saved.completed.push(saved.action.clone());
    let approved = data.is_some();
    let result = match data {
        Some(value) => json!({"status":"executed","truncated":value["truncated"]==true,"result":value,"note":"Executed after approval. Use this data. Do not repeat this action."}),
        None => json!({"status":"declined","note":"Declined by requester. Do not retry or propose this change again."}),
    }.to_string();
    settle(&mut saved.messages, &saved.call, &result).ok_or("tool_mismatch")?;
    saved.budget["results"]
        .as_array_mut()
        .ok_or("missing_evidence")?
        .push(json!([tool, result]));
    // The thread remembers the write even if the model cannot continue.
    *j.exchange.lock().unwrap() = exchange::capture(
        &saved
            .messages
            .iter()
            .cloned()
            .map(Arc::new)
            .collect::<Vec<_>>(),
        &str::to_owned,
    );
    let question = saved.question.clone();
    let mut job = j.clone();
    job.text = question.clone();
    job.edit_of = Some(id);
    job.mcp_ticket = None;
    // Keep the dependencies of the encrypted transcript exact. In particular,
    // updating a pin would not replace the old text in the saved run. Isolate
    // these pins from the approval job so its outcome can still be delivered.
    job.recalled = Arc::new(Mutex::new(saved.pins.clone()));
    crate::recall::recheck(app, &job)
        .await
        .map_err(|_| "memory_changed")?;
    // Time restarts after approval. The live channel balance applies to
    // every dispatch, including continuations saved before the migration.
    saved.limits.duration = app.config.limits.run().duration;
    let limits = saved.limits;
    let deadline = (Instant::now() + limits.duration).min(outer);
    let key = Arc::new(
        crate::settings::run_secret(app, "openrouter", j.scope_revision)
            .await
            .map_err(|_| "model_unavailable")?,
    );
    let scope = Arc::new((app.clone(), job.clone()));
    let send = scope.clone();
    let answer = CONTINUE
        .scope(
            Mutex::new(Some(saved)),
            Box::pin(super::run(
                Input {
                    limits,
                    deadline,
                    model: &j.model,
                    tools: true,
                    question: &question,
                    history: None,
                    coding: None,
                },
                Some(scope),
                move |body| {
                    let s = send.clone();
                    let key = key.clone();
                    async move {
                        crate::worker::authorized(&s.0, &s.1, &[crate::Operation::ModelInput])
                            .await
                            .map_err(crate::policy::audience::failure)?;
                        crate::costs::chat(&s.0, &s.1, &key, &body)
                            .await
                            .map_err(Failure::model_error)
                    }
                },
                |_| async { Err(Failure::Model) },
            )),
        )
        .await
        .map_err(|_| "continuation_stopped")?;
    crate::worker::authorized(app, &job, &[crate::Operation::Deliver])
        .await
        .map_err(|_| "delivery_denied")?;
    // The next card and the reply to a cancelled one stay private.
    let public = approved && answer.notes.draft.is_none();
    let text = if let Some((action, target)) = answer.notes.draft {
        if !matches!(action, Action::Plugin(_) | Action::Native(_))
            || answer.notes.checkpoint.is_none()
        {
            return Err("unsupported_continuation");
        }
        crate::actions::stage_run(app, j, action, target, answer.notes.checkpoint)
            .await
            .map_err(|_| "stage_failed")?
    } else {
        crate::worker::response(
            &app.tools.registry,
            &answer.text,
            &answer.notes.links,
            j.pinned_grants(),
        )
        .map_err(|_| "render_failed")?
    };
    if text.trim().is_empty() {
        return Err("empty_continuation");
    }
    store_reply(app, j, &text, public)
        .await
        .map_err(|_| "store_failed")
}

pub(crate) async fn store_reply(
    app: &App,
    j: &Job,
    text: &str,
    public: bool,
) -> anyhow::Result<()> {
    let sealed = crate::visuals::seal(&app.config, j.id, "approved_reply", text.as_bytes())?;
    let pins = j.recalled.lock().unwrap().clone();
    let result = sqlx::query("UPDATE queue_runs SET continuation_reply=$3,recalled=$4,reply_state=CASE WHEN $5 THEN 'public' END WHERE id=$1 AND token=$2 AND stage='read' AND lease_until>now()")
      .bind(j.id).bind(j.token).bind(sealed).bind(sqlx::types::Json(pins)).bind(public).execute(&app.db).await?;
    anyhow::ensure!(result.rows_affected() == 1, "continuation lease lost");
    Ok(())
}

#[test]
fn only_the_waiting_call_gets_the_result() {
    use rig_agent::completion::message::{ToolCall, ToolFunction, ToolName};
    let call = |id: &str| {
        let name = ToolName::new("dispatch").unwrap();
        ToolCall::from_wire(id, ToolFunction::new(name, json!({"name":id})))
    };
    let batch = |ids: &[&str]| {
        let results = ids
            .iter()
            .map(|id| call(id).result(vec![ToolResultContent::text("not run")]))
            .collect();
        vec![
            Message::user("Read and write"),
            Message::tool_results(results),
        ]
    };
    let mut long = batch(&["read", "write", "later"]);
    let name = ToolName::new("read").unwrap();
    let read = ToolCall::from_wire("earlier", ToolFunction::new(name, json!({})));
    long.insert(
        0,
        Message::tool_results(vec![read.result(vec![ToolResultContent::text(
            "x".repeat(MAX_CHECKPOINT + 1),
        )])]),
    );
    compact_evidence(&mut long, 8192);
    assert!(serde_json::to_vec(&long).unwrap().len() < MAX_CHECKPOINT);
    settle(&mut long, "write", "verified").unwrap();
    assert!(
        long.last()
            .unwrap()
            .results()
            .any(|r| r.content[0].to_text("") == "verified")
    );
    let mut messages = batch(&["read", "write", "later"]);
    settle(&mut messages, "write", "approved").unwrap();
    let results: Vec<_> = messages[1]
        .results()
        .map(|r| r.content[0].to_text(""))
        .collect();
    assert_eq!(results[..2], ["not run", "approved"]);
    assert!(results[2].starts_with("Deferred"));
    assert!(settle(&mut messages, "unknown", "approved").is_none());
    assert!(settle(&mut batch(&["same", "same"]), "same", "approved").is_none());
}
