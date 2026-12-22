use super::*;
use crate::{App, Job, queue};

/// Only the current human message can select a fixed lookup.
pub(super) async fn explicit(
    scope: Arc<(App, Job)>,
    citation: Shared,
    _failure: Arc<OnceLock<Failure>>,
) -> Result<Option<String>, Failure> {
    let (app, job) = &*scope;
    if let Some(call) = app
        .tools
        .decode("command", json!({"text":job.text,"mode":"lookup"}))
        .await
        .map_err(|_| Failure::Stopped(Gap::Arguments))?
    {
        if call.writes {
            return Err(Failure::Revoked);
        }
        let row = Box::pin(crate::worker::plugin(app, job, &call, None)).await?;
        return Ok(Some(citation.lock().unwrap().summary(row)));
    }
    let words: Vec<_> = job.text.split_whitespace().collect();
    let [cmd] = words.as_slice() else {
        return Ok(None);
    };
    let id = cmd.to_ascii_lowercase();
    // Ungranted plugins have no run pin. Only report a missing connection
    // for an enabled bundled command, never run it from the global catalog.
    if app.tools.registry.get(&id).is_err() {
        if let Some(source) = crate::broker::bundled_source(&id)
            && crate::broker::Registry::bundled()
                .get(&id)
                .is_ok_and(|d| d.operations.values().any(|op| op.default_read))
            && !crate::registry::disabled(app, &id)
                .await
                .map_err(|_| Failure::Revoked)?
        {
            return Err(Failure::Missing(source.id));
        }
        if let Some(entry) = crate::registry::retired::installed(app, &id)
            .await
            .map_err(|_| Failure::Revoked)?
        {
            return Err(Failure::Retired(entry.name));
        }
        return Ok(None);
    }
    let w = queue::live_workspace(app, job)
        .await
        .map_err(|_| Failure::Revoked)?;
    let Some(call) = app.tools.default_read(cmd, &w).transpose()? else {
        return Ok(None);
    };
    let summary = Box::pin(crate::worker::plugin(app, job, &call, None)).await?;
    Ok(Some(citation.lock().unwrap().summary(summary)))
}
