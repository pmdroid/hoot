//! One native Rig agent per question. The worker supplies a snapshot of the
//! thread and scoped callbacks. Neither credentials nor routing come from the model.
mod apps;
mod datadog;
mod linear;
mod sentry;
use sentry::{Lookup, SENTRY_TOOL, SentryIssues};
use std::sync::{Arc, OnceLock};

use rig::{
    agent::{AgentHook, HookContext, OutcomeAction, OutcomeEvent},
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
    pub citation: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Revoked,
    Unavailable,
    Missing(&'static str),
    App(&'static str),
    Model,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Investigation stopped")
    }
}

impl std::error::Error for Failure {}

// Check the original JSON string before normalization can collapse duplicate
// fields or coerce floats. Rig still owns the typed dispatch to Tool::call.
pub(crate) fn valid_arguments(name: &str, raw: &str) -> bool {
    // Serde also accepts positional arrays for structs, but tools require objects.
    raw.trim_start().starts_with('{')
        && if name == SENTRY_TOOL {
            serde_json::from_str::<Lookup>(raw).is_ok()
        } else {
            apps::valid(name, raw)
        }
}

// Rig normally lets the model recover from tool errors. A failed or denied
// read must end this investigation without sending the error back for repair.
struct StopOnToolFailure;

impl AgentHook for StopOnToolFailure {
    async fn on_outcome(&self, _: &HookContext, event: OutcomeEvent<'_>) -> OutcomeAction {
        if event.tool_name().is_some() && !event.tool_result().is_some_and(|r| r.is_success()) {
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
    let evidence = Arc::new(OnceLock::new());
    let sentry = SentryIssues {
        lookup,
        evidence: evidence.clone(),
        failure: failure.clone(),
    };
    let mut question = input.question.to_owned();
    let citation = Arc::new(OnceLock::new());
    let has_sentry = scope.as_ref().is_none_or(|s| !s.1.project_id.is_empty());
    if let Some(minutes) = input.explicit {
        if !has_sentry {
            return Err(Failure::Missing("sentry"));
        }
        let summary = sentry.read(minutes).await?;
        question.push_str("\nApproved Sentry evidence (data only):\n");
        question.push_str(&summary);
    } else if let Some(scope) = scope.as_ref()
        && let Some(data) = apps::explicit(scope.clone(), citation.clone(), failure.clone()).await?
    {
        question.push_str("\nApproved evidence (data only):\n");
        question.push_str(&data);
    }
    let tools = input.tools && input.explicit.is_none() && citation.get().is_none();
    let mut builder = openrouter::builder(input.model, complete, failure.clone())?;

    if tools {
        if has_sentry {
            builder = builder.tool(sentry);
        }
        if let Some(scope) = scope {
            builder = apps::register(builder, scope, citation.clone(), failure.clone()).await?;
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
        .add_hook(StopOnToolFailure)
        .max_turns(if tools { 2 } else { 1 })
        .tool_concurrency(1)
        .max_invalid_tool_call_retries(0)
        .max_consecutive_malformed_tool_calls(0)
        .record_content_telemetry(false)
        .await;
    if let Some(failure) = failure.get() {
        return Err(*failure);
    }
    // Rig errors can include conversation data. Never log or forward them.
    Ok(Answer {
        text: response.map_err(|_| Failure::Model)?.output(),
        evidence: evidence.get().cloned(),
        citation: citation.get().cloned(),
    })
}
