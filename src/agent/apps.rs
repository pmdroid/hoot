use super::*;
use crate::{
    App, Job, policy,
    providers::{apps::Target, connection},
    queue, settings,
    tools::issue_key,
};

use super::extra::Context;
pub(super) const STANDALONE: [(&str, &str); 1] = [(super::sentry::SENTRY_TOOL, "sentry/issues")];

/// A standalone lookup against the live connection of `provider`. Plugin
/// tools bound to `datadog/alerts` run here too.
pub(super) fn lookup(ctx: &Context, provider: &str, w: &crate::Workspace) -> Option<Read> {
    let target = match provider {
        p if p == connection::id() => Target::Shared(w.linear_scope.clone()),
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
        let request = policy::Request::plugin(job, self.target.provider(), crate::Access::Read);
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
            .map_err(|e| Failure::provider_error(self.target.provider(), &e))?;
        Ok(self.citation.lock().unwrap().summary(summary))
    }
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
            issue_key(&key).map_err(|_| Failure::Stopped(Gap::Arguments))?;
            let w = queue::live_workspace(app, job)
                .await
                .map_err(|_| Failure::Revoked)?;
            (Target::Shared(w.linear_scope), Some(key))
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
