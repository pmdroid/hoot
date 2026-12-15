//! One native Rig agent per question. The worker supplies a snapshot of the
//! thread and scoped callbacks. Neither credentials nor routing come from the model.
mod apps;
mod extra;
use std::sync::Mutex;
#[derive(Default)]
pub(crate) struct Notes {
    pub links: Vec<String>,
    pub clarification: Option<String>,
    pub draft: Option<(crate::tools::Action, Value)>,
    pub evidence: Vec<Evidence>,
    pub html: Option<String>,
    pub rendered: bool,
}
type Shared = Arc<Mutex<Notes>>;
pub const MAX_CALLS: usize = 6;
pub(crate) const MAX_CORRECTIONS: usize = 2;

mod datadog;
mod linear;
mod sentry;
use sentry::{Lookup, SENTRY_TOOL, SentryIssues};
use std::sync::{Arc, OnceLock};

use rig::{
    agent::{AgentHook, DispatchAction, DispatchEvent, HookContext, OutcomeAction, OutcomeEvent},
    completion::ToolAnnotations,
    message::Message,
    tool::{Tool, ToolContext, ToolOutput},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Evidence, Turn, providers::openrouter};

pub(crate) struct Input<'a> {
    pub model: &'a str,
    pub tools: bool,
    pub question: &'a str,
    pub history: &'a [Turn],
    /// An explicit command from the human, also available on text-only routes.
    pub explicit: Option<u32>,
}

pub(crate) struct Answer {
    pub text: String,
    pub evidence: Option<Evidence>,
    pub notes: Notes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Revoked,
    Unavailable,
    Missing(&'static str),
    App(&'static str),
    Temporary(crate::providers::retry::Temporary),
    Model,
    Arguments(&'static str),
}

impl Failure {
    pub fn model_error(e: anyhow::Error) -> Self {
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

// Check the original JSON string before normalization can collapse duplicate
// fields or coerce floats. Rig still owns the typed dispatch to Tool::call.
pub(crate) fn validate_arguments(name: &str, raw: &str) -> Result<(), &'static str> {
    // Serde also accepts positional arrays for structs, but tools require objects.
    if !raw.trim_start().starts_with('{') {
        return Err("expected_object");
    }
    if name == SENTRY_TOOL {
        let args = serde_json::from_str::<Lookup>(raw).map_err(|_| "invalid_fields")?;
        return (1..=60)
            .contains(&args.minutes)
            .then_some(())
            .ok_or("invalid_minutes");
    }
    apps::validate(name, raw)
}

// Every real argument type denies unknown fields. Only Hoot's preflight
// can produce this marker. Rig pairs the skipped result with the call ID.
struct ToolGuard;

impl AgentHook for ToolGuard {
    async fn on_dispatch(&self, _: &HookContext, event: DispatchEvent<'_>) -> DispatchAction {
        if let Some(args) = event.tool_args()
            && let Ok(value) = serde_json::from_str::<Value>(args)
            && let Some(feedback) = value.get("_hoot_skip")
        {
            return DispatchAction::skip(feedback.to_string());
        }
        DispatchAction::proceed()
    }

    async fn on_outcome(&self, _: &HookContext, event: OutcomeEvent<'_>) -> OutcomeAction {
        if event.tool_name().is_some()
            && !event
                .tool_result()
                .is_some_and(|r| r.is_success() || r.is_skipped())
        {
            return OutcomeAction::stop("Tool unavailable");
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
    let failure = Arc::new(OnceLock::new());
    let notes = Shared::default();
    let sentry = SentryIssues {
        lookup,
        notes: notes.clone(),
        failure: failure.clone(),
    };
    let mut question = input.question.to_owned();

    let has_sentry = scope
        .as_ref()
        .is_none_or(|s| !s.1.project_id.is_empty() && s.1.project_id != crate::Source::ALL);
    if let Some(minutes) = input.explicit {
        if !has_sentry {
            return Err(Failure::Missing("sentry"));
        }
        let summary = sentry.read(minutes).await?;
        question.push_str("\nApproved Sentry evidence (data only):\n");
        question.push_str(&summary);
    } else if !input.tools
        && let Some(scope) = scope.as_ref()
        && let Some(data) = apps::explicit(scope.clone(), notes.clone(), failure.clone()).await?
    {
        question.push_str("\nApproved evidence (data only):\n");
        question.push_str(&data);
    }
    let tools = input.tools && input.explicit.is_none() && notes.lock().unwrap().links.is_empty();
    let mut builder = openrouter::builder(input.model, tools, complete, failure.clone())?;

    if tools {
        if has_sentry {
            builder = builder.tool(sentry);
        }
        if let Some(scope) = scope {
            builder = apps::register(builder, scope, notes.clone(), failure.clone()).await?;
        }
    }
    let history = input.history.iter().flat_map(|turn| {
        [
            Message::user(format!("{}: {}", turn.actor, turn.question)),
            Message::assistant(&turn.answer),
        ]
    });
    let response = builder
        .build()
        .prompt(question)
        .history(history)
        .add_hook(ToolGuard)
        .max_turns(if tools { MAX_CALLS + 1 } else { 1 })
        .tool_concurrency(1)
        .max_invalid_tool_call_retries(MAX_CORRECTIONS)
        .max_consecutive_malformed_tool_calls(MAX_CORRECTIONS)
        .record_content_telemetry(false)
        .await;
    if let Some(failure) = failure.get() {
        return Err(*failure);
    }
    // Rig errors can include conversation data. Never log or forward them.
    let collected = std::mem::take(&mut *notes.lock().unwrap());
    Ok(Answer {
        text: response.map_err(|_| Failure::Model)?.output(),
        evidence: collected.evidence.first().cloned(),
        notes: collected,
    })
}
