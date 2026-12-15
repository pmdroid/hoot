//! One native Rig agent per question. The worker supplies a snapshot of the
//! thread and scoped callbacks. Neither credentials nor routing come from the model.
mod apps;
mod extra;
mod plugin;
pub(crate) use plugin::Catalog;
/// SDK fixture declarations bound to host operations, for database tests.
#[cfg(test)]
pub(crate) use plugin::tests::manifest as fixture_manifest;
use std::sync::Mutex;
#[derive(Default)]
pub(crate) struct Notes {
    pub links: Vec<String>,
    pub clarification: Option<String>,
    pub draft: Option<(crate::tools::Action, Value)>,
    pub unavailable: Vec<&'static str>,
    pub evidence: Vec<Evidence>,
    /// The model's latest fragment, before rendering.
    pub html: Option<String>,
    /// The one rendered version this run posts.
    pub visual: Option<crate::visuals::Visual>,
    pub render_failed: bool,
}
type Shared = Arc<Mutex<Notes>>;
pub const MAX_CALLS: usize = 6;

mod datadog;
mod linear;
mod sentry;
use sentry::Recent;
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
pub(crate) fn valid_arguments(name: &str, raw: &str) -> bool {
    // Serde also accepts positional arrays for structs, but tools require objects.
    // Migrated providers such as Sentry are checked by their declarations.
    raw.trim_start().starts_with('{') && (apps::valid(name, raw) || extra::valid(name, raw))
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
    execute(input, scope, None, complete, lookup).await
}

/// `snapshot` replaces the live workspace read in offline tests only.
async fn execute<M, T>(
    input: Input<'_>,
    scope: Option<Arc<(crate::App, crate::Job)>>,
    snapshot: Option<crate::Workspace>,
    complete: impl Fn(Value) -> M + Send + Sync + 'static,
    lookup: impl Fn(u32) -> T + Send + Sync + 'static,
) -> Result<Answer, Failure>
where
    M: Future<Output = Result<Value, Failure>> + Send + 'static,
    T: Future<Output = Result<Evidence, Failure>> + Send + 'static,
{
    let failure = Arc::new(OnceLock::new());
    let notes = Shared::default();
    let sentry = Arc::new(Recent::new(lookup, notes.clone(), failure.clone()));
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
    // One snapshot of the channel's live scope decides the legacy tools, the
    // plugin tools and their guidance for this run. Every call rechecks it.
    let live = match (scope.as_ref().filter(|_| tools), snapshot) {
        (Some(_), Some(w)) => Some(w),
        (Some(scope), None) => Some(
            crate::queue::live_workspace(&scope.0, &scope.1)
                .await
                .map_err(|_| Failure::Revoked)?,
        ),
        (None, _) => None,
    };
    // Without a scope this is the OpenRouter model check. It offers only the
    // fixed-channel Sentry lookup, answered with synthetic evidence.
    let offer = Arc::new(match (&scope, &live) {
        (Some(scope), Some(w)) => scope.0.tools.offer(w),
        (None, _) if tools => Catalog::shared().map(|c| c.probe()).unwrap_or_default(),
        _ => plugin::Offer::default(),
    });
    let check = {
        let offer = offer.clone();
        Arc::new(move |name: &str, raw: &str| offer.valid(name, raw))
    };
    let mut builder = openrouter::builder(
        input.model,
        tools,
        complete,
        failure.clone(),
        offer.guidance(),
        check,
    )?;

    if tools {
        if let (Some(scope), Some(w)) = (scope, live) {
            let ctx = extra::Context {
                scope,
                notes: notes.clone(),
                failure: failure.clone(),
                recent: sentry,
            };
            builder = apps::register(builder, &w, &ctx, &|p| offer.migrated(p));
            builder = offer.register(builder, plugin::Dispatch::Host(ctx));
        } else {
            builder = offer.register(builder, plugin::Dispatch::Probe(sentry));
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
        .max_turns(if tools { MAX_CALLS + 1 } else { 1 })
        .tool_concurrency(1)
        .max_invalid_tool_call_retries(0)
        .max_consecutive_malformed_tool_calls(0)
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

#[cfg(test)]
mod tool_manifest {
    use super::{plugin::host_accepts_as, valid_arguments};
    use serde_json::Value;

    const FIXTURES: &str = include_str!(concat!(env!("OUT_DIR"), "/tool-fixtures.json"));
    const MANIFEST: &str = include_str!(concat!(env!("OUT_DIR"), "/tools.json"));
    const CASES: &str = include_str!("../packages/sdk/fixtures/tool-cases.json");

    /// What validates the same operation as a fixture tool on the host: the
    /// manifest alone for generic tools, a `provider/operation` binding for
    /// migrated tools, else a built-in tool.
    fn host(name: &str, operation: &str) -> String {
        match name {
            "graphql_fixture_search_issues" => "linear_search_issues".into(),
            "graphql_fixture_comment" => "linear_comment".into(),
            _ if name.starts_with("memo_fixture_") => "manifest".into(),
            _ => format!("{}/{operation}", name.split('_').next().unwrap()),
        }
    }

    /// `capabilities` picks between host bindings that share an operation.
    fn accepts(host: &str, name: &str, capabilities: &[&str], raw: &str) -> bool {
        if host == "manifest" {
            super::plugin::tests::generic::accepts(name, raw)
        } else if host.contains('/') {
            host_accepts_as(host, capabilities, raw)
        } else {
            valid_arguments(host, raw)
        }
    }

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
        let mut checked = 0;
        for (text, expected) in [(FIXTURES, 10), (MANIFEST, 32)] {
            let tools = tools(text);
            for tool in &tools {
                let name = tool["name"].as_str().unwrap();
                let host = host(name, tool["operation"].as_str().unwrap());
                let example = tool["example"].to_string();
                let capabilities: Vec<&str> = tool["capabilities"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|c| c.as_str().unwrap())
                    .collect();
                assert!(
                    accepts(&host, name, &capabilities, &example),
                    "{name} {example}"
                );
                let description = tool["description"].as_str().unwrap();
                assert!(description.ends_with(&format!(" Example arguments: {example}")));
            }
            assert_eq!(tools.len(), expected);
            checked += tools.len();
        }
        assert_eq!(checked, 42);
    }

    #[test]
    fn shared_cases_match_generated_schemas() {
        let tools = tools(FIXTURES);
        let cases: Value = serde_json::from_str(CASES).unwrap();
        for case in cases["cases"].as_array().unwrap() {
            let (name, args) = (case["tool"].as_str().unwrap(), case["args"].to_string());
            let tool = tools.iter().find(|t| t["name"] == name).unwrap();
            let host = host(name, tool["operation"].as_str().unwrap());
            assert_eq!(case["host"].as_str().unwrap(), host);
            assert_eq!(
                accepts(&host, name, &[], &args),
                case["valid"].as_bool().unwrap(),
                "{name} {args}"
            );
        }
    }
}
