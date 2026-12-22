use super::*;
use crate::{
    Grant, Workspace,
    broker::{self, Broker, Confirmation, Principal, principal::Mode},
    providers::apps::Summary,
    settings::grants::PgStore,
    tools::Invocation,
};

fn plugin_failure(e: &anyhow::Error, fallback: Failure) -> Failure {
    e.downcast_ref::<broker::ReadFailure>()
        .map(|reason| Failure::Read(*reason))
        .or_else(|| e.downcast_ref::<Failure>().copied())
        .unwrap_or(fallback)
}

fn paws_issue_link(call: &Invocation, data: &Value, fallback: String) -> String {
    if call.plugin != "paws" || !matches!(call.operation.as_str(), "create" | "status") {
        return fallback;
    }
    // The protected API URL is not a customer-facing link. Register only the
    // canonical Linear issue URL of the verified result as evidence.
    let Some(raw) = data["url"].as_str() else {
        return String::new();
    };
    let Some(key) = data["identifier"].as_str() else {
        return String::new();
    };
    let Some(rest) = raw.strip_prefix("https://linear.app/") else {
        return String::new();
    };
    let Some((workspace, issue)) = rest.split_once("/issue/") else {
        return String::new();
    };
    if (1..=100).contains(&workspace.len())
        && workspace
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        && issue == key
        && (1..=43).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        raw.to_owned()
    } else {
        String::new()
    }
}
use serde_json::{Value, json};

struct Scope {
    app: App,
    job: Job,
    call: Invocation,
    personal_grant: Option<uuid::Uuid>,
}

#[async_trait::async_trait]
impl broker::Guard for Scope {
    async fn check(&self) -> Result<()> {
        let live = super::plugin_scope(&self.app, &self.job, &self.call).await?;
        self.app.tools.verify_http(&self.call, &live, None)?;
        if let Some(id) = self.personal_grant {
            crate::paws_links::still_current(&self.app, &self.job.actor, id).await?;
        }
        if let Some(ticket) = self.job.mcp_ticket {
            let valid: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM queue_runs
                WHERE id=$1 AND token=$2 AND mcp_ticket=$3 AND mcp_choice='resume'
                AND mcp_until>clock_timestamp() AND lease_until>clock_timestamp())",
            )
            .bind(self.job.id)
            .bind(self.job.token)
            .bind(ticket)
            .fetch_one(&self.app.db)
            .await?;
            ensure!(valid, "expired MCP continuation");
        }
        Ok(())
    }

    async fn check_target(&self, url: &url::Url) -> Result<()> {
        let origin = url.origin().ascii_serialization();
        if crate::channels::network_allowed(
            &self.app,
            &self.job.team_id,
            self.job.generation,
            &self.job.channel,
            &origin,
        )
        .await?
        {
            return Ok(());
        }
        let _ =
            crate::channels::audit_network_denied(&self.app, &self.job, "destination_restricted")
                .await;
        Err(anyhow::anyhow!(
            "destination restricted by workspace or channel policy"
        ))
    }
}

/// The encrypted field set and the channel approval must refer to the same
/// connection generation. Token refresh rotates the token, not the field set.
pub(crate) async fn current(app: &App, w: &Workspace, grant: &Grant) -> Result<()> {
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
    if declaration.connection.is_some() {
        ensure!(
            grant.connection == broker::SHARED && grant.operation == Access::Read,
            "unsupported connection"
        );
        let current: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM connection_credentials c
                JOIN channel_grants g ON g.team_id=c.team_id AND g.plugin_id=c.provider
                    AND g.connection_revision=c.revision
                WHERE c.team_id=$1 AND c.provider=$2 AND c.revision=$3
                    AND g.generation=$4 AND g.channel=$5 AND g.scope_revision=$6
                    AND g.origin='legacy_v1' AND g.approved AND g.operation='read'
                    AND g.connection_id='shared' AND g.resource=$7)",
        )
        .bind(&app.config.team_id)
        .bind(&grant.plugin)
        .bind(grant.revision)
        .bind(app.config.generation)
        .bind(&w.channel)
        .bind(w.scope_revision)
        .bind(&grant.resource)
        .fetch_one(&app.db)
        .await?;
        ensure!(current, "connection changed");
        return Ok(());
    }
    if !app.tools.has_generic_tools(&grant.plugin) {
        return Ok(());
    }
    if let Some(scope) = broker::scoped::scope(&grant.plugin) {
        ensure!(scope.supports(grant), "unsupported grant");
        return crate::settings::check_revision(app, grant).await;
    }
    if broker::approvals()
        .get(&grant.plugin)
        .is_some_and(|a| !a.legacy_fields.is_empty())
    {
        ensure!(
            grant.connection == broker::SHARED && grant.operation == crate::Access::Read,
            "unsupported legacy grant"
        );
        let current: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM connection_credentials c
             JOIN channel_grants g ON g.team_id=c.team_id AND g.plugin_id=c.provider
             WHERE c.team_id=$1 AND c.provider=$2 AND c.revision=$3
               AND g.connection_revision=c.revision AND g.resource=$4
               AND g.origin='legacy_v1' AND g.generation=$5 AND g.channel=$6 AND g.approved)",
        )
        .bind(&app.config.team_id)
        .bind(&grant.plugin)
        .bind(grant.revision)
        .bind(&grant.resource)
        .bind(app.config.generation)
        .bind(&w.channel)
        .fetch_one(&app.db)
        .await?;
        ensure!(current, "connection changed");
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
    reads: Option<&broker::mcp::reads::Reads>,
    confirmed: Option<&str>,
) -> Result<Summary, Failure> {
    let grant = app.tools.verify_http(call, live, None)?;
    if settings::personal_oauth::handoff::requested(call) {
        return settings::personal_oauth::handoff::run(app, job, live, call, grant, commit).await;
    }
    if app.tools.workflow(call).is_some() {
        use broker::{graphql, manifest::Access};
        let scope = Scope {
            app: app.clone(),
            job: job.clone(),
            call: call.clone(),
            personal_grant: None,
        };
        let key = settings::load_secret(
            app,
            &call.plugin,
            Some(job.scope_revision),
            grant.operation == crate::Access::Write,
        )
        .await
        .map(zeroize::Zeroizing::new)
        .map_err(|error| super::connection_failure(&call.plugin, &error))?;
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
            confirmed,
            Some(&scope),
            #[cfg(test)]
            app.setup.endpoint.as_deref(),
        );
        #[cfg(test)]
        let request = async {
            if app.setup.endpoint.is_none() {
                let action = crate::tools::Action::Plugin(call.clone());
                return app.providers.query(key, live, &action, target).await;
            }
            request.await
        };
        let mut row = request
            .await
            .map_err(|e| plugin_failure(&e, Failure::App("plugin")))?;
        let live = super::plugin_scope(app, job, call).await?;
        app.tools
            .check_workflow(call, &live, &row.data, commit.is_some())?;
        if commit.is_some() || !call.writes {
            app.tools.flag_output_limit(call, &live, &mut row.data);
        }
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
    .scoped(&grant.resource)
    .guarded(Scope {
        app: app.clone(),
        job: job.clone(),
        call: call.clone(),
        personal_grant: None,
    });
    #[cfg(test)]
    let endpoint = if broker::scoped::scope(&call.plugin).is_some()
        || app
            .tools
            .registry
            .get(&call.plugin)
            .is_ok_and(|d| d.connection.is_some())
    {
        app.tools.endpoint.as_ref()
    } else {
        app.setup.endpoint.as_ref().or(app.broker_endpoint.as_ref())
    };
    #[cfg(test)]
    let broker = match endpoint {
        Some(url) => broker.with_rewrite(url),
        None => broker,
    };
    let failed = if call
        .capabilities
        .iter()
        .any(|c| broker::scoped::scope(&call.plugin).is_some_and(|s| s.fixed == *c))
    {
        Failure::Unavailable
    } else {
        Failure::App("plugin")
    };
    if app
        .tools
        .registry
        .get(&call.plugin)
        .map_err(|_| failed)?
        .connection
        .is_some()
    {
        if commit.is_some() || call.writes || principal.connection() != broker::SHARED {
            return Err(Failure::Revoked);
        }
        let key = crate::settings::run_secret(app, principal.plugin(), job.scope_revision)
            .await
            .map_err(|error| super::connection_failure(principal.plugin(), &error))?;
        let summary = broker
            .connected_read(
                principal.plugin(),
                &call.operation,
                call.args.clone(),
                &grant.resource,
                &key,
            )
            .await
            .map_err(|e| plugin_failure(&e, failed))?;
        let live = super::plugin_scope(app, job, call).await?;
        app.tools.verify_http(call, &live, Some(&summary.data))?;
        return Ok(summary);
    }
    if broker::scoped::scope(&call.plugin).is_some() {
        if commit.is_some() || call.writes || principal.connection() != broker::SHARED {
            return Err(Failure::Revoked);
        }
        let key = zeroize::Zeroizing::new(
            crate::settings::run_secret(app, &call.plugin, job.scope_revision)
                .await
                .map_err(|error| super::connection_failure(&call.plugin, &error))?,
        );
        let summary = broker
            .scoped_read(
                &call.plugin,
                &call.operation,
                call.args.clone(),
                Some(grant),
                &key,
            )
            .await
            .map_err(|e| plugin_failure(&e, failed))?;
        let live = super::plugin_scope(app, job, call).await?;
        app.tools.verify_http(call, &live, Some(&summary.data))?;
        return Ok(summary);
    }
    let broker = if broker::approvals()
        .get(&grant.plugin)
        .is_some_and(|a| !a.legacy_fields.is_empty())
    {
        let key = zeroize::Zeroizing::new(
            crate::settings::run_secret(app, &grant.plugin, job.scope_revision)
                .await
                .map_err(|error| super::connection_failure(&grant.plugin, &error))?,
        );
        broker.paired(&grant.plugin, &key).map_err(|_| failed)?
    } else {
        broker
    };
    let mut plan = broker
        .plan(&call.plugin, &call.operation, call.args.clone())
        .await
        .map_err(|_| failed)?;
    if plan.access() != access || !plan.covers(&grant.resource) {
        return Err(Failure::Revoked);
    }
    let personal = if plan.paws_issue() {
        match crate::paws_links::for_job(app, job, grant)
            .await
            .map_err(|_| failed)?
        {
            Some(grant) => Some(grant),
            None => {
                crate::paws_links::prompt(app, job, grant)
                    .await
                    .map_err(|_| failed)?;
                return if commit.is_none() {
                    Ok(Summary {
                        data: json!({"clarification":"I sent you a private Paws sign-in link. No issue was created."}),
                        link: String::new(),
                    })
                } else {
                    Err(Failure::Revoked)
                };
            }
        }
    } else {
        None
    };
    let direct = call.writes && reads.is_some();
    // A reviewed read stops being one the moment its approval is revoked.
    if direct
        && let Some(reads) = reads
        && let Some(id) = reads.reviewed_by(&call.plugin)
        && !settings::setup::review_current(app, id).await
    {
        reads.withdraw(&call.plugin);
    }
    let approval = if direct {
        if commit.is_some()
            || !reads.is_some_and(|r| r.matches(app, call, &plan, principal.connection()))
        {
            return Err(Failure::Revoked);
        }
        None
    } else if call.writes {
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
        let mut target = json!({"summary":summary, "digest":plan.digest(), "grant": grant});
        if let Some(p) = &personal {
            // A replacement link requires a new proposal or auto-approval;
            // the personal bearer never leaves host transport.
            target["paws_member_link"] = json!(p.id);
        }
        if plan.mcp_origin().is_some() {
            let params = &preview["body"]["params"];
            let name = params["name"]
                .as_str()
                .filter(|n| broker::mcp::tool_name(n))
                .ok_or(failed)?;
            target["remote"] = json!(name);
            if let Some(inner) = params["arguments"].get("tool_name") {
                target["inner"] = json!(
                    inner
                        .as_str()
                        .filter(|n| broker::mcp::tool_name(n))
                        .ok_or(failed)?
                );
            }
        }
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
    let digest = plan.digest().to_owned();
    let origin = plan.mcp_origin();
    let route = origin
        .as_ref()
        .and_then(|_| super::discovery::route(&call.tool, &plan.preview()["body"]));
    super::resume::attach(&mut plan, call, job).map_err(|_| Failure::Revoked)?;
    let (broker, personal_id) = match personal {
        Some(personal) => (
            broker
                .with_paws_grant(personal.token)
                .map_err(|_| failed)?
                .guarded(Scope {
                    app: app.clone(),
                    job: job.clone(),
                    call: call.clone(),
                    personal_grant: Some(personal.id),
                }),
            Some(personal.id),
        ),
        None => (broker, None),
    };
    let notice_receipt = if let (Some(id), Some((_, receipt))) = (personal_id, commit) {
        crate::paws_webhooks::reserve_origin(app, job, grant, receipt, id)
            .await
            .map_err(|_| failed)?
            .then_some(receipt)
    } else {
        None
    };
    let issue_id = Arc::new(std::sync::Mutex::new(None));
    let broker = if notice_receipt.is_some() {
        broker.observe_paws_issue(issue_id.clone())
    } else {
        broker
    };
    let mut data = match broker
        .execute_observed(
            plan,
            &principal,
            approval.as_ref(),
            reads.map(|r| (r, &app.config.mcp_reads)),
        )
        .await
    {
        Ok(data) => data,
        Err(e) => {
            if let Some(id) = personal_id
                && e.is::<broker::paws::UserGrantRejected>()
            {
                // Definite provider rejection. Do not retry the write or
                // delete a newly linked grant that replaced the old one.
                crate::paws_links::forget(app, &job.actor, id)
                    .await
                    .map_err(|_| failed)?;
                crate::paws_links::prompt(app, job, grant)
                    .await
                    .map_err(|_| failed)?;
                return Err(Failure::Revoked);
            }
            let Some(login) = e.downcast_ref::<broker::mcp::Login>() else {
                return Err(if call.writes && !direct {
                    e.downcast_ref::<Failure>().copied().unwrap_or(failed)
                } else {
                    plugin_failure(&e, failed)
                });
            };
            if !direct
                && login.1.is_some()
                && (!call.writes || login.1.as_ref().is_some_and(|c| c.state.is_some()))
                && job.mcp_ticket.is_none()
                && job.watch_parent.is_none()
            {
                super::resume::pause(app, job, call, origin.ok_or(failed)?, &digest, login)
                    .await
                    .map_err(|_| failed)?;
                return Err(Failure::Revoked);
            }
            for url in &login.0 {
                let live = super::plugin_scope(app, job, call).await?;
                app.tools.verify_http(call, &live, None)?;
                let text = format!(
                    "*{}* requested authorization for a shared connection. Check the destination before opening the link. Only continue if you intend to share access.\n*{}*\n<{}>\nAfter signing in, ask Hoot again. Hoot won’t retry automatically.",
                    call.plugin,
                    url.origin().ascii_serialization(),
                    url.as_str().replace('&', "&amp;")
                );
                app.slack
                    .ephemeral(&job.channel, &job.actor, Some(&job.root), &text)
                    .await
                    .map_err(|_| Failure::App("Slack"))?;
            }
            if call.writes && !direct {
                return Err(failed);
            }
            return Ok(Summary {
                data: json!({"clarification":"Additional authorization is required. Check your private Slack prompt, then ask again."}),
                link: String::new(),
            });
        }
    };
    let live = super::plugin_scope(app, job, call).await?;
    app.tools.verify_http(call, &live, Some(&data))?;
    let issue_id = issue_id.lock().ok().and_then(|id| *id);
    if let (Some(receipt), Some(issue_id)) = (notice_receipt, issue_id) {
        // The issue was already created; a failed binding must not be
        // reported as a failed write that could prompt a duplicate.
        if crate::paws_webhooks::bind_origin(app, receipt, issue_id)
            .await
            .is_err()
        {
            tracing::warn!(event = "paws.notice", reason = "origin_binding_failed");
        }
    }
    let link = paws_issue_link(call, &data, link);
    if origin.is_some() && data["isError"] != true && data["is_error"] != true {
        let catalog = reads.and_then(|r| r.take_metadata(&call.plugin));
        for (kind, value) in [("catalog", catalog), ("route", route.map(Value::String))] {
            if let Some(value) = value
                && super::discovery::remember(
                    app,
                    job,
                    &call.plugin,
                    principal.connection(),
                    kind,
                    &value,
                )
                .await
                .is_err()
            {
                tracing::warn!(event = "plugin.discovery", reason = "save_failed", kind);
            }
        }
    }
    app.tools.flag_output_limit(call, &live, &mut data);
    let data = if direct {
        let is_error = data["isError"] == true || data["is_error"] == true;
        tracing::info!(
            event = "tool.read_only",
            outcome = "executed",
            reason = if is_error { "provider_failed" } else { "ok" },
            chars = data.to_string().len()
        );
        json!({"status":"executed","truncated":data["truncated"]==true,"operation_failed":is_error,"tool":call.args["name"],"note":"This read already ran. Use this result now. Do not request approval or repeat it.","result":data})
    } else {
        data
    };
    Ok(Summary { data, link })
}
