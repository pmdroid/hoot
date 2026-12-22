//! Rig's high-level runner exposes canonical turns through hooks. Mirror the
//! current turn in its serializable state machine and leave the draft unanswered.
use super::*;
use crate::{App, Job, limits::Limits, tools::Action};
use base64::{Engine, engine::general_purpose::STANDARD};
use rig_agent::{
    AgentRun,
    agent::{
        AgentRunStep, CompletionCallAction, CompletionCallEvent, ModelTurn, ModelTurnAction,
        ModelTurnFinished, PendingToolCall, RequestPatch,
    },
    completion::message::AssistantContent,
    run::TurnPolicy,
    tool::{ToolOutput, ToolResult, server::ToolServerHandle},
};
use tokio::time::Instant;

#[derive(serde::Serialize, Deserialize)]
pub(super) struct Binding {
    id: String,
    name: String,
    invocation: crate::tools::Invocation,
}

#[derive(serde::Serialize, Deserialize)]
pub(crate) struct Saved {
    #[serde(default)]
    binding: Option<Binding>,
    run: AgentRun,
    completed: Vec<crate::tools::Invocation>,
    pub(super) declined: bool,
    budget: Value,
    #[serde(default)]
    reads: Value,
    discovery: Value,
    limits: Limits,
    #[serde(default)]
    spare_time: std::time::Duration,
    question: String,
    model: String,
    links: std::collections::BTreeMap<String, String>,
    pins: Vec<(uuid::Uuid, i64)>,
    /// Outside content had entered the run. A checkpoint from before this
    /// field existed is read as marked.
    #[serde(default = "marked")]
    outside: bool,
}
fn marked() -> bool {
    true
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
    ) -> Option<AgentRun> {
        budget.restore(self.budget)?;
        offer.restore_discovery(self.discovery)?;
        let mut notes = notes.lock().ok()?;
        notes.reads.restore(policy, self.reads);
        notes.spare_time = Some(self.spare_time);
        notes.links = self.links;
        notes.completed = self.completed;
        if self.outside {
            notes.outside.mark("resumed");
        }
        Some(self.run)
    }
}

pub(super) struct Pause {
    run: Mutex<Option<AgentRun>>,
    notes: Shared,
    attempts: usize,
    /// The live registrations and the run's offer that select each round's tools.
    select: Option<(ToolServerHandle, Arc<Offer>)>,
    imports: Option<(Arc<Offer>, plugin::Dispatch)>,
}
impl Pause {
    pub(super) fn new(
        notes: Shared,
        attempts: usize,
        select: Option<(ToolServerHandle, Arc<Offer>)>,
    ) -> Self {
        Self {
            run: Mutex::new(None),
            notes,
            attempts,
            select,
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

    /// Rig intersects this allow-list with any other hook's, then advertises
    /// and executes only the result. Names come from the actual registrations.
    async fn active_tools(&self, query: Option<String>) -> Option<Result<Vec<String>, ()>> {
        let (server, offer) = self.select.as_ref()?;
        // Rig validates every explicitly allowed name against the tools
        // retrieved for this turn. Use the same query as its runner, then
        // intersect eligibility without ever enabling an unretrieved alias.
        Some(server.tool_defs(query).await.map_err(|_| ()).map(|defs| {
            defs.iter()
                .map(|d| d.name.to_string())
                .filter(|name| offer.active(name))
                .collect()
        }))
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
        let mut run = AgentRun::new(event.prompt.clone())
            .with_history(event.history.iter().cloned())
            .max_turns(self.attempts);
        if matches!(run.next_step(), Ok(AgentRunStep::CallModel { .. })) {
            *self.run.lock().unwrap() = Some(run);
        }
        let query = self.select.as_ref().and_then(|(server, _)| {
            if server.retrieval_keys().is_empty() {
                return None;
            }
            event.prompt.rag_text().or_else(|| {
                event
                    .history
                    .iter()
                    .rev()
                    .find_map(|message| message.rag_text())
            })
        });
        match self.active_tools(query).await {
            None => CompletionCallAction::Continue,
            Some(Ok(names)) => CompletionCallAction::patch(RequestPatch::new().active_tools(names)),
            Some(Err(())) => CompletionCallAction::stop("Tool selection unavailable"),
        }
    }
    async fn on_model_turn_finished(
        &self,
        _: &HookContext,
        event: ModelTurnFinished<'_>,
    ) -> ModelTurnAction {
        let names = event
            .content
            .iter()
            .filter_map(|c| match c {
                AssistantContent::ToolCall(c) => Some(c.function.name.to_string()),
                _ => None,
            })
            .collect();
        let mut slot = self.run.lock().unwrap();
        if let Some(run) = slot.as_mut()
            && let Ok(policy) = TurnPolicy::new(names, None, None)
        {
            let turn = ModelTurn::new(
                Default::default(),
                event.content.clone(),
                event.usage,
                policy,
                Value::Null,
            );
            if run.model_response(turn).is_err() {
                *slot = None
            }
        }
        ModelTurnAction::Continue
    }
    async fn on_outcome(&self, _: &HookContext, event: OutcomeEvent<'_>) -> OutcomeAction {
        if let (Some(name), Some(result)) = (event.tool_name(), event.tool_result()) {
            let mut slot = self.run.lock().unwrap();
            let mut notes = self.notes.lock().unwrap();
            // Rig executes sequentially. Earlier siblings have already been
            // answered by ID. A remote alias can differ from its dispatcher.
            let id = event.call_id.map(|v| v.wire());
            if let Some((Action::Plugin(invocation), _)) = &notes.draft {
                if let (Some(run), Some(id)) = (slot.take(), id) {
                    let binding = Binding {
                        id: id.into_owned(),
                        name: name.into(),
                        invocation: invocation.clone(),
                    };
                    notes.pending = Some((run, binding));
                }
                return OutcomeAction::stop("Awaiting confirmation");
            }
            if let Some(run) = slot.as_mut()
                && answer(run, id.as_deref(), name, result.output().render()).is_err()
            {
                *slot = None;
            }
        }
        OutcomeAction::proceed()
    }
}

fn answer(
    run: &mut AgentRun,
    id: Option<&str>,
    name: &str,
    result: String,
) -> Result<(), &'static str> {
    let AgentRunStep::CallTools { calls } = run.next_step().map_err(|_| "invalid_call")? else {
        return Err("invalid_call");
    };
    // Pre-upgrade checkpoints have no binding. Accept only an unambiguous
    // name match there, never guess among multiple dispatcher calls.
    let mut matches = calls.into_iter().filter_map(|c| match c {
        PendingToolCall::Execute(call)
            if id.map_or_else(|| call.name().as_str() == name, |i| call.id().wire() == i) =>
        {
            Some(call)
        }
        _ => None,
    });
    let call = matches.next().ok_or("tool_mismatch")?;
    if matches.next().is_some() || call.name().as_str() != name {
        return Err("tool_mismatch");
    }
    run.answer(call.answer(ToolResult::success(ToolOutput::text(result))))
        .map_err(|_| "invalid_call")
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
    let mut limits = input.limits;
    limits.duration = input.deadline.saturating_duration_since(Instant::now());
    let (run, binding) = notes.pending.take()?;
    let saved = Saved {
        run,
        binding: Some(binding),
        completed: notes.completed.clone(),
        declined: false,
        budget: budget.snapshot()?,
        reads: notes.reads.snapshot(&app.config.mcp_reads)?,
        discovery: offer.discovery_state()?,
        limits,
        spare_time: notes.spare_time.unwrap_or_else(|| {
            app.config
                .limits
                .longest()
                .saturating_sub(input.limits.duration)
        }),
        model: j.model.clone(),
        question: input.question.into(),
        links: notes.links.clone(),
        pins: j.recalled.lock().ok()?.clone(),
        outside: notes.outside.entered(),
    };
    let bytes = zeroize::Zeroizing::new(serde_json::to_vec(&saved).ok()?);
    if bytes.len() > 2 * 1024 * 1024 {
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
        crate::visuals::open(
            &app.config,
            &app.config.key_id,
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
    let invocation: crate::tools::Invocation =
        serde_json::from_value(p["action"]["Plugin"].clone()).map_err(|_| "invalid_call")?;
    let (call_id, name) = match saved.binding.take() {
        Some(b) if b.invocation == invocation => (Some(b.id), b.name),
        Some(_) => return Err("tool_mismatch"),
        None => (None, invocation.tool.clone()),
    };
    saved.declined = data.is_none();
    // The approved result is a tool result like any other.
    saved.outside |= data.is_some();
    saved.completed.push(invocation);
    let result = match data {
        Some(value) => json!({"status":"executed","truncated":value["truncated"]==true,"result":value,"note":"Executed after approval. Use this data. Do not repeat this action."}),
        None => json!({"status":"declined","note":"Declined by requester. Do not retry or propose this change again."}),
    }.to_string();
    answer(&mut saved.run, call_id.as_deref(), &name, result.clone())?;
    // Other calls submitted after the pause were never executed. Answer
    // explicitly rather than silently dispatching a stale batch on resume.
    if let AgentRunStep::CallTools { calls } = saved.run.next_step().map_err(|_| "invalid_call")? {
        for c in calls {
            let PendingToolCall::Execute(call) = c else {
                return Err("invalid_call");
            };
            saved
                .run
                .answer(call.answer(ToolResult::success(ToolOutput::text(
                    "Deferred. This did not run. Request separately if needed.",
                ))))
                .map_err(|_| "invalid_call")?;
        }
    }
    saved.budget["results"]
        .as_array_mut()
        .ok_or("missing_evidence")?
        .push(json!([name, result]));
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
    app.config
        .limits
        .resume(&mut saved.limits, &mut saved.spare_time);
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
                    explicit: None,
                },
                Some(scope),
                move |body| {
                    let s = send.clone();
                    let key = key.clone();
                    async move {
                        crate::worker::authorized(&s.0, &s.1, &[crate::Operation::ModelInput])
                            .await
                            .map_err(crate::policy::audience::failure)?;
                        s.0.providers
                            .chat(&key, &body)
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
    let text = if let Some((action, target)) = answer.notes.draft {
        if !matches!(action, Action::Plugin(_)) || answer.notes.checkpoint.is_none() {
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
    store_reply(app, j, &text).await.map_err(|_| "store_failed")
}

pub(crate) async fn store_reply(app: &App, j: &Job, text: &str) -> anyhow::Result<()> {
    let sealed = crate::visuals::seal(&app.config, j.id, "approved_reply", text.as_bytes())?;
    let pins = j.recalled.lock().unwrap().clone();
    let result = sqlx::query("UPDATE queue_runs SET continuation_reply=$3,recalled=$4 WHERE id=$1 AND token=$2 AND stage='read' AND lease_until>now()")
      .bind(j.id).bind(j.token).bind(sealed).bind(sqlx::types::Json(pins)).execute(&app.db).await?;
    anyhow::ensure!(result.rows_affected() == 1, "continuation lease lost");
    Ok(())
}

#[test]
fn same_dispatcher_answers_only_the_bound_id() {
    use rig_agent::completion::message::{ToolCall, ToolFunction, ToolName};
    let mut run = AgentRun::new("Read and write").max_turns(3);
    assert!(matches!(
        run.next_step(),
        Ok(AgentRunStep::CallModel { .. })
    ));
    let calls = ["read", "write"]
        .into_iter()
        .map(|id| {
            AssistantContent::ToolCall(ToolCall::from_wire(
                id,
                ToolFunction::new(ToolName::new("dispatch").unwrap(), json!({"name":id})),
            ))
        })
        .collect();
    let policy = TurnPolicy::new(["dispatch".into()].into_iter().collect(), None, None).unwrap();
    run.model_response(ModelTurn::new(
        Default::default(),
        calls,
        Default::default(),
        policy,
        Value::Null,
    ))
    .unwrap();
    assert_eq!(
        answer(&mut run, None, "dispatch", "ambiguous".into()),
        Err("tool_mismatch")
    );
    assert_eq!(
        answer(&mut run, Some("unknown"), "dispatch", "wrong".into()),
        Err("tool_mismatch")
    );
    answer(&mut run, Some("write"), "dispatch", "approved".into()).unwrap();
    let AgentRunStep::CallTools { calls } = run.next_step().unwrap() else {
        panic!("missing read")
    };
    assert!(matches!(calls.as_slice(), [PendingToolCall::Execute(c)] if c.id().wire()=="read"));
}

#[test]
fn the_outside_mark_survives_a_pause_and_an_older_checkpoint_reads_as_marked() {
    let limits = crate::limits::Policy::default().resolve("quick");
    let budget = || {
        openrouter::Budget::new(
            limits,
            Instant::now() + std::time::Duration::from_secs(60),
            true,
            Default::default(),
        )
    };
    let offer = Offer::default();
    let policy = crate::broker::mcp::reads::Policy::default();
    let restored = |wire: Value| {
        let notes = Shared::default();
        serde_json::from_value::<Saved>(wire)
            .unwrap()
            .restore(&mut budget(), &notes, &offer, &policy)
            .unwrap();
        notes.lock().unwrap().outside.entered()
    };
    for outside in [false, true] {
        let mut wire = serde_json::to_value(Saved {
            binding: None,
            run: AgentRun::new("Create it"),
            completed: vec![],
            declined: false,
            budget: budget().snapshot().unwrap(),
            reads: Value::Null,
            discovery: offer.discovery_state().unwrap(),
            limits,
            spare_time: Default::default(),
            question: "Create it".into(),
            model: "google/flash".into(),
            links: Default::default(),
            pins: vec![],
            outside,
        })
        .unwrap();
        assert_eq!(restored(wire.clone()), outside);
        // Written before the mark existed: nothing says the run was clean.
        wire.as_object_mut().unwrap().remove("outside");
        assert!(restored(wire));
    }
}
