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

impl Scope {
    fn new(app: &App, job: &Job, call: &Invocation, personal_grant: Option<uuid::Uuid>) -> Self {
        Self {
            app: app.clone(),
            job: job.clone(),
            call: call.clone(),
            personal_grant,
        }
    }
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

/// The engine that answers a plugin call. Every call takes one path through
/// [`run`]: verify the grant, pick the engine once, let it execute behind the
/// [`Scope`] guard, then [`recheck`] the live scope against what came back.
/// The engines differ only in where the credential comes from, what may be
/// committed and how a write is confirmed.
#[derive(Clone, Copy)]
enum Engine {
    /// The staging hand-off of a personal write. It confirms its own proposal.
    Handoff,
    /// A workflow the plugin drives with the workspace credential. The plugin
    /// renders the proposal of a write and the host checks it.
    Workflow,
    /// A call the broker runs from the declaration. `None` when there is no
    /// declaration: refused once the principal is known.
    Brokered(Option<Brokered>),
}

#[derive(Clone, Copy)]
enum Brokered {
    /// A read with one sealed workspace key.
    Keyed(Keyed),
    /// A planned request. A write runs only against a confirmation the host
    /// rendered from the plan and bound to its digest.
    Planned,
}

#[derive(Clone, Copy)]
enum Keyed {
    /// One connection per granted resource.
    Connection,
    /// One key with a fixed, reviewed scope.
    Scoped,
}

impl Engine {
    fn select(app: &App, call: &Invocation) -> Self {
        if settings::personal_oauth::handoff::requested(call) {
            return Self::Handoff;
        }
        if app.tools.workflow(call).is_some() {
            return Self::Workflow;
        }
        Self::Brokered(match app.tools.registry.get(&call.plugin) {
            Err(_) => None,
            Ok(declaration) if declaration.connection.is_some() => {
                Some(Brokered::Keyed(Keyed::Connection))
            }
            Ok(_) if broker::scoped::scope(&call.plugin).is_some() => {
                Some(Brokered::Keyed(Keyed::Scoped))
            }
            Ok(_) => Some(Brokered::Planned),
        })
    }
}

/// One verified call, as every engine receives it.
#[derive(Clone, Copy)]
struct Request<'a> {
    app: &'a App,
    job: &'a Job,
    live: &'a Workspace,
    call: &'a Invocation,
    grant: &'a Grant,
    commit: Option<(&'a Value, uuid::Uuid)>,
    reads: Option<&'a broker::mcp::reads::Reads>,
    /// The write as the person confirmed it, for the plugin's own check.
    confirmed: Option<&'a str>,
}

/// How a result is checked against the live scope.
enum Check {
    /// A workflow result: a proposal, or a committed write.
    Workflow { committed: bool },
    /// A brokered result.
    Http,
}

/// Access may be revoked while the provider answers, so every engine reads
/// the live scope again after it ran and checks its result against it.
async fn recheck(
    app: &App,
    job: &Job,
    call: &Invocation,
    data: &Value,
    check: Check,
) -> Result<Workspace, Failure> {
    let live = super::plugin_scope(app, job, call).await?;
    match check {
        Check::Workflow { committed } => {
            app.tools.check_workflow(call, &live, data, committed)?;
        }
        Check::Http => {
            app.tools.verify_http(call, &live, Some(data))?;
        }
    }
    Ok(live)
}

type Engined<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<Summary, Failure>> + Send + 'a>>;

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
    let request = Request {
        app,
        job,
        live,
        call,
        grant,
        commit,
        reads,
        confirmed,
    };
    // Each engine's future is boxed behind one type, so the worker's own
    // future does not nest every engine's state machine. Its Send check
    // would otherwise exceed the compiler's type depth limit.
    let engine: Engined<'_> = match Engine::select(app, call) {
        Engine::Handoff => Box::pin(settings::personal_oauth::handoff::run(
            app, job, live, call, grant, commit,
        )),
        Engine::Workflow => Box::pin(workflow(request)),
        Engine::Brokered(kind) => Box::pin(brokered(request, kind)),
    };
    engine.await
}

async fn workflow(request: Request<'_>) -> Result<Summary, Failure> {
    use broker::{graphql, manifest::Access};
    let Request {
        app,
        job,
        // Only the test double of the provider reads the workspace here.
        live: _live,
        call,
        grant,
        commit,
        confirmed,
        ..
    } = request;
    let scope = Scope::new(app, job, call, None);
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
        &app.egress,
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
            return app.providers.query(key, _live, &action, target).await;
        }
        request.await
    };
    let mut row = request
        .await
        .map_err(|e| plugin_failure(&e, Failure::App("plugin")))?;
    let committed = commit.is_some();
    let live = recheck(app, job, call, &row.data, Check::Workflow { committed }).await?;
    if commit.is_some() || !call.writes {
        app.tools.flag_output_limit(call, &live, &mut row.data);
    }
    Ok(row)
}

async fn brokered(request: Request<'_>, kind: Option<Brokered>) -> Result<Summary, Failure> {
    let Request {
        app,
        job,
        live,
        call,
        grant,
        ..
    } = request;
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
            app.egress.clone(),
        )
    }
    .scoped(&grant.resource)
    .guarded(Scope::new(app, job, call, None));
    #[cfg(test)]
    let endpoint = if matches!(kind, Some(Brokered::Keyed(_))) {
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
    match kind.ok_or(failed)? {
        Brokered::Keyed(kind) => keyed(request, &principal, &broker, failed, kind).await,
        Brokered::Planned => planned(request, access, principal, broker, failed).await,
    }
}

/// These engines only read, and only through the shared connection.
async fn keyed(
    request: Request<'_>,
    principal: &Principal,
    broker: &Broker,
    failed: Failure,
    kind: Keyed,
) -> Result<Summary, Failure> {
    let Request {
        app,
        job,
        call,
        grant,
        commit,
        ..
    } = request;
    if commit.is_some() || call.writes || principal.connection() != broker::SHARED {
        return Err(Failure::Revoked);
    }
    let key = crate::settings::run_secret(app, &call.plugin, job.scope_revision)
        .await
        .map_err(|error| super::connection_failure(&call.plugin, &error))?;
    let read = match kind {
        Keyed::Connection => {
            broker
                .connected_read(
                    &call.plugin,
                    &call.operation,
                    call.args.clone(),
                    &grant.resource,
                    &key,
                )
                .await
        }
        Keyed::Scoped => {
            broker
                .scoped_read(
                    &call.plugin,
                    &call.operation,
                    call.args.clone(),
                    Some(grant),
                    &key,
                )
                .await
        }
    };
    let summary = read.map_err(|e| plugin_failure(&e, failed))?;
    recheck(app, job, call, &summary.data, Check::Http).await?;
    Ok(summary)
}

/// What stands between a plan and its execution.
enum Gate {
    /// A write that is not confirmed yet: show this proposal and stop.
    Propose(Value),
    /// Run it, with the confirmation a write needs.
    Run(Option<Confirmation>),
}

/// The one confirmation rule of the planned engine. The host renders the
/// proposal from the plan and binds it to the plan's digest. A write runs
/// only when the confirmed proposal equals the one rendered now. A read that
/// MCP read-only mode already matched runs without one, and nothing else may
/// carry a commit.
fn gate(
    request: Request<'_>,
    plan: &broker::Planned,
    principal: &Principal,
    personal: Option<&crate::paws_links::PersonalGrant>,
    failed: Failure,
) -> Result<Gate, Failure> {
    let Request {
        app,
        call,
        grant,
        commit,
        reads,
        ..
    } = request;
    let direct = call.writes && reads.is_some();
    if direct {
        if commit.is_some()
            || !reads.is_some_and(|r| r.matches(app, call, plan, principal.connection()))
        {
            return Err(Failure::Revoked);
        }
        return Ok(Gate::Run(None));
    }
    if !call.writes {
        if commit.is_some() {
            return Err(Failure::Revoked);
        }
        return Ok(Gate::Run(None));
    }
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
    if let Some(p) = personal {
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
        return Ok(Gate::Propose(target));
    };
    if confirmed != &target {
        return Err(Failure::Revoked);
    }
    Ok(Gate::Run(Some(Confirmation::approved(
        receipt.to_string(),
        plan.digest(),
    ))))
}

async fn planned(
    request: Request<'_>,
    access: broker::manifest::Access,
    principal: Principal,
    broker: Broker,
    failed: Failure,
) -> Result<Summary, Failure> {
    let Request {
        app,
        job,
        call,
        grant,
        commit,
        reads,
        ..
    } = request;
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
    let approval = match gate(request, &plan, &principal, personal.as_ref(), failed)? {
        Gate::Propose(target) => {
            return Ok(Summary {
                data: target,
                link: String::new(),
            });
        }
        Gate::Run(approval) => approval,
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
                .guarded(Scope::new(app, job, call, Some(personal.id))),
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
    let live = recheck(app, job, call, &data, Check::Http).await?;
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
