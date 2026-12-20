use super::*;
use crate::{EditDelivery, Operation, actions::Outcome, worker};
use sqlx::types::Json;

fn verification_error(error: anyhow::Error, reason: &'static str) -> EditDelivery {
    match error.downcast_ref::<crate::providers::retry::Temporary>() {
        Some(temp) => EditDelivery::RetryAfter(temp.0.as_secs().min(86400) as u32),
        None => EditDelivery::Rejected(reason),
    }
}

/// Version one is only dispatched inline by the consuming read lease. Never
/// retry progress: a terminal outcome supersedes it, even after a timeout.
pub(crate) async fn update(app: &App, job: &Job) -> Result<EditDelivery> {
    use EditDelivery::*;
    let progress = job.stage == Stage::Read;
    let version: i16 = if progress { 1 } else { 2 };
    if let Err(e) = app.slack.verify().await {
        return Ok(verification_error(e, "installation_unverified"));
    }
    // A status-only replacement can remove obsolete controls after the
    // requester leaves. Never carry their name or provider data into it.
    let authorized = !progress
        && job.grants.is_some()
        && worker::authorized(app, job, &[Operation::Deliver])
            .await
            .is_ok();
    if !authorized && let Err(e) = app.slack.channel(&job.channel, None).await {
        return Ok(verification_error(e, "channel_inaccessible"));
    }
    #[derive(sqlx::FromRow)]
    struct Target {
        edit_ts: String,
        edit_outcome: Option<Json<Outcome>>,
        private: bool,
        approval_dm: Option<String>,
        hook: Option<String>,
        continuation_reply: Option<Vec<u8>>,
        edit_of: Uuid,
    }
    let target: Option<Target> = sqlx::query_as(
        "SELECT r.edit_ts,r.edit_outcome,r.continuation_reply,r.edit_of,coalesce(p.proposal->>'ephemeral','false')='true' AS private,
         p.proposal->>'approval_dm' AS approval_dm, p.proposal->>'response_hook' AS hook FROM queue_runs r
         JOIN channel_workspace w USING(team_id,generation,channel,scope_revision)
         JOIN queue_runs p ON p.id=r.edit_of AND p.reply_ts=r.edit_ts
           AND (p.team_id,p.generation,p.channel,p.root,p.actor,p.scope_revision)
             = (r.team_id,r.generation,r.channel,r.root,r.actor,r.scope_revision)
         WHERE w.active AND p.stage='sent' AND p.consumed_at IS NOT NULL
           AND p.expires_at>clock_timestamp() AND p.proposal IS NOT NULL
           AND r.id=$1 AND r.token=$2 AND r.stage=$3 AND r.edit_version=$4
           AND r.team_id=$5 AND r.generation=$6 AND r.channel=$7 AND r.root=$8 AND r.actor=$9
           AND r.scope_revision=$10 AND r.lease_until>clock_timestamp() AND r.expires_at>clock_timestamp()",
    )
    .bind(job.id).bind(job.token).bind(job.stage.as_str()).bind(version)
    .bind(&app.config.team_id).bind(app.config.generation)
    .bind(&job.channel).bind(&job.root).bind(&job.actor).bind(job.scope_revision)
    .fetch_optional(&app.db).await?;
    let Some(Target {
        edit_ts: ts,
        edit_outcome: outcome,
        private,
        approval_dm,
        hook,
        continuation_reply,
        edit_of,
    }) = target
    else {
        ensure!(!progress, "edit target or lease lost");
        return Ok(Rejected("target_invalid"));
    };
    let Ok(mut body) = crate::slack::proposal_update(job, &ts, outcome.as_deref(), authorized)
    else {
        return Ok(Rejected("target_invalid"));
    };
    let result = if private {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let hook = hook
            .and_then(|s| STANDARD.decode(s).ok())
            .and_then(|sealed| {
                crate::visuals::open(
                    &app.config,
                    &app.config.key_id,
                    edit_of,
                    "approval_response",
                    &sealed,
                )
                .ok()
            })
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .map(zeroize::Zeroizing::new);
        if authorized
            && let Some(sealed) = continuation_reply
            && let Ok(raw) = crate::visuals::open(
                &app.config,
                &app.config.key_id,
                job.id,
                "approved_reply",
                &sealed,
            )
            && let Ok(text) = String::from_utf8(raw)
        {
            crate::slack::append_result(&mut body, &text, job);
        }
        if let Some(dm) = approval_dm {
            if !crate::slack::valid_id(&dm, "D") {
                return Ok(Rejected("target_invalid"));
            }
            body["channel"] = serde_json::json!(dm);
            app.slack.update(&body).await
        } else {
            body["user"] = serde_json::json!(job.actor);
            body["thread_ts"] = serde_json::json!(job.root);
            app.slack
                .update_private(&body, hook.as_ref().map(|v| v.as_str()), progress)
                .await
        }
    } else {
        app.slack.update(&body).await
    };
    if progress && let RetryAfter(delay) = result {
        defer(app, job, delay).await?;
    }
    Ok(result)
}

async fn defer(app: &App, job: &Job, delay: u32) -> Result<()> {
    sqlx::query(
        "UPDATE queue_runs SET ready_at=greatest(ready_at,
        clock_timestamp()+$3 * interval '1 second')
        WHERE id=$1 AND token=$2 AND lease_until>clock_timestamp()",
    )
    .bind(job.id)
    .bind(job.token)
    .bind(f64::from(delay))
    .execute(&app.db)
    .await?;
    Ok(())
}

pub(crate) async fn deliver(app: &App, job: &Job) -> Result<()> {
    use EditDelivery::*;
    let delivery = guard(app, job, update(app, job)).await??;
    let reason = match delivery {
        Applied(ts) => {
            confirm(app, job, &ts).await?;
            "applied"
        }
        Rejected(reason) => {
            cancel(app, job).await?;
            reason
        }
        RetryAfter(_) | Uncertain => {
            let (delay, reason) = match delivery {
                RetryAfter(seconds) => (seconds, "slack_rate_limited"),
                _ => (0, "edit_uncertain"),
            };
            if job.attempts >= MAX_ATTEMPTS {
                cancel(app, job).await?;
                tracing::warn!(
                    event = "slack.edit",
                    reason,
                    outcome = "exhausted",
                    "approval edit abandoned"
                );
                return Ok(());
            }
            defer(app, job, delay).await?;
            retry(app, job).await?;
            reason
        }
    };
    if job.ts.starts_with("expiry:")
        && let Some(origin) = job.edit_of
    {
        let _ = crate::plan::stop_origin(app, origin).await;
        worker::reconcile_session_status(app, job).await;
    }
    tracing::info!(
        event = "slack.edit",
        reason,
        attempt = job.attempts,
        "approval edit settled"
    );
    Ok(())
}

/// Persist the verified result and release the read lease in one transition.
/// The Slack delivery worker can only read this receipt.
pub(crate) async fn finish(app: &App, job: &Job, outcome: Outcome) -> Result<()> {
    let result = sqlx::query(
        "UPDATE queue_runs r SET edit_version=2,edit_outcome=$3,stage='send',
            proposal=CASE WHEN r.proposal IS NOT NULL THEN r.proposal ||
                jsonb_strip_nulls(jsonb_build_object('approval_dm', (
                    SELECT p.proposal->>'approval_dm' FROM queue_runs p WHERE p.id=r.edit_of
                ))) END,
            answer='',attempts=0,ready_at=greatest(ready_at,now()),token=NULL,lease_until=NULL
         FROM channel_workspace w WHERE r.id=$1 AND r.token=$2 AND r.stage='read'
           AND r.edit_version=1 AND r.lease_until>clock_timestamp() AND r.expires_at>clock_timestamp()
           AND w.active AND (w.team_id,w.generation,w.channel,w.scope_revision)
               =(r.team_id,r.generation,r.channel,r.scope_revision)",
    ).bind(job.id).bind(job.token).bind(Json(outcome)).execute(&app.db).await?;
    ensure!(result.rows_affected() == 1, "edit lease lost");
    Ok(())
}

/// A timer and a decision consume the same row. Keep the original receipt
/// intact and give the edit exactly the remaining lifetime of its target.
pub(crate) async fn sweep(app: &App) -> Result<()> {
    sqlx::query(
        "WITH due AS (
           SELECT r.id FROM queue_runs r
           JOIN channel_workspace w USING(team_id,generation,channel,scope_revision)
           WHERE w.active AND r.team_id=$1 AND r.generation=$2 AND r.stage='sent'
             AND r.proposal IS NOT NULL AND r.consumed_at IS NULL AND r.reply_ts<>r.root
             AND r.proposal_until<=now() AND r.expires_at>now()
           ORDER BY r.proposal_until,r.id LIMIT 16 FOR UPDATE OF r SKIP LOCKED
         ), expired AS (
           UPDATE queue_runs r SET consumed_at=clock_timestamp()
           FROM due WHERE r.id=due.id AND r.consumed_at IS NULL RETURNING r.*
         )
         INSERT INTO queue_runs(id,team_id,generation,channel,root,scope_revision,actor,ts,
           text,cutoff,model_revision,model,tools,org,project,project_id,environment,
           stage,answer,expires_at,edit_of,edit_ts,edit_version,edit_outcome)
         SELECT gen_random_uuid(),team_id,generation,channel,root,scope_revision,actor,
           'expiry:'||id,'',cutoff,model_revision,model,tools,org,project,project_id,environment,
           'send','',expires_at,id,reply_ts,2,$3 FROM expired",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(Json(Outcome::Expired))
    .execute(&app.db)
    .await?;

    // An interrupted decision cannot re-enter read, even on its last attempt.
    // Broker receipts contain status only, never reconstruct provider details.
    sqlx::query(
        "WITH stale AS (
           SELECT r.id FROM queue_runs r WHERE r.team_id=$1 AND r.generation=$2
             AND r.stage='read' AND r.edit_version=1 AND r.mcp_ticket IS NULL AND r.expires_at>now()
             AND (r.lease_until IS NULL OR r.lease_until<=now())
           ORDER BY r.lease_until LIMIT 16 FOR UPDATE SKIP LOCKED
         )
         UPDATE queue_runs r SET stage='send',answer='',edit_version=2,
           token=NULL,lease_until=NULL,attempts=0,ready_at=greatest(ready_at,now()),
           edit_outcome=CASE
             WHEN btrim(r.text) ~ '^cancel[[:space:]]' THEN $3::jsonb
             WHEN r.watch IS NOT NULL THEN $4::jsonb
             ELSE CASE (SELECT status FROM plugin_write_receipts
                        WHERE team_id=r.team_id AND receipt_id=r.edit_of::text)
               WHEN 'succeeded' THEN $5::jsonb WHEN 'failed' THEN $6::jsonb
               ELSE $7::jsonb END END
         FROM stale WHERE r.id=stale.id",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(Json(Outcome::Cancelled))
    .bind(Json(Outcome::Started))
    .bind(Json(Outcome::Succeeded {
        label: None,
        title: None,
        identifier: None,
        link: None,
    }))
    .bind(Json(Outcome::Failed))
    .bind(Json(Outcome::Unknown))
    .execute(&app.db)
    .await?;
    Ok(())
}
