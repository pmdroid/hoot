//! Host-owned scope resolution. Callers pass verified Slack context; model
//! arguments never select an audience. Unknown origins fail closed.
use super::*;
use crate::{Event, Job};
use sqlx::PgConnection;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(crate) enum Origin {
    Channel,
    DirectMessage,
    Workspace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Read,
    Write,
    PublishWorkspace,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Capability {
    pub team_id: String,
    pub generation: i64,
    pub actor: String,
    pub channel: Option<String>,
    pub scope: Scope,
    pub origin: Origin,
    read: bool,
    write: bool,
}

fn valid_actor(app: &App, actor: &str) -> Result<()> {
    if !crate::slack::valid_id(actor, "UW") || actor == app.config.bot_user_id {
        return Err(Error::Denied);
    }
    Ok(())
}

async fn verified_member(app: &App, actor: &str) -> Result<()> {
    valid_actor(app, actor)?;
    let member = app.slack.member(actor).await.map_err(|_| Error::Denied)?;
    if !member.eligible || member.id != actor || member.team_id != app.config.team_id {
        return Err(Error::Denied);
    }
    Ok(())
}

pub(crate) async fn admin(app: &App, actor: &str, db: &mut PgConnection) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM dashboard_owner WHERE team_id=$1 AND actor=$2
         UNION ALL SELECT 1 FROM dashboard_admin WHERE team_id=$1 AND actor=$2)",
    )
    .bind(&app.config.team_id)
    .bind(actor)
    .fetch_one(db)
    .await?)
}

impl Capability {
    pub(crate) fn channel(
        app: &App,
        actor: &str,
        channel: &str,
        revision: i64,
        read_only: bool,
    ) -> Result<Self> {
        if !crate::slack::valid_id(channel, "C") || revision <= 0 {
            return Err(Error::Denied);
        }
        valid_actor(app, actor)?;
        Ok(Self {
            team_id: app.config.team_id.clone(),
            generation: app.config.generation,
            actor: actor.into(),
            channel: Some(channel.into()),
            scope: Scope::Channel {
                channel: channel.into(),
                revision,
            },
            origin: Origin::Channel,
            read: true,
            write: !read_only,
        })
    }

    pub(crate) fn job(app: &App, job: &Job) -> Result<Self> {
        if job.team_id != app.config.team_id || job.generation != app.config.generation {
            return Err(Error::Denied);
        }
        let read_only = job.scheduled || job.watch_parent.is_some();
        Self::channel(app, &job.actor, &job.channel, job.scope_revision, read_only)
    }

    pub(crate) async fn event(app: &App, event: &Event) -> Result<Self> {
        if event.team_id != app.config.team_id {
            return Err(Error::Denied);
        }
        valid_actor(app, &event.actor)?;
        if crate::slack::valid_id(&event.channel, "D") {
            return Ok(Self {
                team_id: app.config.team_id.clone(),
                generation: app.config.generation,
                actor: event.actor.clone(),
                channel: Some(event.channel.clone()),
                scope: Scope::Personal {
                    sender: event.actor.clone(),
                    account: event.channel.clone(),
                },
                origin: Origin::DirectMessage,
                read: true,
                write: true,
            });
        }
        if !crate::slack::valid_id(&event.channel, "C") {
            return Err(Error::Denied);
        }
        let revision: Option<i64> = sqlx::query_scalar(
            "SELECT scope_revision FROM channel_settings
             WHERE team_id=$1 AND generation=$2 AND channel=$3 AND active",
        )
        .bind(&event.team_id)
        .bind(app.config.generation)
        .bind(&event.channel)
        .fetch_optional(&app.db)
        .await?;
        let revision = revision.ok_or(Error::Denied)?;
        Self::channel(app, &event.actor, &event.channel, revision, false)
    }

    pub(crate) async fn workspace_reader(app: &App, actor: &str) -> Result<Self> {
        verified_member(app, actor).await?;
        Ok(Self {
            team_id: app.config.team_id.clone(),
            generation: app.config.generation,
            actor: actor.into(),
            channel: None,
            scope: Scope::Workspace,
            origin: Origin::Workspace,
            read: true,
            write: false,
        })
    }

    pub(crate) async fn workspace_publisher(app: &App, actor: &str) -> Result<Self> {
        verified_member(app, actor).await?;
        let enabled: Option<bool> = sqlx::query_scalar(
            "SELECT workspace_memory FROM workspace WHERE team_id=$1 AND generation=$2",
        )
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .fetch_optional(&app.db)
        .await?;
        if enabled != Some(true) {
            return Err(Error::Denied);
        }
        let mut db = app.db.acquire().await?;
        if !admin(app, actor, &mut db).await? {
            return Err(Error::Denied);
        }
        Ok(Self {
            team_id: app.config.team_id.clone(),
            generation: app.config.generation,
            actor: actor.into(),
            channel: None,
            scope: Scope::Workspace,
            origin: Origin::Workspace,
            read: true,
            write: true,
        })
    }

    pub(crate) fn audience<'a>(&'a self, pinned: Option<&'a [Grant]>) -> Audience<'a> {
        Audience {
            scope: &self.scope,
            actor: &self.actor,
            pinned,
        }
    }

    pub(crate) fn allows(&self, action: Action) -> bool {
        match action {
            Action::Read => self.read,
            Action::Write => self.write,
            Action::PublishWorkspace => self.write && self.origin == Origin::Workspace,
        }
    }

    pub(crate) fn authorize(&self, action: Action) -> Result<()> {
        self.allows(action).then_some(()).ok_or(Error::Denied)
    }

    pub(crate) fn cache_key(&self, config: &Config) -> Result<Vec<u8>> {
        crypto::tag(
            config,
            (
                "audience-cache",
                &self.team_id,
                self.generation,
                self.origin,
                &self.scope,
                &self.actor,
            ),
        )
    }
}

pub(crate) async fn set_workspace_memory(app: &App, actor: &str, enabled: bool) -> Result<()> {
    verified_member(app, actor).await?;
    let mut tx = app.db.begin().await?;
    if !admin(app, actor, &mut tx).await? {
        return Err(Error::Denied);
    }
    let changed = sqlx::query(
        "UPDATE workspace SET workspace_memory=$3
         WHERE team_id=$1 AND generation=$2",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(enabled)
    .execute(&mut *tx)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(Error::Denied);
    }
    tx.commit().await?;
    Ok(())
}
