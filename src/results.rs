//! Repository handoff between the disposable VM, the Slack worker and review.
//! Only host-verified results survive shutdown. A result never grants write access.
use crate::{
    App, Job,
    repositories::SeedProvider,
    sandbox::{
        seed::{self, Provider},
        tools::{Key, StopOutcome},
        verify::{Scope, Sealed},
    },
};
use anyhow::{Context, Result, ensure};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

/// Pinned with the Implementer's model at admission, before the job can queue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Source {
    pub parent: Uuid,
    pub target: seed::Target,
    pub revision: String,
}

impl Source {
    pub(crate) async fn pin(app: &App, job: &Job, args: &Value) -> Result<Self> {
        let provider = SeedProvider::new(app, job)
            .await
            .context("no repository connection")?;
        let name = args["repository"].as_str().context("missing repository")?;
        let target = provider.target(name, args["provider"].as_str()).await?;
        provider.check(&target).await?;
        let revision = match args.get("revision") {
            Some(value) => value.as_str().context("invalid revision")?.to_owned(),
            None => provider.head(&target).await?,
        };
        ensure!(seed::valid_revision(&revision), "invalid revision");
        provider.check(&target).await?;
        Ok(Self {
            parent: job.id,
            target,
            revision: revision.to_ascii_lowercase(),
        })
    }

    pub(crate) fn args(&self) -> Value {
        json!({"repository":self.target.repository,"provider":self.target.provider,"revision":self.revision})
    }

    /// Reuse the originating turn's immutable plugin pins and audience. The
    /// leased child authorizes reads, never a renewal of the parent's token.
    pub(crate) async fn origin(
        &self,
        app: &App,
        lease: &crate::implementer::jobs::Lease,
    ) -> Result<Box<Job>> {
        let mut job: Job = sqlx::query_as(
            "SELECT (jsonb_populate_record(r, jsonb_build_object('token',j.token,'stage','sent'))).*, j.deadline
             FROM queue_runs r JOIN implementer_jobs j USING(team_id,generation,channel,root,actor,scope_revision)
             WHERE r.id=$1 AND j.id=$2
               AND (j.origin=r.ts OR EXISTS(
                   SELECT 1 FROM github_pr_watches w
                   WHERE w.active_job_id=j.id AND w.origin_run_id=r.id AND w.status='fixing'
               ))
               AND j.state='working' AND j.token=$3
               AND j.lease_until>clock_timestamp()
               AND (r.expires_at>clock_timestamp() OR EXISTS(
                   SELECT 1 FROM github_pr_watches w
                   WHERE w.active_job_id=j.id AND w.origin_run_id=r.id AND w.status='fixing'
               ))"
        ).bind(self.parent).bind(lease.id).bind(lease.token).fetch_one(&app.db).await?;
        job.repository_job = Some(lease.id);
        check(app, &job, &self.target).await?;
        Ok(Box::new(job))
    }
}

pub(crate) async fn check(app: &App, job: &Job, target: &seed::Target) -> Result<()> {
    let provider = SeedProvider::new(app, job)
        .await
        .context("repository access unavailable")?;
    provider.check(target).await?;
    Ok(())
}

fn scope(job: &Job) -> Scope {
    Scope {
        team: job.team_id.clone(),
        channel: job.channel.clone(),
        root: job.root.clone(),
    }
}

fn validate(job: &Job, sealed: &Sealed) -> Result<()> {
    sealed.check(Utc::now(), &job.actor, &scope(job))?;
    ensure!(
        seed::valid_revision(&sealed.base)
            && sealed.job == sealed.binding.job
            && sealed.base == sealed.binding.commit
            && sealed.patch.base.commit == sealed.base
            && sealed.patch.base.manifest_digest == sealed.binding.manifest_digest
            && sealed.patch.digest()? == sealed.patch_digest
            && !sealed.patch.ops.is_empty(),
        "invalid verified result"
    );
    Ok(())
}

/// Called after a confirmed stop, never while a guest can still change the tree.
pub(crate) async fn save(app: &App, job: &Job, revision: i64, sealed: &Sealed) -> Result<()> {
    validate(job, sealed)?;
    ensure!(
        job.repository_job.unwrap_or(job.id) == sealed.job,
        "wrong job"
    );
    check(app, job, &sealed.binding.target).await?;
    let bytes = crate::visuals::seal(
        &app.config,
        sealed.id,
        &format!("sandbox_result:{}:{revision}", job.scope_revision),
        &serde_json::to_vec(sealed)?,
    )?;
    let mut tx = app.db.begin().await?;
    // A replacement invalidates the old review as well. On any error the
    // transaction leaves the previous result untouched.
    sqlx::query("DELETE FROM sandbox_results WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=$4 AND actor=$5")
        .bind(&job.team_id).bind(job.generation).bind(&job.channel).bind(&job.root).bind(&job.actor).execute(&mut *tx).await?;
    let saved = sqlx::query(
        "INSERT INTO sandbox_results(id,team_id,generation,channel,root,actor,scope_revision,
             sandbox_revision,run_id,implementer_id,key_id,sealed,expires_at)
         SELECT $1,r.team_id,r.generation,r.channel,r.root,r.actor,r.scope_revision,
             c.sandbox_revision,r.id,$2,$3,$4,$5 FROM queue_runs r
         JOIN channel_settings c USING(team_id,generation,channel,scope_revision)
         WHERE r.id=$6 AND c.sandbox AND c.sandbox_revision=$7 AND r.expires_at>clock_timestamp()
           AND (($2::uuid IS NULL AND r.stage='read' AND r.token=$8 AND r.lease_until>clock_timestamp()
              AND EXISTS(SELECT FROM sandbox_runs s WHERE s.run_id=r.id AND s.mode='repository'
                AND s.repository_target=$9 AND s.sandbox_revision=c.sandbox_revision))
             OR EXISTS (SELECT FROM implementer_jobs j WHERE j.id=$2 AND j.state='succeeded'
               AND j.model_pin->'repository'->>'parent'=r.id::text
               AND j.model_pin->'repository'->'target'=$9 AND j.model_pin->'repository'->>'revision'=$10
               AND j.sandbox_revision=c.sandbox_revision))"
    ).bind(sealed.id).bind(job.repository_job).bind(&app.config.key_id).bind(bytes)
        .bind(sealed.expires).bind(job.id).bind(revision).bind(job.token)
        .bind(sqlx::types::Json(&sealed.binding.target)).bind(&sealed.base).execute(&mut *tx).await?;
    ensure!(saved.rows_affected() == 1, "sandbox result expired");
    tx.commit().await?;
    Ok(())
}

/// Only the requester in the same thread and still under the same grants.
pub(crate) async fn load(app: &App, job: &Job, id: Uuid) -> Result<Sealed> {
    ensure!(!job.unattended(), "interactive only");
    let (key, data, source, revision): (String, Vec<u8>, Uuid, i64) = sqlx::query_as(
        "SELECT s.key_id,s.sealed,coalesce(s.implementer_id,s.run_id),s.sandbox_revision FROM sandbox_results s
         JOIN channel_settings c USING(team_id,generation,channel,scope_revision,sandbox_revision)
         JOIN queue_runs r ON r.id=s.run_id
         WHERE s.id=$1 AND s.team_id=$2 AND s.generation=$3 AND s.channel=$4 AND s.root=$5
           AND s.actor=$6 AND s.scope_revision=$7 AND s.expires_at>clock_timestamp() AND c.sandbox
           AND NOT EXISTS(SELECT FROM sandbox_runs current_run WHERE current_run.run_id=$8
             AND (current_run.mode='scratch' OR current_run.run_id<>s.run_id))
           AND (r.stage='sent' OR r.id=$8 OR (s.implementer_id IS NOT NULL AND r.stage IN ('send','reconcile')))
           AND (s.implementer_id IS NULL OR EXISTS (SELECT FROM implementer_jobs j
             WHERE j.id=s.implementer_id AND j.state='succeeded'))"
    ).bind(id).bind(&job.team_id).bind(job.generation).bind(&job.channel).bind(&job.root)
        .bind(&job.actor).bind(job.scope_revision).bind(job.id).fetch_one(&app.db).await?;
    let bytes = crate::visuals::open(
        &app.config,
        &key,
        id,
        &format!("sandbox_result:{}:{revision}", job.scope_revision),
        &data,
    )?;
    let sealed: Sealed = serde_json::from_slice(&bytes)?;
    ensure!(sealed.id == id && sealed.job == source, "wrong result");
    validate(job, &sealed)?;
    check(app, job, &sealed.binding.target).await?;
    Ok(sealed)
}

pub(crate) async fn latest(app: &App, job: &Job) -> Option<Uuid> {
    sqlx::query_scalar("SELECT id FROM sandbox_results WHERE team_id=$1 AND generation=$2
        AND channel=$3 AND root=$4 AND actor=$5 AND scope_revision=$6 AND expires_at>clock_timestamp()")
        .bind(&job.team_id).bind(job.generation).bind(&job.channel).bind(&job.root).bind(&job.actor)
        .bind(job.scope_revision).fetch_optional(&app.db).await.ok().flatten()
}

pub(crate) fn summary(sealed: &Sealed) -> Value {
    json!({"status":"verified","result":sealed.id,"job":sealed.job,"repository":sealed.binding.target.repository,
        "base":sealed.base,"changed":sealed.changed,"expires":sealed.expires,
        "note":"Patch verified against its base. This does not certify tests or authorize publication."})
}

pub(crate) fn notice(sealed: &Sealed) -> String {
    format!(
        "Verified {} changed file(s) in {} at {}. Review reference `{}` expires in 30 minutes. No branch or PR was created.",
        sealed.changed.len(),
        sealed.binding.target.repository,
        &sealed.base[..12],
        sealed.id
    )
}

/// Verify before teardown. Make the ID usable only after teardown and a
/// successful scope check. Ordinary scratch sessions are left alone.
pub(crate) async fn finish_chat(app: &App, job: &Job) -> Option<Result<Sealed, &'static str>> {
    let key = Key::of(job);
    let open = app.sandboxes.sandbox(key).await.ok()?;
    open.binding.as_ref()?;
    let result = app.sandboxes.seal(key).await;
    if result.as_ref().err() == Some(&"patch_too_large") {
        return Some(Err("patch_too_large"));
    }
    if !matches!(
        app.sandboxes.stop(key).await,
        StopOutcome::Stopped | StopOutcome::AlreadyStopped
    ) {
        return Some(Err("stop_failed"));
    }
    let sealed = match result {
        Ok(s) => s,
        Err(e) => return Some(Err(e)),
    };
    let Ok(revision) =
        sqlx::query_scalar("SELECT sandbox_revision FROM sandbox_runs WHERE run_id=$1")
            .bind(job.id)
            .fetch_one(&app.db)
            .await
    else {
        return Some(Err("result_unavailable"));
    };
    Some(
        save(app, job, revision, &sealed)
            .await
            .map(|_| sealed)
            .map_err(|_| "result_unavailable"),
    )
}
