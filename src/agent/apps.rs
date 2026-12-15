use super::*;
use crate::{
    App, Job, policy,
    providers::{apps::Target, linear::issue_key},
    queue, settings,
};

use super::{
    datadog::{Datadog, MonitorArgs},
    extra::Context,
    linear::{IssueArgs, Linear},
    plugin::{Binding, Call},
};
/// Standalone lookups a manifest may bind to. They run through [`Read`].
pub(super) fn binding(key: &str) -> Option<Binding> {
    match key {
        "linear/issue" => Some(Binding {
            gate: "linear",
            parse: |raw| {
                serde_json::from_str::<IssueArgs>(raw)
                    .ok()
                    .filter(|a| issue_key(&a.identifier).is_ok())
                    .map(|a| Call::Lookup(Some(a.identifier)))
            },
        }),
        "datadog/alerts" => Some(Binding {
            gate: "datadog",
            parse: |raw| {
                serde_json::from_str::<MonitorArgs>(raw)
                    .ok()
                    .map(|_| Call::Lookup(None))
            },
        }),
        _ => None,
    }
}

/// The legacy advertised names of the standalone lookups. Plugins may not take them.
pub(super) const STANDALONE: [&str; 2] = [Linear::NAME, Datadog::NAME];

/// A standalone lookup against the live connection of `provider`.
pub(super) fn lookup(ctx: &Context, provider: &str, w: &crate::Workspace) -> Option<Read> {
    let target = match provider {
        "linear" => Target::Linear(w.linear_scope.clone()),
        "datadog" => Target::Datadog(w.datadog_site.clone()),
        _ => return None,
    };
    Some(Read {
        scope: ctx.scope.clone(),
        target,
        citation: ctx.notes.clone(),
        failure: ctx.failure.clone(),
    })
}

pub(super) fn valid(name: &str, raw: &str) -> bool {
    match name {
        Linear::NAME => serde_json::from_str::<IssueArgs>(raw)
            .is_ok_and(|args| issue_key(&args.identifier).is_ok()),
        Datadog::NAME => serde_json::from_str::<MonitorArgs>(raw).is_ok(),
        _ => false,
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

/// Legacy registration for providers the manifest does not describe yet.
pub(super) fn register(
    mut builder: rig::AgentBuilder,
    w: &crate::Workspace,
    ctx: &Context,
    migrated: &dyn Fn(&str) -> bool,
) -> rig::AgentBuilder {
    builder = super::extra::register(builder, w, ctx, migrated);
    for provider in ["linear", "datadog"] {
        if migrated(provider) || !super::extra::enabled(w, provider) {
            continue;
        }
        let Some(read) = lookup(ctx, provider, w) else {
            continue;
        };
        builder = match provider {
            "linear" => builder.tool(Linear(read)),
            _ => builder.tool(Datadog(read)),
        };
    }
    builder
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
