//! One native Rig agent per question. The worker supplies a snapshot of the
//! thread and scoped callbacks. Neither credentials nor routing come from the model.
mod apps;
pub(crate) mod ask;
pub(crate) mod exchange;
pub(crate) mod extra;
mod gap;
pub(crate) mod implementer;
pub(crate) mod pause;
mod reply;
mod sandbox;
pub(crate) use gap::Gap;
pub(crate) use plugin::LOAD_IMPORTED_SKILL;
pub(crate) mod plugin;
mod trace;
pub(crate) mod wait;
/// SDK fixture declarations bound to host operations, for database tests.
#[cfg(test)]
pub(crate) use plugin::tests::manifest as fixture_manifest;
pub(crate) use plugin::{Catalog, Offer, skills::NAME as LOAD_SKILL};
use std::sync::Mutex;
pub(crate) use trace::{Stats, Transcript};
#[derive(Default)]
pub(crate) struct Notes {
    /// The call that waits for approval, and the conversation Rig returned.
    pending: Option<String>,
    stopped: Vec<rig_agent::completion::Message>,
    pub checkpoint: Option<String>,
    reads: crate::broker::mcp::reads::Reads,
    allowed: Vec<crate::tools::Invocation>,
    completed: Vec<crate::tools::Action>,
    /// Only successful authorized reads populate this run’s ID-to-URL map.
    pub links: std::collections::BTreeMap<String, String>,
    pub setup: bool,
    plan_recorded: bool,
    calls_since_plan: usize,
    /// The conversation as of the newest model request.
    messages: Vec<Arc<rig_agent::completion::Message>>,
    pub native_sources: Option<String>,
    pub gap: Option<Gap>,
    pub clarification: Option<String>,
    pub preview_url: Option<String>,
    pub repository_notice: Option<String>,
    pub draft: Option<(crate::tools::Action, Value)>,
    /// Text files posted with the answer.
    pub files: Vec<crate::files::Written>,
    pub unavailable: Vec<&'static str>,
    pub evidence: Vec<Evidence>,
    /// The generated picture this run posts.
    pub visual: Option<crate::visuals::Visual>,
    /// This message used its one `image_generate` request, made or refused.
    pub image_asked: bool,
}
impl Notes {
    pub(crate) fn register(&mut self, url: String) -> Option<String> {
        use sha2::{Digest, Sha256};
        if url.is_empty() {
            return None;
        }
        let id = format!("{:x}", Sha256::digest(url.as_bytes()))[..16].to_owned();
        self.links.insert(id.clone(), url);
        Some(id)
    }

    fn summary(&mut self, summary: crate::providers::apps::Summary) -> String {
        let mut data = summary.data;
        if let Some(rows) = data.as_object_mut() {
            for row in rows.values_mut().filter_map(Value::as_array_mut).flatten() {
                if let Some(obj) = row.as_object_mut()
                    && let Some(Value::String(link)) = obj.remove("citation")
                {
                    obj.insert("evidence_id".into(), json!(self.register(link)));
                }
            }
        }
        if let Some(id) = self.register(summary.link) {
            if !data.is_object() {
                data = serde_json::json!({"result":data});
            }
            data["evidence_id"] = Value::String(id);
        }
        data.to_string()
    }
}
pub(crate) fn tool_alias(name: &str) -> Option<&'static str> {
    Some(match name {
        "find_tools" | "hoot_find_mcp_tools" => plugin::TOOL_SEARCH,
        "hoot_load_imported_skill" => plugin::LOAD_IMPORTED_SKILL,
        "hoot_probe" => probe::NAME,
        _ => return None,
    })
}

/// Names a hosted server's tool can never take: Hoot's own, and stored ones.
pub(crate) fn reserved(name: &str) -> bool {
    !exchange::kept(name) || extra::host_owned(name) || name.starts_with(plugin::native::STORED)
}
type Shared = Arc<Mutex<Notes>>;

mod probe;
use probe::Recent;
use std::sync::{Arc, OnceLock};

use rig_agent::{
    agent::{AgentHook, DispatchAction, DispatchEvent, HookContext, OutcomeAction, OutcomeEvent},
    completion::ToolAnnotations,
    tool::{Tool, ToolContext, ToolOutput},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Evidence, providers::openrouter};

pub(crate) struct Input<'a> {
    pub limits: crate::limits::Limits,
    pub deadline: tokio::time::Instant,
    pub model: &'a str,
    pub coding: Option<&'a str>,
    pub tools: bool,
    pub question: &'a str,
    pub history: Option<&'a Arc<crate::worker::Initial>>,
}

pub(crate) struct Answer {
    pub text: String,
    pub evidence: Option<Evidence>,
    pub notes: Notes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Stopped(Gap),
    Revoked,
    Unavailable,
    Missing(&'static str),
    /// A bundled integration this build no longer includes.
    Retired(&'static str),
    Connection {
        app: &'static str,
        reconnect: bool,
    },
    App(&'static str),
    Read(crate::broker::ReadFailure),
    Temporary(crate::providers::retry::Temporary),
    Model,
}

impl Failure {
    pub fn provider_error(provider: &'static str, e: &anyhow::Error) -> Self {
        match crate::diag::classify(e).0 {
            crate::diag::Class::Unauthorized => Self::Stopped(Gap::Denied),
            crate::diag::Class::Credential => Self::Missing(provider),
            _ => Self::App(provider),
        }
    }

    pub fn model_error(e: anyhow::Error) -> Self {
        if e.is::<crate::costs::Insufficient>() {
            return Self::Stopped(Gap::Cost);
        }
        match crate::diag::classify(&e).0 {
            crate::diag::Class::Unauthorized => return Self::Stopped(Gap::Denied),
            crate::diag::Class::Timeout => return Self::Stopped(Gap::ProviderTimeout),
            _ => {}
        }
        e.downcast_ref::<crate::providers::retry::Temporary>()
            .copied()
            .map(Self::Temporary)
            .unwrap_or(Self::Model)
    }
}
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Investigation stopped")
    }
}

impl std::error::Error for Failure {}

#[derive(Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub(crate) enum Effect {
    BoundedLocal(usize),
    Local,
    Read,
    Draft,
    /// Retired with mockups and never produced. Kept so that run snapshots
    /// saved before the upgrade still load.
    Stage,
    /// Retired with mockups and never produced, like `Stage`.
    Render,
    Discovery,
    /// One paid image request. Kept last so stored snapshots still load.
    Image,
    BlockedBySource,
    BlockedOnResume,
}

// Check the original JSON string before normalization can collapse duplicate
// fields or coerce floats. Rig still owns the typed dispatch to Tool::call.
#[cfg(test)]
pub(crate) fn valid_arguments(name: &str, raw: &str) -> bool {
    // Serde also accepts positional arrays for structs, but tools require objects.
    // Migrated providers are checked by their declarations.
    raw.trim_start().starts_with('{')
        && (sandbox::valid(name, raw)
            || implementer::valid(name, raw)
            || plugin::stored_valid(name, raw)
            || extra::parse(name, raw).is_some())
}

/// A fixed sub-class for arguments the host refused, for logs and
/// correction hints. Never derived from text beyond these fixed checks.
pub(crate) fn invalid_cause(_name: &str, raw: &str) -> &'static str {
    let Ok(value) = serde_json::from_str::<Value>(raw) else {
        return "malformed_json";
    };
    if !value.is_object() {
        return "not_object";
    }
    "schema"
}

pub(crate) fn argument_hint(code: &str) -> &'static str {
    match code {
        "malformed_json" | "not_object" => "Supply one JSON object with unique keys.",
        "schema" => {
            "Use only declared fields, required keys, exact types, enum values and ranges from the offered schema."
        }
        _ => {
            "Use only declared fields, required keys, exact types, enum values and ranges from the offered schema."
        }
    }
}

/// Answers each call of a refused batch with the host's reason instead of
/// running it. Registered first, so that no other hook counts such a call.
struct Refuse(Arc<openrouter::Budget>);

impl AgentHook for Refuse {
    async fn on_dispatch(&self, _: &HookContext, event: DispatchEvent<'_>) -> DispatchAction {
        event
            .call_id
            .and_then(|id| self.0.refusal(&id.wire()))
            .map_or_else(DispatchAction::proceed, DispatchAction::skip)
    }
}

/// A read that failed or was denied ends the investigation: Rig would
/// otherwise send the error back for repair. Registered last, because a stop
/// hides the outcome from later hooks.
struct Guard {
    budget: Arc<openrouter::Budget>,
    notes: Shared,
    /// Marks the attempt before a tool runs, including one that later fails or
    /// is cut off. The queue reads the mark to decide whether the attempt can
    /// be repeated without repeating a write, a prompt or a saved note.
    acted: Arc<std::sync::atomic::AtomicBool>,
}

const CALLS_BEFORE_REMINDER: usize = 15;
const CHECKLIST_REMINDER: &str = "The Slack checklist has not changed for a while. If a step finished or the work changed, call update_plan now with the full list, then carry on.";

impl Notes {
    fn record_plan(&mut self) {
        self.plan_recorded = true;
        self.calls_since_plan = 0;
    }

    fn checklist_overdue(&mut self) -> bool {
        if !self.plan_recorded {
            return false;
        }
        self.calls_since_plan += 1;
        self.calls_since_plan.is_multiple_of(CALLS_BEFORE_REMINDER)
    }
}

fn with_reminder(output: String) -> String {
    match serde_json::from_str::<Value>(&output) {
        Ok(Value::Object(mut fields)) => {
            fields.insert("checklist_reminder".into(), CHECKLIST_REMINDER.into());
            Value::Object(fields).to_string()
        }
        _ => format!("{output}\n\n{CHECKLIST_REMINDER}"),
    }
}

/// Loading a guide only adds text to the conversation.
fn guide(name: &str) -> bool {
    name == LOAD_SKILL || name == plugin::LOAD_IMPORTED_SKILL
}

impl AgentHook for Guard {
    async fn on_dispatch(&self, _: &HookContext, event: DispatchEvent<'_>) -> DispatchAction {
        if event.tool_name().is_some_and(|name| !guide(name)) {
            self.acted.store(true, std::sync::atomic::Ordering::Release);
        }
        DispatchAction::proceed()
    }

    async fn on_outcome(&self, _: &HookContext, event: OutcomeEvent<'_>) -> OutcomeAction {
        let Some(name) = event.tool_name() else {
            return OutcomeAction::proceed();
        };
        let result = match event.tool_result() {
            Some(result) if result.is_success() => result,
            Some(result) if result.is_skipped() => return OutcomeAction::proceed(),
            _ => return OutcomeAction::stop("Tool unavailable"),
        };
        if !guide(name) {
            let text = if name == openrouter::vision::VIEW {
                openrouter::vision::OMITTED.to_owned()
            } else {
                result.output().render()
            };
            self.budget.record(name, text);
        }
        if !guide(name)
            && name != "update_plan"
            && name != openrouter::vision::VIEW
            && self.notes.lock().unwrap().checklist_overdue()
        {
            let text = with_reminder(result.output().render());
            return OutcomeAction::rewrite_tool_result(&event, text);
        }
        OutcomeAction::proceed()
    }
}

pub(crate) async fn run<M, T>(
    input: Input<'_>,
    scope: Option<Arc<(crate::App, crate::Job)>>,
    complete: impl Fn(Value) -> M + Send + Sync + 'static,
    lookup: impl Fn(u32) -> T + Send + Sync + 'static,
) -> Result<Answer, Failure>
where
    M: Future<Output = Result<Value, Failure>> + Send + 'static,
    T: Future<Output = Result<Evidence, Failure>> + Send + 'static,
{
    let span = crate::diag::agent_span(scope.as_ref().map(|s| &s.1));
    tracing::Instrument::instrument(execute(input, scope, None, complete, lookup), span).await
}

/// `snapshot` replaces the live workspace read in offline tests only.
async fn execute<M, T>(
    input: Input<'_>,
    scope: Option<Arc<(crate::App, crate::Job)>>,
    snapshot: Option<(crate::Workspace, Arc<Offer>)>,
    complete: impl Fn(Value) -> M + Send + Sync + 'static,
    lookup: impl Fn(u32) -> T + Send + Sync + 'static,
) -> Result<Answer, Failure>
where
    M: Future<Output = Result<Value, Failure>> + Send + 'static,
    T: Future<Output = Result<Evidence, Failure>> + Send + 'static,
{
    let start = std::time::Instant::now();
    let mut stats = Stats::default();
    if let Some(host) = &scope {
        stats.metrics = host.1.metrics.clone();
    }
    if let Some(host) = scope.as_ref().filter(|s| s.0.config.debug_transcripts) {
        stats.transcript = Some(host.1.transcript.clone());
    }
    let stats = Arc::new(stats);
    let model = input.model.to_owned();
    let mut tools = Err("not_started");
    let result = investigate(
        input,
        scope.clone(),
        snapshot,
        complete,
        lookup,
        &stats,
        &mut tools,
    )
    .await;
    // The model ID is validated before any call, so it is safe to log.
    let model = if openrouter::valid_model(&model) {
        model.as_str()
    } else {
        "invalid"
    };
    trace::finish(model, &stats, start, tools, &result);
    if let Some(host) = scope {
        host.1
            .metrics
            .finish(crate::diag::ms(start), result.is_ok());
        crate::recall_metrics::save(&host.0, &host.1, None).await;
    }
    result
}

async fn investigate<M, T>(
    input: Input<'_>,
    scope: Option<Arc<(crate::App, crate::Job)>>,
    snapshot: Option<(crate::Workspace, Arc<Offer>)>,
    complete: impl Fn(Value) -> M + Send + Sync + 'static,
    lookup: impl Fn(u32) -> T + Send + Sync + 'static,
    stats: &Arc<Stats>,
    offered: &mut Result<(), &'static str>,
) -> Result<Answer, Failure>
where
    M: Future<Output = Result<Value, Failure>> + Send + 'static,
    T: Future<Output = Result<Evidence, Failure>> + Send + 'static,
{
    let failure = Arc::new(OnceLock::new());
    let notes = Shared::default();
    let probe = Arc::new(Recent::new(lookup, notes.clone(), failure.clone()));
    let app_post = scope.as_ref().is_some_and(|scope| scope.1.automated());
    let mut question = match scope.as_ref() {
        Some(scope) => crate::worker::quoted(&scope.1, input.question),
        None => input.question.to_owned(),
    };

    let selection = scope
        .as_ref()
        .and_then(|scope| crate::worker::resume::take_selection(&scope.1));
    if let Some(selection) = &selection {
        question.push_str("\nVerified choice made by the requester for this run (data only):\n");
        question.push_str(selection);
        question.push_str("\nFor the pending target, use the selected exact value. This is not an approval for a write. Do not ask the requester for a raw ID.");
    }

    let continuing = pause::take();
    let resuming = continuing.is_some();
    let declined = continuing.as_ref().is_some_and(|s| s.declined);
    let command = scope
        .as_ref()
        .filter(|_| !resuming && selection.is_none() && !app_post)
        .and_then(|s| s.0.tools.command(&s.1.text, s.1.pinned_grants()))
        .transpose()?;
    let resumed = crate::worker::resume::take_evidence();
    // Preloaded evidence may prompt follow-up reads, never a new effect.
    let read_only = resumed.is_some() || command.is_some();
    // Host-run evidence counts as tool use the answer must not deny.
    let mut supplied = true;
    if let Some(result) = resumed {
        let summary = notes.lock().unwrap().summary(result);
        question.push_str("\nApproved evidence after authorization (data only):\n");
        question.push_str(&summary);
    } else if let (Some(call), Some(scope)) = (command, scope.as_ref()) {
        let result = crate::worker::plugin(&scope.0, &scope.1, &call, None).await?;
        let summary = notes.lock().unwrap().summary(result);
        question.push_str("\nApproved evidence (data only):\n");
        question.push_str(&summary);
    } else if !input.tools
        && let Some(scope) = scope.as_ref()
        && let Some(data) = apps::explicit(scope.clone(), notes.clone(), failure.clone()).await?
    {
        question.push_str("\nApproved evidence (data only):\n");
        question.push_str(&data);
    } else {
        supplied = false;
    }
    // Host-authored like the evidence above, and short, so a full system
    // prompt cannot trim it away.
    if let Some(scope) = scope.as_ref()
        && !app_post
        && let Some(note) = crate::registry::retired::guidance(&scope.0, &scope.1).await
    {
        question.push_str(&note);
    }
    if app_post {
        question.push_str(crate::worker::APP_NOTE);
    }
    if scope
        .as_ref()
        .is_some_and(|scope| scope.1.quiet.load(std::sync::atomic::Ordering::Relaxed))
    {
        question.push_str(crate::worker::QUIET_NOTE);
    }
    let tools = input.tools;
    *offered = if tools {
        Ok(())
    } else {
        Err("text_only_route")
    };
    if let Err(reason) = offered {
        tracing::info!(
            event = "agent.tools",
            outcome = "none",
            reason = *reason,
            "no tools offered"
        );
    }
    // One live snapshot selects tools and guidance. Every call rechecks access.
    let recall_scope = scope.clone().filter(|_| snapshot.is_none());
    let (live, prepared) = match (scope.as_ref().filter(|_| tools), snapshot) {
        (Some(_), Some((w, offer))) => (Some(w), Some(offer)),
        (Some(scope), None) => {
            let (app, job) = &**scope;
            let mut w = crate::queue::live_workspace(app, job)
                .await
                .map_err(|_| Failure::Revoked)?;
            // A grant added after admission cannot expose even a description.
            let pinned = job.grants.as_ref().ok_or(Failure::Revoked)?;
            w.grants.0.retain(|g| pinned.contains(g));
            (Some(w), None)
        }
        (None, _) => (None, None),
    };
    // Without a scope this is the OpenRouter model check. It offers only the
    // connection probe, answered with synthetic evidence.
    let mut offer = prepared.unwrap_or_else(|| {
        Arc::new(match (&scope, &live) {
            (Some(scope), Some(w)) => {
                let (app, job) = &**scope;
                app.tools.scoped_offer(w, |plugin, access| {
                    if (read_only || job.unattended()) && access == crate::Access::Write {
                        return false;
                    }
                    let request = crate::policy::Request::plugin(job, plugin, access);
                    let decision = app.policy.decide(w, &request);
                    decision.allowed && decision.revision == job.scope_revision
                })
            }
            (None, _) if tools => Catalog::shared().map(|c| c.probe()).unwrap_or_default(),
            _ => plugin::Offer::default(),
        })
    });
    if !resuming
        && let (Some(owner), Some(w), Some(offer)) =
            (scope.as_ref(), live.as_ref(), Arc::get_mut(&mut offer))
        && !owner.1.scheduled
        && !app_post
        && offer.add_imports(&owner.0, w).await.is_err()
    {
        tracing::warn!(
            event = "mcp_skill.offer",
            reason = "unavailable",
            "approved references unavailable"
        );
    }
    if tools
        && let (Some(owner), Some(offer)) = (scope.as_ref(), Arc::get_mut(&mut offer))
        && offer
            .add_custom_skills(&owner.0, &owner.1.channel)
            .await
            .is_err()
    {
        tracing::warn!(
            event = "custom_skill.offer",
            reason = "unavailable",
            "custom skills unavailable"
        );
    }
    if let Some(w) = &live {
        // Which capabilities the approved grants hold explains a missing
        // tool. Plugin and capability names are host identifiers; anything
        // else is dropped and the list is bounded.
        let mut gates: Vec<String> = w
            .approved()
            .flat_map(|g| g.capabilities.iter().map(move |c| (&g.plugin, c)))
            .filter(|(p, c)| crate::diag::trusted_id(p) && crate::diag::trusted_id(c))
            .map(|(p, c)| format!("{p}:{c}"))
            .collect();
        gates.sort();
        gates.dedup();
        gates.truncate(32);
        tracing::info!(
            event = "agent.scope",
            gates = %gates.join(","),
            "channel tool gates"
        );
    }
    if tools
        && !read_only
        && let Some(run) = scope.as_ref()
    {
        offer.load_native(run.clone()).await;
    }
    if tools && let Some(run) = scope.as_ref() {
        // Loaded for every run, resumed ones too: a remote call is a read
        // only under an approval that is current now.
        let reviews = crate::settings::setup::reviewed_reads(&run.0).await;
        let notes = notes.lock().unwrap();
        notes.reads.review(reviews);
        if let Some(history) = input.history {
            notes.reads.recall(&history.remote);
        }
    }
    let check = {
        let offer = offer.clone();
        let notes = notes.clone();
        let host = scope.clone();
        Arc::new(move |name: &str, raw: &str| {
            let effect = offer.validate(name, raw)?;
            if read_only
                && !matches!(effect, Effect::Read | Effect::Discovery)
                && !matches!(
                    name,
                    plugin::LOAD_IMPORTED_SKILL
                        | plugin::skills::NAME
                        | crate::custom_skills::TOOL_NAME
                )
            {
                return Some(Effect::BlockedBySource);
            }
            // What an MCP server returned must not steer Hoot's own memory,
            // visuals or settings. Writes to connected apps stay possible
            // and follow the channel's write setting.
            if blocked_by_source(
                name,
                effect,
                offer.imported_used() || offer.native_used(),
                offer.native_tool(name) || offer.dispatcher(name, raw).is_some(),
            ) {
                return Some(Effect::BlockedBySource);
            }
            if resuming
                && (extra::host_owned(name)
                    || (effect == Effect::Draft
                        && (declined
                            || !(offer.native_tool(name)
                                || offer.dispatcher(name, raw).is_some()))))
            {
                return Some(Effect::BlockedOnResume);
            }
            if effect == Effect::Draft
                && let Some(host) = host.as_ref()
                && let Some(call) = offer.dispatcher(name, raw)
            {
                let mut state = notes.lock().unwrap();
                if state.reads.classified(&host.0, &call) {
                    state.allowed.push(call);
                    return Some(Effect::Read);
                }
            }
            Some(effect)
        })
    };
    let mut budget = openrouter::Budget::new(input.limits, input.deadline, tools, stats.clone());
    budget.supplied = supplied;
    budget.coding = input.coding.map(Into::into);
    if let Some(scope) = scope.as_ref() {
        budget.behavior_guidance = crate::channels::guidance(&scope.0, &scope.1).await;
    }
    let recalled = scope.clone();
    budget.recall = recall_scope;
    budget.native_offer = tools.then(|| offer.clone());
    let saved = match continuing {
        Some(saved) => Some(
            saved
                .restore(
                    &mut budget,
                    &notes,
                    &offer,
                    &scope.as_ref().ok_or(Failure::Revoked)?.0.config.mcp_reads,
                )
                .ok_or(Failure::Model)?,
        ),
        None => None,
    };
    let owner = scope.clone();
    let sandboxed = scope.clone();
    let acted = scope
        .as_ref()
        .map(|scope| scope.1.acted.clone())
        .unwrap_or_default();
    let budget = Arc::new(budget);
    let complete = Arc::new(complete);
    let send = complete.clone();
    let mut builder = openrouter::builder(
        input.model,
        budget.clone(),
        scope.as_ref().filter(|_| tools).map(|_| &offer),
        move |body| send(body),
        failure.clone(),
        check,
    )?;

    let mut remote_dispatch = None;
    if tools {
        if let Some(scope) = scope {
            let council = (!resuming
                && crate::council::model_for(&scope.0, &scope.1.model)
                    .await
                    .ok()
                    .flatten()
                    .is_some())
            .then(|| budget.clone());
            // Runs without a person behind them are never offered interactive
            // tools, and a resumed run keeps host-owned tools closed.
            let interactive = !read_only && !resuming && !scope.1.unattended();
            let waits = interactive
                .then(|| Arc::new(wait::Waits::new(budget.cutoff(), input.limits.duration)));
            let images = if interactive && crate::images::model(&scope.0).await.is_some() {
                Some(Arc::new(crate::images::Images::new(budget.cutoff())))
            } else {
                None
            };
            let handoff = interactive
                && crate::settings::personal_oauth::handoff::offered(&scope.0, &scope.1);
            let repository_connections = if interactive || app_post {
                Box::pin(crate::repositories::connections(&scope.0, &scope.1)).await
            } else {
                None
            };
            let sandbox_revision = sandbox::offered(&scope.0, &scope.1, interactive).await;
            if let Some(offered) = sandbox_revision {
                builder = sandbox::register(
                    builder,
                    scope.clone(),
                    offered,
                    budget.cutoff(),
                    notes.clone(),
                    input.limits.vision,
                )
                .await;
            }
            if interactive {
                builder = ask::register(builder, scope.clone());
            }
            if interactive && !crate::worker::quiet(&scope.1) {
                builder = reply::register(builder, scope.clone());
            }
            if let Some(offered) = implementer::offered(&scope.0, &scope.1, interactive).await {
                builder = implementer::register(builder, scope.clone(), offered);
            }
            let ctx = extra::Context {
                propose_pr: sandbox_revision.is_some()
                    && crate::proposals::offered(&scope.0, &scope.1).await,
                sandbox: sandbox_revision.is_some(),
                scope,
                repository_connections,
                notes: notes.clone(),
                failure: failure.clone(),
                council,
                reviewed: Arc::default(),
                waits,
                people: interactive,
                images,
                handoff,
            };
            let admin = crate::actions::is_admin(&ctx.scope.0, &ctx.scope.1)
                .await
                .unwrap_or(false);
            if !read_only {
                builder = extra::register(builder, &ctx, admin);
            }
            remote_dispatch = Some(plugin::Dispatch::Host(ctx.clone()));
            builder = offer.register(builder, plugin::Dispatch::Host(ctx));
        } else {
            builder = offer.register(builder, plugin::Dispatch::Probe(probe));
        }
    }
    let agent = builder.build();
    let remote = plugin::remote::Refresh::new(
        agent.tool_server_handle().clone(),
        offer.clone(),
        remote_dispatch.clone(),
        notes.lock().unwrap().reads.clone(),
        input
            .history
            .map(|h| h.remote.as_slice())
            .unwrap_or_default(),
    );
    if let (Some(history), Some(scope)) = (input.history, &recalled) {
        question = history.question(&scope.1, &question);
    }
    let past = input
        .history
        .map(|h| {
            // Results of a hosted server stay out of the model once an admin
            // removes the server or the tool from the channel.
            let offered = |name: &str| offer.offered_name(name);
            match &recalled {
                Some(scope) => h.conversation(&scope.1, budget.window(), tools, offered),
                None => Vec::new(),
            }
        })
        .unwrap_or_default();
    let prompt = match saved {
        // The last message holds the results the model has not seen yet.
        Some(mut messages) => {
            let results = messages.pop().ok_or(Failure::Model)?;
            agent.prompt(results).history(messages)
        }
        None => agent.prompt(question.clone()).history(past),
    }
    .add_hook(Refuse(budget.clone()))
    .add_hook(remote)
    .add_hook(
        pause::Pause::new(notes.clone()).guard_imports(offer.clone(), remote_dispatch.clone()),
    )
    .add_hook(trace::Trace {
        offer: offer.clone(),
        stats: stats.clone(),
        failure: failure.clone(),
        started: Default::default(),
    })
    .add_hook(Guard {
        budget: budget.clone(),
        notes: notes.clone(),
        acted,
    })
    .add_hook(sandbox::Completions(sandboxed))
    // Rig defaults to a single turn. The deadline, Stop and live channel balance govern tool runs.
    .max_turns(if tools { usize::MAX } else { 1 })
    .tool_concurrency(1)
    .max_invalid_tool_call_retries(0)
    .max_consecutive_malformed_tool_calls(0)
    .record_content_telemetry(false);
    // Drop the entire Rig future at the cutoff, including any slow tool. Only
    // the closing turn, which cannot dispatch tools, may use the reserved time.
    let mut turns = Box::pin(async { prompt.await });
    let mut response = tokio::time::timeout_at(budget.cutoff(), &mut turns).await;
    if response.is_err() && budget.closed() {
        response = tokio::time::timeout_at(input.deadline, &mut turns).await;
    }
    drop(turns);
    if let Some(dispatch) = &remote_dispatch {
        offer.check_imports(dispatch).await?;
        offer.check_custom_skills(dispatch).await?;
    }
    let paused = notes.lock().unwrap().pending.is_some();
    if let Some(error @ (Failure::Connection { .. } | Failure::Revoked)) = failure.get() {
        return Err(*error);
    }
    if paused
        && let Ok(Err(rig_agent::completion::PromptError::Cancelled { chat_history, .. })) =
            &response
    {
        notes.lock().unwrap().stopped.clone_from(chat_history);
    }
    let text = match response {
        _ if paused && failure.get().is_none() => String::new(),
        Ok(Ok(response)) if failure.get().is_none() => budget.finished(response.output()),
        result => {
            if result.is_err() {
                budget.stop("deadline");
            }
            match budget
                .finish(input.model, &question, &*complete, failure.get().copied())
                .await
            {
                Ok(text) => text,
                Err(Failure::Revoked) => return Err(Failure::Revoked),
                Err(err) => {
                    // A validated image or a host clarification remains
                    // usable even if the final caption request failed.
                    let notes = notes.lock().unwrap();
                    if notes.visual.is_none() && notes.clarification.is_none() {
                        return Err(err);
                    }
                    String::new()
                }
            }
        }
    };
    let text = budget.ground(text);
    let mut collected = std::mem::take(&mut *notes.lock().unwrap());
    if let Some(host) = &owner {
        *host.1.exchange.lock().unwrap() =
            exchange::capture(&collected.messages, &|name| offer.stored_name(name));
    }
    if let Some(host) = owner
        && paused
    {
        collected.checkpoint =
            pause::seal(&host.0, &host.1, &input, &mut collected, &budget, &offer);
        tracing::info!(
            event = "agent.pause",
            outcome = if collected.checkpoint.is_some() {
                "saved"
            } else {
                "unavailable"
            }
        );
    }
    collected.native_sources = offer.native_sources();
    collected.gap = if collected.clarification.is_some() {
        Some(Gap::Context)
    } else if !collected.unavailable.is_empty() {
        Some(Gap::Operation)
    } else {
        budget.gap()
    };
    Ok(Answer {
        text,
        evidence: collected.evidence.first().cloned(),
        notes: collected,
    })
}

#[cfg(test)]
mod tool_manifest {
    use super::{plugin::host_accepts_as, valid_arguments};
    use serde_json::Value;

    const FIXTURES: &str = include_str!(concat!(env!("OUT_DIR"), "/tool-fixtures.json"));
    const MANIFEST: &str = include_str!(concat!(env!("OUT_DIR"), "/tools.json"));
    const CASES: &str = include_str!("../packages/sdk/fixtures/tool-cases.json");

    fn tools(text: &str) -> Vec<Value> {
        let manifest: Value = serde_json::from_str(text).unwrap();
        manifest["providers"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|p| p["tools"].as_array().unwrap().clone())
            .collect()
    }

    #[test]
    fn manifests_are_versioned() {
        for text in [FIXTURES, MANIFEST] {
            let manifest: Value = serde_json::from_str(text).unwrap();
            assert_eq!(manifest["version"], 2);
            assert!(manifest["providers"].is_array());
        }
    }

    #[test]
    fn every_example_passes_host_validation() {
        super::Catalog::bundled().unwrap();
        for text in [FIXTURES, MANIFEST] {
            for tool in tools(text) {
                let name = tool["name"].as_str().unwrap();
                let example = tool["example"].to_string();
                assert_eq!(tool["parameters"]["examples"][0], tool["example"], "{name}");
                let description = tool["description"].as_str().unwrap();
                assert!(description.ends_with(&format!(" Example arguments: {example}")));
            }
        }
    }

    #[test]
    fn shared_cases_match_generated_schemas() {
        let tools = tools(FIXTURES);
        let cases: Value = serde_json::from_str(CASES).unwrap();
        for case in cases["cases"].as_array().unwrap() {
            let (name, args) = (case["tool"].as_str().unwrap(), case["args"].to_string());
            assert!(tools.iter().any(|t| t["name"] == name));
            let host = case["host"].as_str().unwrap();
            let accepted = match host {
                "manifest" => super::plugin::tests::generic::accepts(name, &args),
                key if key.contains('/') => host_accepts_as(key, &[], &args),
                _ => valid_arguments(host, &args),
            };
            assert_eq!(accepted, case["valid"].as_bool().unwrap(), "{name} {args}");
        }
    }
}

fn blocked_by_source(name: &str, effect: Effect, sources_read: bool, app_call: bool) -> bool {
    name != crate::proposals::TOOL
        && sources_read
        && matches!(effect, Effect::Draft | Effect::Image)
        && !(effect == Effect::Draft && app_call)
}

#[cfg(test)]
mod source_tests {
    use super::*;

    #[test]
    fn only_a_pull_request_stays_open_after_a_source_was_read() {
        let open = crate::proposals::TOOL;
        assert!(!blocked_by_source(open, Effect::Draft, true, false));
        assert!(blocked_by_source(
            "schedule_thread",
            Effect::Draft,
            true,
            false
        ));
        assert!(blocked_by_source(
            "generate_image",
            Effect::Image,
            true,
            false
        ));
    }
}
