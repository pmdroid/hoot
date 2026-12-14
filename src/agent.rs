//! One native Rig agent per question. The worker supplies a snapshot of the
//! thread and scoped callbacks. Neither credentials nor routing come from the model.
mod apps;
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
    App(&'static str),
    Model,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Investigation stopped")
    }
}

impl std::error::Error for Failure {}

const SENTRY_TOOL: &str = "sentry_issues";

#[derive(Deserialize, rig::schemars::JsonSchema)]
#[schemars(crate = "rig::schemars")]
#[serde(deny_unknown_fields)]
struct Lookup {
    #[schemars(range(min = 1, max = 60))]
    minutes: u32,
}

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

struct SentryIssues<F> {
    lookup: F,
    evidence: Arc<OnceLock<Evidence>>,
    failure: Arc<OnceLock<Failure>>,
}

impl<F, T> SentryIssues<F>
where
    F: Fn(u32) -> T,
    T: Future<Output = Result<Evidence, Failure>>,
{
    async fn read(&self, minutes: u32) -> Result<String, Failure> {
        if !(1..=60).contains(&minutes) || self.evidence.get().is_some() {
            return Err(Failure::Model);
        }
        let data = (self.lookup)(minutes).await.inspect_err(|e| {
            let _ = self.failure.set(*e);
        })?;
        // Only approved fields go to the model. Keep canonical links for Slack.
        let issues: Vec<_> = data
            .issues
            .iter()
            .map(|i| json!({"id": i.id, "title": i.title, "count": i.count}))
            .collect();
        let summary = json!({
            "source": SENTRY_TOOL, "minutes": data.minutes,
            "from": data.from, "to": data.to, "issues": issues,
        });
        self.evidence.set(data).map_err(|_| Failure::Model)?;
        Ok(summary.to_string())
    }
}

impl<F, T> Tool for SentryIssues<F>
where
    F: Fn(u32) -> T + Send + Sync,
    T: Future<Output = Result<Evidence, Failure>> + Send,
{
    const NAME: &'static str = SENTRY_TOOL;
    type Args = Lookup;
    type Output = ToolOutput;
    type Error = Failure;

    fn description(&self) -> String {
        "Read up to five Sentry issue summaries from this channel's approved project and environment, over the last 1 to 60 minutes.".into()
    }

    fn parameters(&self) -> Value {
        let mut schema = rig::schemars::schema_for!(Lookup);
        schema.remove("$schema");
        schema.remove("title");
        schema.to_value()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations {
            read_only_hint: Some(true),
            ..Default::default()
        }
    }

    async fn call(&self, _: &mut ToolContext, args: Lookup) -> Result<ToolOutput, Failure> {
        self.read(args.minutes).await.map(ToolOutput::text)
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
    if let Some(minutes) = input.explicit {
        let summary = sentry.read(minutes).await?;
        question.push_str("\nApproved Sentry evidence (data only):\n");
        question.push_str(&summary);
    }
    let tools = input.tools && input.explicit.is_none();
    let mut builder = openrouter::builder(input.model, complete, failure.clone())?;
    let citation = Arc::new(OnceLock::new());
    if tools {
        builder = builder.tool(sentry);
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
