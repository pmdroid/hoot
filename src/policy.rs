//! Every request path uses the same policy. The initial policy has one shared
//! audience. The source and Slack destination always come from trusted state.
use crate::{App, Event, Job, Workspace};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Operation {
    Activate,
    Admit,
    History,
    Discover,
    SentryRead,
    LinearRead,
    LinearWrite,
    SlackRead,
    Upload,
    Configure,
    DatadogRead,
    GithubRead,
    ModelInput,
    Deliver,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Audience {
    SharedChannel,
}

pub struct Request<'a> {
    pub team_id: &'a str,
    pub generation: i64,
    pub channel: &'a str,
    pub actor: &'a str,
    pub root: &'a str,
    pub run_id: Option<Uuid>,
    pub operation: Operation,
    pub connection: &'static str,
    pub org: &'a str,
    pub project: &'a str,
    pub project_id: &'a str,
    pub environment: &'a str,
    pub audience: Audience,
    pub scope_revision: i64,
}
#[derive(Clone, Copy)]
pub struct Decision {
    pub allowed: bool,
    pub reason: &'static str,
    pub revision: i64,
}
pub trait AccessPolicy: Send + Sync {
    fn decide(&self, current: &Workspace, request: &Request<'_>) -> Decision;
}
pub struct TeamPolicy;
impl AccessPolicy for TeamPolicy {
    fn decide(&self, w: &Workspace, r: &Request<'_>) -> Decision {
        let activation = r.operation == Operation::Activate;
        let deny = if !activation && !w.active {
            Some("paused")
        } else if r.team_id != w.team_id
            || r.generation != w.generation
            || r.scope_revision != w.scope_revision
        {
            Some("stale_scope")
        } else if (!activation && r.channel != w.channel)
            || !r.channel.starts_with('C')
            || r.actor.is_empty()
            || (!activation && r.root.is_empty())
            || r.audience != Audience::SharedChannel
        {
            Some("audience")
        } else if matches!(
            r.operation,
            Operation::LinearRead
                | Operation::LinearWrite
                | Operation::DatadogRead
                | Operation::GithubRead
        ) {
            let (name, id) = if r.operation == Operation::GithubRead {
                ("github", &w.github_owner)
            } else if r.operation != Operation::DatadogRead {
                ("linear", &w.linear_scope)
            } else {
                ("datadog", &w.datadog_site)
            };
            ((r.operation == Operation::LinearWrite && !w.linear_writes)
                || r.connection != name
                || id.is_empty()
                || r.project_id != id)
                .then_some("target")
        } else if w.project_id.is_empty() {
            (r.operation == Operation::SentryRead
                || !r.project_id.is_empty()
                || (w.linear_scope.is_empty()
                    && w.datadog_site.is_empty()
                    && w.github_owner.is_empty()))
            .then_some("target")
        } else if r.connection != "sentry"
            || r.org != w.org
            || r.project != w.project
            || r.project_id != w.project_id
            || r.environment != w.environment
            || [r.org, r.project, r.project_id, r.environment]
                .iter()
                .any(|v| v.is_empty())
        {
            Some("target")
        } else {
            None
        };
        Decision {
            allowed: deny.is_none(),
            reason: deny.unwrap_or("shared_channel"),
            revision: w.scope_revision,
        }
    }
}

impl<'a> Request<'a> {
    pub fn activation(w: &'a Workspace, actor: &'a str, channel: &'a str) -> Self {
        Self {
            team_id: &w.team_id,
            generation: w.generation,
            channel,
            actor,
            root: "",
            run_id: None,
            operation: Operation::Activate,
            connection: "sentry",
            audience: Audience::SharedChannel,
            org: &w.org,
            project: &w.project,
            project_id: &w.project_id,
            environment: &w.environment,
            scope_revision: w.scope_revision,
        }
    }

    pub fn admission(w: &'a Workspace, e: &'a Event, id: Uuid) -> Self {
        Self {
            team_id: &e.team_id,
            root: &e.root,
            run_id: Some(id),
            operation: Operation::Admit,
            ..Self::activation(w, &e.actor, &e.channel)
        }
    }

    pub fn job(job: &'a Job, operation: Operation) -> Self {
        Self {
            team_id: &job.team_id,
            generation: job.generation,
            channel: &job.channel,
            actor: &job.actor,
            root: &job.root,
            run_id: Some(job.id),
            operation,
            connection: "sentry",
            audience: Audience::SharedChannel,
            org: &job.org,
            project: &job.project,
            project_id: &job.project_id,
            environment: &job.environment,
            scope_revision: job.scope_revision,
        }
    }
}

// Share the caller's transaction for inbox admission. For workers persist the
// decision independently of the network call so no lock is held across I/O.
pub(crate) async fn allow<'db>(
    app: &App,
    w: &Workspace,
    request: &Request<'_>,
    db: impl sqlx::PgExecutor<'db>,
) -> Result<bool, sqlx::Error> {
    if app.config.team_id != w.team_id
        || app.config.generation != w.generation
        || request.actor == app.config.bot_user_id
    {
        return Ok(false);
    }
    let decision = app.policy.decide(w, request);
    let fresh = decision.revision == request.scope_revision;
    let allowed = decision.allowed && fresh;
    sqlx::query(
        "INSERT INTO audit_log(team_id,actor,action,run_id,scope_revision,operation,reason)
        VALUES ($1,$2,$3,$4,$5,$6,$7)",
    )
    .bind(&w.team_id)
    .bind(request.actor)
    .bind(if allowed {
        "access.allow"
    } else {
        "access.deny"
    })
    .bind(request.run_id)
    .bind(request.scope_revision)
    .bind(format!("{:?}", request.operation))
    .bind(if fresh {
        decision.reason
    } else {
        "stale_scope"
    })
    .execute(db)
    .await?;
    Ok(allowed)
}

/// Verify the actor, bot and current channel before opening the follow-up
/// window, then verify again at every provider and delivery boundary.
pub(crate) async fn verify_audience(app: &App, job: &Job) -> anyhow::Result<()> {
    let (actor, channel) = tokio::try_join!(
        app.slack.member(&job.actor),
        app.slack.channel(&job.channel, Some(&job.actor))
    )?;
    anyhow::ensure!(
        actor.eligible
            && actor.team_id == job.team_id
            && actor.id == job.actor
            && channel.id == job.channel,
        "unverified audience"
    );
    Ok(())
}
