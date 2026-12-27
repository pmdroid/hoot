//! `implementation_start`, `implementation_status`, `implementation_steer`
//! and `implementation_stop` as model tools in an ordinary chat turn.
//!
//! They are offered exactly where the sandbox tools are ([`super::sandbox::
//! offered`]: an interactive run, a host with a VM supervisor and the
//! channel's sandbox permission on), and only once this process runs
//! Implementer jobs ([`crate::implementer::run::Host::enabled`]).
//!
//! - `implementation_start` accepts a task and the same optional repository
//!   arguments as `sandbox_start`. The repository and model are pinned with
//!   [`crate::implementer::model::pin`] at admission and stored with the job,
//!   with the scope and sandbox revisions this turn was offered the tools
//!   under. Once the job is queued the tool answers at once and the turn
//!   ends; the job runs in the background and posts its result in the thread.
//!   A second start from the same turn, or in a thread whose job is still
//!   running, returns that job's status instead.
//! - Status, steering and stop are bound to the job, the requester (the
//!   person whose turn this is) and the thread. A direction is text only:
//!   the arguments have no field for the model, a target or permissions.
//!
//! The model never names a channel, thread or person. Each call is bound to
//! the host's own run.
use super::*;
use crate::implementer::jobs::{self, Control, Grant, Limits, Start, Started, Status};
use crate::implementer::{controls, model};
use crate::{App, Job};

pub(crate) const START: &str = "implementation_start";
pub(crate) const STATUS: &str = "implementation_status";
pub(crate) const STEER: &str = "implementation_steer";
pub(crate) const STOP: &str = "implementation_stop";

const TOOLS: [&str; 4] = [START, STATUS, STEER, STOP];

pub(super) fn owned(name: &str) -> bool {
    TOOLS.contains(&name)
}

/// The most calls of `name` one turn may make.
pub(super) fn max_calls(name: &str) -> usize {
    match name {
        START => 1,
        STEER | STOP => 2,
        _ => 4,
    }
}

#[derive(Deserialize, rig_core::schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rig_core::schemars")]
pub(super) struct JobArgs {
    /// The job's ID, as implementation_start returned it. Without it, the
    /// newest job in this thread.
    #[schemars(length(min = 1, max = 64))]
    pub job_id: Option<String>,
}

#[derive(Deserialize, rig_core::schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rig_core::schemars")]
pub(super) struct SteerArgs {
    /// The job's ID. Without it, the newest job in this thread.
    #[schemars(length(min = 1, max = 64))]
    pub job_id: Option<String>,
    /// What the requester wants the job to do differently, in their words.
    #[schemars(length(min = 1, max = 4000))]
    pub direction: String,
}

/// `implementation_start` takes any object, so that an invalid repository, a target
/// or a VM choice is refused with its own reason rather than lost as a
/// schema error. The other tools take only their own fields.
pub(super) fn valid(name: &str, raw: &str) -> bool {
    if !raw.trim_start().starts_with('{') {
        return false;
    }
    match name {
        START => serde_json::from_str::<serde_json::Map<String, Value>>(raw).is_ok(),
        STATUS | STOP => serde_json::from_str::<JobArgs>(raw).is_ok(),
        STEER => serde_json::from_str::<SteerArgs>(raw).is_ok(),
        _ => false,
    }
}

/// The task of an `implementation_start` call, or the fixed reason it is
/// refused. Anything besides the task is read as `sandbox_start` reads its
/// arguments. Both tools default to scratch.
pub(super) fn parse_start(args: &Value) -> Result<String, &'static str> {
    let Value::Object(fields) = args else {
        return Err("invalid_arguments");
    };
    let mut rest = fields.clone();
    let task = match rest.remove("task") {
        Some(Value::String(task)) if !task.trim().is_empty() => task,
        _ => return Err("missing_task"),
    };
    crate::sandbox::tools::parse(&Value::Object(rest))?;
    if task.len() > jobs::MAX_TASK_BYTES {
        return Err("task_too_long");
    }
    Ok(task)
}

/// The sandbox revision to offer the tools under, or `None` when they are
/// not offered to this run.
pub(super) async fn offered(app: &App, job: &Job, interactive: bool) -> Option<i64> {
    if !app.implementer.enabled() {
        return None;
    }
    super::sandbox::offered(app, job, interactive).await
}

fn hint(reason: &str) -> &'static str {
    match reason {
        "repository_unavailable"
        | "malformed_repository"
        | "repository_metadata"
        | "invalid_revision" => {
            "Use an authorized repository as owner/name with an optional full commit SHA."
        }
        "vm_selection" | "unknown_argument" | "invalid_arguments" => {
            "Call implementation_start with only a task."
        }
        "missing_task" => "Give the task to do in one task field.",
        "task_too_long" | "invalid_request" => "Give a shorter task.",
        "queue_full" => {
            "Hoot already runs as many background jobs as it may. Say so and suggest trying again later."
        }
        "not_requester" => "Only the person who started the job can see, steer or stop it.",
        "wrong_thread" | "unknown_job" | "no_job" => "There is no such job in this thread.",
        "job_finished" => "The job already ended.",
        "direction_empty" | "direction_too_long" => "Give one direction of at most 4000 bytes.",
        _ => "Background jobs are not available for this request. Say so.",
    }
}

fn refused(reason: &'static str) -> Value {
    json!({"status": "refused", "reason": reason, "hint": hint(reason)})
}

/// A job's status for the model. No task text, model output or guest output.
pub(super) fn status_json(status: &Status) -> Value {
    json!({
        "job_id": status.id.to_string(),
        "state": status.state.as_str(),
        "tool_calls": status.tool_calls,
        "max_tool_calls": status.max_tool_calls,
        "pending_directions": status.pending,
        "note": crate::implementer::progress::note(status),
        "deadline": status.deadline.to_rfc3339(),
    })
}

fn failure(error: jobs::Error) -> Value {
    match error {
        jobs::Error::Refused(refusal) => refused(refusal.reason()),
        jobs::Error::Db(_) => refused("unavailable"),
    }
}

#[derive(Clone)]
pub(crate) struct Host {
    scope: Arc<(App, Job)>,
    offered: i64,
}

impl Host {
    /// The job a control names: its ID, or the newest job in this thread.
    async fn job(&self, id: Option<&str>) -> Result<uuid::Uuid, Value> {
        let (app, job) = &*self.scope;
        match id {
            Some(id) => uuid::Uuid::parse_str(id.trim()).map_err(|_| refused("unknown_job")),
            None => match jobs::latest(app, &job.channel, &job.root).await {
                Ok(Some(id)) => Ok(id),
                Ok(None) => Err(refused("no_job")),
                Err(_) => Err(refused("unavailable")),
            },
        }
    }

    fn control(&self, id: uuid::Uuid) -> Control<'_> {
        let job = &self.scope.1;
        Control {
            job: id,
            channel: &job.channel,
            root: &job.root,
            actor: &job.actor,
        }
    }

    async fn start(&self, args: Value) -> Value {
        let task = match parse_start(&args) {
            Ok(task) => task,
            Err(reason) => return refused(reason),
        };
        let (app, job) = &*self.scope;
        let Ok(key) = crate::settings::run_secret(app, "openrouter", job.scope_revision).await
        else {
            return refused("model_unavailable");
        };
        let mut pin = match model::pin(app, &key, &job.model, job.model_revision).await {
            Ok(pin) => pin,
            Err(refusal) => return refused(refusal.reason()),
        };
        if args.get("repository").is_some() {
            let Ok(source) = Box::pin(crate::results::Source::pin(app, job, &args)).await else {
                return refused("repository_unavailable");
            };
            pin.repository = Some(source);
        }
        let start = Start {
            channel: &job.channel,
            root: &job.root,
            actor: &job.actor,
            origin: &job.ts,
            model: &pin.model,
            task: &task,
            limits: Limits::default(),
            grant: Some(Grant {
                pin: &pin,
                scope_revision: job.scope_revision,
                sandbox_revision: self.offered,
            }),
        };
        match jobs::implementation_start(app, &start, jobs::DEFAULT_CAPACITY).await {
            Ok(Started::Admitted(status)) => {
                controls::post_progress(app, &status).await;
                app.implementer.wake();
                json!({
                    "status": "queued",
                    "source":pin.repository.as_ref().map(crate::results::Source::args),
                    "job": status_json(&status),
                    "hint": "The job runs in the background in its own isolated workspace and posts its result in this thread. Acknowledge it in one short sentence and end your answer now; do not wait for it or describe results it has not posted.",
                })
            }
            Ok(Started::Duplicate(status)) => json!({
                "status": "already_started",
                "job": status_json(&status),
                "hint": "This message already started this job. Report its status.",
            }),
            Ok(Started::Busy(status)) => json!({
                "status": "busy",
                "job": status_json(&status),
                "hint": "This thread already has a job running. Report its status; the requester can steer or stop it.",
            }),
            Err(error) => failure(error),
        }
    }

    async fn status(&self, args: JobArgs) -> Value {
        let id = match self.job(args.job_id.as_deref()).await {
            Ok(id) => id,
            Err(refusal) => return refusal,
        };
        let (app, job) = &*self.scope;
        match jobs::implementation_status(app, &self.control(id)).await {
            Ok(status) => {
                let mut value = json!({"status":"ok","job":status_json(&status)});
                if status.state.as_str() == "succeeded"
                    && let Some(result) = crate::results::latest(app, job).await
                    && let Ok(s) = Box::pin(crate::results::load(app, job, result)).await
                    && s.job == status.id
                {
                    value["verified"] = crate::results::summary(&s);
                }
                value
            }
            Err(error) => failure(error),
        }
    }

    async fn steer(&self, args: SteerArgs) -> Value {
        let id = match self.job(args.job_id.as_deref()).await {
            Ok(id) => id,
            Err(refusal) => return refusal,
        };
        let (app, job) = &*self.scope;
        // One direction per message: a redelivered message is not queued twice.
        let event = format!("turn:{}", job.ts);
        match jobs::implementation_steer(app, &self.control(id), &event, &args.direction).await {
            Ok(ack) => {
                controls::refresh(app, id).await;
                json!({
                    "status": if ack.duplicate { "already_queued" } else { "queued" },
                    "job_id": ack.job.to_string(),
                    "position": ack.position,
                    "hint": "The job applies the direction before its next model turn, or reports it as too late if it already finished.",
                })
            }
            Err(error) => failure(error),
        }
    }

    async fn stop(&self, args: JobArgs) -> Value {
        let id = match self.job(args.job_id.as_deref()).await {
            Ok(id) => id,
            Err(refusal) => return refusal,
        };
        let app = &self.scope.0;
        match jobs::implementation_stop(app, &self.control(id)).await {
            Ok(status) => {
                controls::refresh(app, id).await;
                json!({"status": "stopped", "job": status_json(&status)})
            }
            Err(error) => failure(error),
        }
    }
}

const START_DESCRIPTION: &str = "Start a background Implementer job for a coding task that takes longer than this answer. It works alone in an isolated scratch workspace or the specified authorized repository at a pinned commit, with channel network permissions and no host credentials, runs commands and edits files there, and posts a summary in this thread when done. Give a task and optionally the repository as owner/name. Only the person asking can steer or stop it. After it is queued, acknowledge it in one sentence and end your answer.";
const STATUS_DESCRIPTION: &str = "Show the state of this thread's background Implementer job: queued, working, finished or stopped, with its tool calls used and directions waiting.";
const STEER_DESCRIPTION: &str = "Send a direction from the requester to this thread's running background Implementer job. It applies the direction before its next step. A direction is text: it cannot change the model, the workspace or permissions.";
const STOP_DESCRIPTION: &str = "Stop this thread's background Implementer job now, at the requester's request. Its running command is cancelled and its workspace is deleted.";

fn parameters<T: rig_core::schemars::JsonSchema>(example: Value) -> Value {
    let mut schema = rig_core::schemars::schema_for!(T);
    schema.remove("$schema");
    schema.remove("title");
    if schema.get("properties").is_none() {
        schema.insert("properties".into(), json!({}));
    }
    schema.insert("examples".into(), json!([example]));
    schema.to_value()
}

fn annotations() -> ToolAnnotations {
    ToolAnnotations {
        read_only_hint: Some(false),
        ..Default::default()
    }
}

pub(super) struct StartTool(Host);
pub(super) struct StatusTool(Host);
pub(super) struct SteerTool(Host);
pub(super) struct StopTool(Host);

impl Tool for StartTool {
    const NAME: &'static str = START;
    type Args = Value;
    type Output = ToolOutput;
    type Error = Failure;
    fn annotations(&self) -> ToolAnnotations {
        annotations()
    }
    fn description(&self) -> String {
        START_DESCRIPTION.to_owned()
    }
    fn parameters(&self) -> Value {
        let mut schema = super::sandbox::start_parameters();
        schema["properties"]["task"] =
            json!({"type":"string","minLength":1,"maxLength":jobs::MAX_TASK_BYTES});
        schema["required"] = json!(["task"]);
        schema["examples"] = json!([{"task":"Write and test a parser."}]);
        schema
    }
    async fn call(&self, _: &mut ToolContext, args: Value) -> Result<ToolOutput, Failure> {
        Ok(ToolOutput::text(self.0.start(args).await.to_string()))
    }
}

impl Tool for StatusTool {
    const NAME: &'static str = STATUS;
    type Args = JobArgs;
    type Output = ToolOutput;
    type Error = Failure;
    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations {
            read_only_hint: Some(true),
            ..Default::default()
        }
    }
    fn description(&self) -> String {
        STATUS_DESCRIPTION.to_owned()
    }
    fn parameters(&self) -> Value {
        parameters::<JobArgs>(json!({}))
    }
    async fn call(&self, _: &mut ToolContext, args: JobArgs) -> Result<ToolOutput, Failure> {
        Ok(ToolOutput::text(self.0.status(args).await.to_string()))
    }
}

impl Tool for SteerTool {
    const NAME: &'static str = STEER;
    type Args = SteerArgs;
    type Output = ToolOutput;
    type Error = Failure;
    fn annotations(&self) -> ToolAnnotations {
        annotations()
    }
    fn description(&self) -> String {
        STEER_DESCRIPTION.to_owned()
    }
    fn parameters(&self) -> Value {
        parameters::<SteerArgs>(json!({"direction": "Use pytest instead of unittest."}))
    }
    async fn call(&self, _: &mut ToolContext, args: SteerArgs) -> Result<ToolOutput, Failure> {
        Ok(ToolOutput::text(self.0.steer(args).await.to_string()))
    }
}

impl Tool for StopTool {
    const NAME: &'static str = STOP;
    type Args = JobArgs;
    type Output = ToolOutput;
    type Error = Failure;
    fn annotations(&self) -> ToolAnnotations {
        annotations()
    }
    fn description(&self) -> String {
        STOP_DESCRIPTION.to_owned()
    }
    fn parameters(&self) -> Value {
        parameters::<JobArgs>(json!({}))
    }
    async fn call(&self, _: &mut ToolContext, args: JobArgs) -> Result<ToolOutput, Failure> {
        Ok(ToolOutput::text(self.0.stop(args).await.to_string()))
    }
}

/// Offer the four tools under sandbox revision `offered`.
pub(super) fn register(
    builder: rig_agent::AgentBuilder,
    scope: Arc<(App, Job)>,
    offered: i64,
) -> rig_agent::AgentBuilder {
    let host = Host { scope, offered };
    builder
        .tool(StartTool(host.clone()))
        .tool(StatusTool(host.clone()))
        .tool(SteerTool(host.clone()))
        .tool(StopTool(host))
}

#[cfg(test)]
pub(crate) fn host(scope: Arc<(App, Job)>, offered: i64) -> Host {
    Host { scope, offered }
}

#[cfg(test)]
impl Host {
    pub(crate) async fn call(&self, name: &str, args: Value) -> Value {
        match name {
            START => self.start(args).await,
            STATUS => self.status(serde_json::from_value(args).unwrap()).await,
            STEER => self.steer(serde_json::from_value(args).unwrap()).await,
            STOP => self.stop(serde_json::from_value(args).unwrap()).await,
            _ => unreachable!(),
        }
    }
}

#[cfg(test)]
pub(crate) fn valid_for_test(name: &str, raw: &str) -> bool {
    valid(name, raw)
}

#[cfg(test)]
pub(crate) async fn offered_for_test(app: &App, job: &Job, interactive: bool) -> Option<i64> {
    offered(app, job, interactive).await
}

#[cfg(test)]
mod tests;
