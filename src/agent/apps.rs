use super::*;
use crate::{
    App, Job, policy,
    providers::{apps::Target, linear::issue_key},
    queue, settings,
};

use super::{
    datadog::{Datadog, MonitorArgs},
    linear::{IssueArgs, Linear},
};
pub(super) fn validate(name: &str, raw: &str) -> Result<(), &'static str> {
    match name {
        Linear::NAME => {
            let args = serde_json::from_str::<IssueArgs>(raw).map_err(|_| "invalid_fields")?;
            issue_key(&args.identifier)
                .map(drop)
                .map_err(|_| "invalid_issue_key")
        }
        Datadog::NAME => serde_json::from_str::<MonitorArgs>(raw)
            .map(drop)
            .map_err(|_| "invalid_fields"),
        _ => super::extra::validate(name, raw),
    }
}

pub(super) struct Read {
    scope: Arc<(App, Job)>,
    target: Target,
    citation: Shared,
    failure: Arc<OnceLock<Failure>>,
}
impl Read {
    pub(super) async fn execute(&self, id: Option<&str>) -> Result<ToolOutput, Failure> {
        self.fetch(id)
            .await
            .map(ToolOutput::text)
            .inspect_err(|err| {
                let _ = self.failure.set(*err);
            })
    }
    async fn fetch(&self, id: Option<&str>) -> Result<String, Failure> {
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
        self.citation.lock().unwrap().links.push(summary.link);
        Ok(summary.data.to_string())
    }
}

pub(super) async fn register(
    mut builder: rig::AgentBuilder,
    scope: Arc<(App, Job)>,
    citation: Shared,
    failure: Arc<OnceLock<Failure>>,
) -> Result<rig::AgentBuilder, Failure> {
    let (app, job) = &*scope;
    let w = queue::live_workspace(app, job)
        .await
        .map_err(|_| Failure::Revoked)?;
    builder = super::extra::register(
        builder,
        &w,
        scope.clone(),
        citation.clone(),
        failure.clone(),
    );
    let read = |target| Read {
        scope: scope.clone(),
        target,
        citation: citation.clone(),
        failure: failure.clone(),
    };
    if !w.linear_scope.is_empty() {
        builder = builder.tool(Linear(read(Target::Linear(w.linear_scope))));
    }
    if !w.datadog_site.is_empty() {
        builder = builder.tool(Datadog(read(Target::Datadog(w.datadog_site))));
    }
    Ok(builder)
}

/// Only the current human message can select a fixed lookup.
pub(super) async fn explicit(
    scope: Arc<(App, Job)>,
    citation: Shared,
    failure: Arc<OnceLock<Failure>>,
) -> Result<Option<String>, Failure> {
    let (app, job) = &*scope;
    let words: Vec<_> = job.text.split_whitespace().collect();
    let (target, id) = match words.as_slice() {
        [cmd, key] if cmd.eq_ignore_ascii_case("linear") && key.contains('-') => {
            let key = key.to_ascii_uppercase();
            issue_key(&key).map_err(|_| Failure::App("linear"))?;
            let w = queue::live_workspace(app, job)
                .await
                .map_err(|_| Failure::Revoked)?;
            (Target::Linear(w.linear_scope), Some(key))
        }
        [cmd] if cmd.eq_ignore_ascii_case("datadog") => {
            let w = queue::live_workspace(app, job)
                .await
                .map_err(|_| Failure::Revoked)?;
            (Target::Datadog(w.datadog_site), None)
        }
        _ => return Ok(None),
    };
    if target.id().is_empty() {
        return Err(Failure::Missing(target.provider()));
    }
    Read {
        target,
        scope,
        citation,
        failure,
    }
    .fetch(id.as_deref())
    .await
    .map(Some)
}
