//! Every request path uses the same policy. The initial policy has one shared
//! audience. The source and Slack destination always come from trusted state.
//! Plugin access comes only from live channel grants, never from a provider
//! name, and a run may use only grants it was admitted with.
use crate::{Access, App, Event, Grant, Job, Workspace};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Operation {
    Activate,
    Admit,
    History,
    Discover,
    /// Read through a plugin connection named by [`Request::plugin`].
    PluginRead,
    /// Write through a plugin connection. Needs its own write grant.
    PluginWrite,
    SlackRead,
    Upload,
    Configure,
    ModelInput,
    Deliver,
}

impl Operation {
    /// The grant operation a plugin call needs. `None` for host operations.
    pub fn access(self) -> Option<Access> {
        match self {
            Self::PluginRead => Some(Access::Read),
            Self::PluginWrite => Some(Access::Write),
            _ => None,
        }
    }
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
    /// The plugin of a [`Operation::PluginRead`] or [`Operation::PluginWrite`].
    pub plugin: &'a str,
    /// The approved grants the run was admitted with. `None` is a run with
    /// no snapshot, which only activation may have.
    pub pinned: Option<&'a [Grant]>,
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
        } else if activation {
            // Settings verify the selected sources before activation, and
            // the new scope's grants only exist once it commits.
            None
        } else {
            grants(w, r)
        };
        Decision {
            allowed: deny.is_none(),
            reason: deny.unwrap_or("shared_channel"),
            revision: w.scope_revision,
        }
    }
}

/// A channel needs at least one approved grant. Every grant a run was
/// admitted with must still be live and identical, so revocation, a changed
/// resource or a rotated credential stops the run. A plugin call also needs
/// the live grant for its operation to be one the run was admitted with, so
/// nothing approved later widens an older run.
fn grants(w: &Workspace, r: &Request<'_>) -> Option<&'static str> {
    let Some(pinned) = r.pinned else {
        return Some("stale_scope");
    };
    if w.approved().next().is_none() || !pinned.iter().all(|p| w.approved().any(|g| g == p)) {
        return Some("target");
    }
    let access = r.operation.access()?;
    match w.grant(r.plugin, access) {
        Some(live) if !r.plugin.is_empty() && pinned.contains(live) => None,
        _ => Some("target"),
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
            plugin: "",
            pinned: None,
            audience: Audience::SharedChannel,
            scope_revision: w.scope_revision,
        }
    }

    /// `snapshot` holds the approved grants the new run will keep.
    pub fn admission(w: &'a Workspace, e: &'a Event, id: Uuid, snapshot: &'a [Grant]) -> Self {
        Self {
            team_id: &e.team_id,
            root: &e.root,
            run_id: Some(id),
            operation: Operation::Admit,
            pinned: Some(snapshot),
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
            plugin: "",
            pinned: job.grants.as_ref().map(|g| g.0.as_slice()),
            audience: Audience::SharedChannel,
            scope_revision: job.scope_revision,
        }
    }

    /// A read or write through `plugin` for a claimed run.
    pub fn plugin(job: &'a Job, plugin: &'a str, access: Access) -> Self {
        Self {
            plugin,
            ..Self::job(
                job,
                match access {
                    Access::Read => Operation::PluginRead,
                    Access::Write => Operation::PluginWrite,
                },
            )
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
    let grant = request
        .operation
        .access()
        .and_then(|access| w.grant(request.plugin, access));
    sqlx::query(
        "INSERT INTO audit_log(team_id,actor,action,run_id,scope_revision,operation,reason,
            plugin_id,connection_id,grant_revision)
        VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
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
    .bind((!request.plugin.is_empty()).then_some(request.plugin))
    .bind(grant.map(|g| &g.connection))
    .bind(grant.map(|g| g.revision))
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

#[cfg(test)]
mod tests;
