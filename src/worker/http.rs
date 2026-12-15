use super::*;
use crate::{
    Grant, Workspace,
    broker::{self, Broker, Confirmation, Principal, principal::Mode},
    providers::apps::Summary,
    settings::grants::PgStore,
    tools::Invocation,
};
use serde_json::{Value, json};

struct Scope {
    app: App,
    job: Job,
    call: Invocation,
}

#[async_trait::async_trait]
impl broker::Guard for Scope {
    async fn check(&self) -> Result<()> {
        let live = super::plugin_scope(&self.app, &self.job, &self.call).await?;
        self.app.tools.verify_http(&self.call, &live, None)?;
        Ok(())
    }
}

/// The encrypted field set and the channel approval must refer to the same
/// connection generation. Token refresh rotates the token, not the field set.
pub(crate) async fn current(app: &App, grant: &Grant) -> Result<()> {
    let Ok(declaration) = app.tools.registry.get(&grant.plugin) else {
        return Ok(());
    };
    // Existing connections are fenced by run_secret and the live grant snapshot.
    if let broker::manifest::Credential::HostAuthorization { resource, .. } =
        &declaration.credential
    {
        ensure!(
            grant.connection == broker::SHARED && &grant.resource == resource,
            "unsupported connection or grant"
        );
        return Ok(());
    }
    if !app.tools.has_generic_tools(&grant.plugin) {
        return Ok(());
    }
    let oauth = matches!(
        declaration.credential,
        broker::manifest::Credential::Oauth2 { .. }
    );
    let current: bool = sqlx::query_scalar(
        "SELECT COALESCE(bool_and(revision=$4),false) AND
            (NOT $5 OR EXISTS (SELECT FROM plugin_grants
              WHERE team_id=$1 AND plugin_id=$2 AND connection_id=$3))
         FROM plugin_credentials WHERE team_id=$1 AND plugin_id=$2 AND connection_id=$3",
    )
    .bind(&app.config.team_id)
    .bind(&grant.plugin)
    .bind(&grant.connection)
    .bind(grant.revision)
    .bind(oauth)
    .fetch_one(&app.db)
    .await?;
    ensure!(current, "plugin connection changed");
    Ok(())
}

pub(super) async fn run(
    app: &App,
    job: &Job,
    live: &Workspace,
    call: &Invocation,
    commit: Option<(&Value, uuid::Uuid)>,
) -> Result<Summary, Failure> {
    let grant = app.tools.verify_http(call, live, None)?;
    if app.tools.workflow(call).is_some() {
        use broker::{graphql, manifest::Access};
        let scope = Scope {
            app: app.clone(),
            job: job.clone(),
            call: call.clone(),
        };
        let key = settings::load_secret(
            app,
            &call.plugin,
            Some(job.scope_revision),
            grant.operation == crate::Access::Write,
        )
        .await
        .map(zeroize::Zeroizing::new)
        .map_err(|_| Failure::Revoked)?;
        let (reader, writer) =
            crate::providers::connection::credentials(&key).map_err(|_| Failure::Revoked)?;
        let (key, access) = match commit {
            Some(_) if call.writes && !app.tools.watch(call) => {
                (writer.ok_or(Failure::Revoked)?, Access::Write)
            }
            Some(_) => return Err(Failure::Revoked),
            None => (reader, Access::Read),
        };
        let target = commit.map(|c| c.0);
        let request = graphql::invoke(
            &app.http,
            &call.plugin,
            key,
            &call.operation,
            json!({"input":call.args,"target":target}),
            access,
            Some(&scope),
            #[cfg(test)]
            app.tools.endpoint.as_deref(),
        );
        #[cfg(test)]
        let request = async {
            if app.tools.endpoint.is_none() {
                let action = crate::tools::Action::Plugin(call.clone());
                return app.providers.query(key, live, &action, target).await;
            }
            request.await
        };
        let row = request.await.map_err(|e| {
            e.downcast_ref::<Failure>()
                .copied()
                .unwrap_or(Failure::App("plugin"))
        })?;
        let live = super::plugin_scope(app, job, call).await?;
        app.tools
            .check_workflow(call, &live, &row.data, commit.is_some())?;
        return Ok(row);
    }
    let access = if call.writes {
        broker::manifest::Access::Write
    } else {
        broker::manifest::Access::Read
    };
    let principal = Principal::resolve(
        Mode::Channel,
        &live.channel,
        &live.grants,
        &call.plugin,
        access,
    )
    .map_err(|_| Failure::Revoked)?;
    let broker = if let Some(release) = app.tools.installed.get(&call.plugin) {
        let operation = if call.writes {
            Access::Write
        } else {
            Access::Read
        };
        release.broker(app, &call.plugin, Some((job, operation)))
    } else {
        Broker::new(
            app.tools.registry.clone(),
            Arc::new(PgStore(app.clone())),
            app.http.clone(),
        )
    }
    .guarded(Scope {
        app: app.clone(),
        job: job.clone(),
        call: call.clone(),
    });
    #[cfg(test)]
    let broker = match &app.tools.endpoint {
        Some(url) => broker.with_rewrite(url),
        None => broker,
    };
    let failed = Failure::App("plugin");
    let plan = broker
        .plan(&call.plugin, &call.operation, call.args.clone())
        .await
        .map_err(|_| failed)?;
    if plan.access() != access || !plan.covers(&grant.resource) {
        return Err(Failure::Revoked);
    }
    let approval = if call.writes {
        let preview = plan.preview();
        let summary = format!(
            "{} {} {}",
            preview["method"].as_str().unwrap_or_default(),
            preview["url"].as_str().unwrap_or_default(),
            preview["body"]
        );
        if summary.len() > 1500 {
            return Err(failed);
        }
        let target = json!({"summary":summary, "digest":plan.digest(), "grant": grant});
        let Some((confirmed, receipt)) = commit else {
            return Ok(Summary {
                data: target,
                link: String::new(),
            });
        };
        if confirmed != &target {
            return Err(Failure::Revoked);
        }
        Some(Confirmation::approved(receipt.to_string(), plan.digest()))
    } else {
        if commit.is_some() {
            return Err(Failure::Revoked);
        }
        None
    };
    let link = plan.source_link();
    let data = broker
        .execute(plan, &principal, approval.as_ref())
        .await
        .map_err(|e| e.downcast_ref::<Failure>().copied().unwrap_or(failed))?;
    let live = super::plugin_scope(app, job, call).await?;
    app.tools.verify_http(call, &live, Some(&data))?;
    Ok(Summary { data, link })
}
