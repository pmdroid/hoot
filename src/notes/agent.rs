//! A change to a channel's MEMORY.md that a person asked Hoot for in Slack.
//! It is saved at once, but only from that person's own run and only while
//! the document is still at the revision the model read.
use super::{
    Author, Change, Document, Error, Result, Scope, Source, can_write_job, changed, lock_channel,
    lock_workspace,
};
use crate::{App, Job, Operation};
use sqlx::PgConnection;

pub(crate) enum Saved {
    /// `forgot` says that the history of the channel's threads is gone too.
    Changed { document: Document, forgot: bool },
    /// The document already reads this way.
    Unchanged,
}

async fn permitted(app: &App, job: &Job) -> Result<Scope> {
    if job.scheduled
        || job.watch_parent.is_some()
        || job.mcp_ticket.is_some()
        || job.team_id != app.config.team_id
        || job.generation != app.config.generation
    {
        return Err(Error::Denied);
    }
    let scope = Scope::channel(app, &job.channel)?;
    crate::policy::verify_audience(app, job)
        .await
        .map_err(|_| Error::Denied)?;
    let live = crate::queue::live_workspace(app, job)
        .await
        .map_err(|_| Error::Denied)?;
    let request = crate::policy::Request::job(job, Operation::Configure);
    if !crate::policy::allow(app, &live, &request, &app.db)
        .await
        .map_err(|_| Error::Denied)?
    {
        return Err(Error::Denied);
    }
    Ok(scope)
}

/// The run still holds its lease for this person, channel and scope.
async fn lock_run(app: &App, db: &mut PgConnection, job: &Job) -> Result<()> {
    lock_workspace(app, db).await?;
    lock_channel(app, db, &job.channel, job.scope_revision).await?;
    sqlx::query("SELECT 1 FROM queue_runs WHERE id=$1 AND token=$2 AND stage='read' AND admitted
        AND NOT project_reply AND lease_until>clock_timestamp() AND expires_at>clock_timestamp() AND actor=$3 AND channel=$4
        AND team_id=$5 AND generation=$6 AND scope_revision=$7 FOR SHARE")
        .bind(job.id).bind(job.token).bind(&job.actor).bind(&job.channel).bind(&job.team_id)
        .bind(job.generation).bind(job.scope_revision).fetch_optional(db).await?.ok_or(Error::Denied)?;
    Ok(())
}

/// Save a change the model made for the person who started this run. When
/// something is to be forgotten, or the document is cleared, the history of
/// the channel's threads goes with it: an old answer could repeat it.
pub(crate) async fn save(
    app: &App,
    job: &Job,
    revision: i64,
    change: Change<'_>,
    forget: bool,
) -> Result<(Scope, Saved)> {
    if !can_write_job(job) {
        return Err(Error::Denied);
    }
    let scope = permitted(app, job).await?;
    let mut tx = app.db.begin().await?;
    lock_run(app, &mut tx, job).await?;
    let current = scope.read(app, &mut tx).await?;
    if current.revision != revision {
        return Err(Error::Conflict);
    }
    let author = Author {
        actor: &job.actor,
        source: Source::Slack,
        kind: change.kind(),
    };
    let markdown = changed(&current.markdown, change)?;
    if markdown == current.markdown {
        return Ok((scope, Saved::Unchanged));
    }
    let forgot = forget || markdown.trim().is_empty();
    let document = scope
        .change_by(
            app,
            &mut tx,
            revision,
            Change::Replace(&markdown),
            Some(author),
        )
        .await?;
    if forgot {
        crate::queue::history::forget_channel(app, &mut tx, &job.channel)
            .await
            .map_err(|_| Error::Storage)?;
        // Runs that read the old history stop. This one did the forgetting,
        // so it still answers, and its thread stays open.
        sqlx::query(
            "WITH thread AS (
                UPDATE queue_threads SET active_until=clock_timestamp()+interval '30 minutes'
                WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=$4 AND scope_revision=$5
                RETURNING evidence_epoch)
             UPDATE queue_runs r SET evidence_epoch=t.evidence_epoch FROM thread t
             WHERE r.id=$6 AND r.token=$7 AND r.evidence_epoch IS NOT NULL",
        )
        .bind(&job.team_id)
        .bind(job.generation)
        .bind(&job.channel)
        .bind(&job.root)
        .bind(job.scope_revision)
        .bind(job.id)
        .bind(job.token)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok((scope, Saved::Changed { document, forgot }))
}
