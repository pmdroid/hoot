use super::*;
use crate::{
    App, Job, policy,
    providers::apps::{Target, issue_key},
    queue, settings,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IssueArgs {
    identifier: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MonitorArgs {}

pub(super) fn valid(name: &str, raw: &str) -> bool {
    match name {
        Linear::NAME => serde_json::from_str::<IssueArgs>(raw)
            .is_ok_and(|args| issue_key(&args.identifier).is_ok()),
        Datadog::NAME => serde_json::from_str::<MonitorArgs>(raw).is_ok(),
        _ => false,
    }
}

struct Read {
    scope: Arc<(App, Job)>,
    target: Target,
    citation: Arc<OnceLock<String>>,
    failure: Arc<OnceLock<Failure>>,
}
impl Read {
    async fn execute(&self, id: Option<&str>) -> Result<ToolOutput, Failure> {
        self.fetch(id).await.inspect_err(|err| {
            let _ = self.failure.set(*err);
        })
    }
    async fn fetch(&self, id: Option<&str>) -> Result<ToolOutput, Failure> {
        let (app, job) = &*self.scope;
        let key = settings::run_secret(app, self.target.provider(), job.scope_revision)
            .await
            .map_err(|_| Failure::Revoked)?;
        policy::verify_audience(app, job)
            .await
            .map_err(|_| Failure::Revoked)?;
        let w = queue::live_workspace(app, job)
            .await
            .map_err(|_| Failure::Revoked)?;
        let request = policy::Request {
            connection: self.target.provider(),
            project_id: self.target.id(),
            org: "",
            project: "",
            environment: "",
            ..policy::Request::job(job, self.target.operation())
        };
        if !policy::allow(app, &w, &request, &app.db)
            .await
            .unwrap_or(false)
        {
            return Err(Failure::Revoked);
        }
        let summary = app
            .providers
            .read_external(&key, &self.target, id)
            .await
            .map_err(|_| Failure::App(self.target.provider()))?;
        self.citation
            .set(summary.link)
            .map_err(|_| Failure::Model)?;
        Ok(ToolOutput::text(summary.data.to_string()))
    }
}

struct Linear(Read);
impl Tool for Linear {
    const NAME: &'static str = "linear_issue";
    type Args = IssueArgs;
    type Error = Failure;
    type Output = ToolOutput;
    fn description(&self) -> String {
        "Look up a Linear issue title and current status by issue key, such as ENG-42, in the approved project.".into()
    }
    fn parameters(&self) -> Value {
        json!({"type":"object","properties":{"identifier":{"type":"string","pattern":"^[A-Z0-9]{1,32}-[1-9][0-9]*$"}},"required":["identifier"],"additionalProperties":false})
    }
    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations {
            read_only_hint: Some(true),
            ..Default::default()
        }
    }
    async fn call(&self, _: &mut ToolContext, args: IssueArgs) -> Result<ToolOutput, Failure> {
        self.0.execute(Some(&args.identifier)).await
    }
}
struct Datadog(Read);
impl Tool for Datadog {
    const NAME: &'static str = "datadog_monitors";
    type Args = MonitorArgs;
    type Error = Failure;
    type Output = ToolOutput;
    fn description(&self) -> String {
        "Read the current status of the channel's approved Datadog monitor.".into()
    }
    fn parameters(&self) -> Value {
        json!({"type":"object","properties":{},"additionalProperties":false})
    }
    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations {
            read_only_hint: Some(true),
            ..Default::default()
        }
    }
    async fn call(&self, _: &mut ToolContext, _: MonitorArgs) -> Result<ToolOutput, Failure> {
        self.0.execute(None).await
    }
}

pub(super) async fn register(
    mut builder: rig::AgentBuilder,
    scope: Arc<(App, Job)>,
    citation: Arc<OnceLock<String>>,
    failure: Arc<OnceLock<Failure>>,
) -> Result<rig::AgentBuilder, Failure> {
    let (app, job) = &*scope;
    let w = queue::live_workspace(app, job)
        .await
        .map_err(|_| Failure::Revoked)?;
    let read = |target| Read {
        scope: scope.clone(),
        target,
        citation: citation.clone(),
        failure: failure.clone(),
    };
    if !w.linear_project.is_empty() {
        builder = builder.tool(Linear(read(Target::Linear(w.linear_project))));
    }
    if !w.datadog_monitor.is_empty() {
        builder = builder.tool(Datadog(read(Target::Datadog(w.datadog_monitor))));
    }
    Ok(builder)
}
