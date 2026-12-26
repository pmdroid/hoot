//! The PostgreSQL inbox, worker leases and Slack outbox share one timeline.
//! None of these functions holds a database lock across a provider call.
mod budget;
pub(crate) mod edits;
pub mod events;
pub mod history;
mod lease;
pub(crate) mod wakes;
pub(crate) use lease::guard;

use anyhow::{Result, ensure};
#[cfg(test)]
use sqlx::PgPool;
use uuid::Uuid;

use crate::{App, Event, Job, Stage, Turn, Workspace, policy};

/// Claims stop after this many attempts. The SQL below repeats the limit.
pub const MAX_ATTEMPTS: i32 = 5;

/// Why an event did or did not become a run. Reasons are stable log values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admission {
    pub run: Option<Uuid>,
    pub reason: &'static str,
    pub reply_mode: Option<String>,
    /// An admission budget was full. `reason` names which one.
    pub refused: bool,
    /// The requester may be told once, after the acknowledgement.
    pub notify: bool,
}

impl Admission {
    fn ignored(reason: &'static str, reply_mode: Option<&str>) -> Result<Self> {
        Ok(Self {
            run: None,
            reason,
            reply_mode: reply_mode.map(Into::into),
            refused: false,
            notify: false,
        })
    }

    fn refused(reason: &'static str, reply_mode: Option<&str>, notify: bool) -> Result<Self> {
        Ok(Self {
            refused: true,
            notify,
            ..Self::ignored(reason, reply_mode)?
        })
    }
}

/// Called before acknowledging an envelope. Smart and All accept new roots without a mention. Retries must not extend the follow-up window.
/// Logs one `slack.admission` event per decision, including failures.
pub async fn admit(app: &App, event: &Event) -> Result<bool> {
    let started = std::time::Instant::now();
    let result = admission(app, event).await;
    let elapsed_ms = crate::telemetry::ms(started.elapsed());
    let event_ref = event.event_id.as_str();
    let channel = event.channel.as_str();
    let ts = event.ts.as_str();
    match &result {
        Ok(a) if a.run.is_some() => tracing::info!(
            event = "slack.admission",
            outcome = "enqueued",
            run_id = a.run.map(tracing::field::display),
            reason = a.reason,
            reply_mode = a.reply_mode.as_deref(),
            mention = event.mention,
            event_ref,
            channel,
            ts,
            elapsed_ms,
            "Slack message queued"
        ),
        Ok(a) if a.refused => tracing::info!(
            event = "slack.admission",
            outcome = "refused",
            reason = a.reason,
            reply_mode = a.reply_mode.as_deref(),
            mention = event.mention,
            event_ref,
            channel,
            ts,
            elapsed_ms,
            "Slack message refused, an admission budget is full"
        ),
        Ok(a) => tracing::info!(
            event = "slack.admission",
            outcome = "ignored",
            reason = a.reason,
            reply_mode = a.reply_mode.as_deref(),
            mention = event.mention,
            event_ref,
            channel,
            ts,
            elapsed_ms,
            "Slack message not queued"
        ),
        Err(e) => {
            let c = crate::telemetry::cause(e);
            tracing::warn!(
                event = "slack.admission",
                outcome = "failed",
                reason = c.reason,
                cause = c.detail,
                code = c.code.as_deref(),
                mention = event.mention,
                event_ref,
                channel,
                ts,
                elapsed_ms,
                "Slack message admission failed, Slack will redeliver"
            )
        }
    }
    let admission = result?;
    if admission.notify {
        tokio::spawn(budget::notice(app.clone(), event.clone(), admission.reason));
    }
    Ok(admission.run.is_some())
}

async fn admission(app: &App, event: &Event) -> Result<Admission> {
    if !crate::slack::valid_id(&event.channel, "C") {
        return Admission::ignored("invalid_channel", None);
    }
    if event.team_id != app.config.team_id {
        return Admission::ignored("other_workspace", None);
    }

    let mut tx = app.db.begin().await?;
    sqlx::query("SELECT 1 FROM workspace WHERE team_id=$1 AND generation=$2 FOR SHARE")
        .bind(&event.team_id)
        .bind(app.config.generation)
        .execute(&mut *tx)
        .await?;
    let ws = sqlx::query_as::<_, Workspace>(
        "SELECT * FROM channel_workspace WHERE team_id = $1 AND generation = $2
         AND active AND channel = $3",
    )
    .bind(&event.team_id)
    .bind(app.config.generation)
    .bind(&event.channel)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(ws) = ws else {
        return Admission::ignored("channel_not_active", None);
    };
    let mut ws = ws;
    let active: Vec<String> = sqlx::query_scalar(
        "SELECT plugin_id FROM plugin_installations WHERE team_id=$1 AND state='enabled'",
    )
    .bind(&event.team_id)
    .fetch_all(&mut *tx)
    .await?;
    ws.grants.retain(|g| active.contains(&g.plugin));
    let ws = ws.for_channel();
    let mode = Some(ws.reply_mode.as_str());

    let sleeping = if ws.reply_mode == "smart_sleeping" {
        sqlx::query_scalar::<_, bool>(
            "SELECT clock_timestamp() >= last_engagement_at + sleep_after_seconds * interval '1 second'
             FROM channel_settings WHERE team_id=$1 AND generation=$2 AND channel=$3
               AND scope_revision=$4",
        )
        .bind(&event.team_id)
        .bind(ws.generation)
        .bind(&event.channel)
        .bind(ws.scope_revision)
        .fetch_optional(&mut *tx)
        .await?
        .unwrap_or(false)
    } else {
        false
    };
    if sleeping && !event.mention {
        return Admission::ignored("smart_sleeping", mode);
    }

    if event.automated() {
        if !matches!(ws.reply_mode.as_str(), "smart" | "smart_sleeping") {
            return Admission::ignored("app_post", mode);
        }
        let place = (
            event.team_id.as_str(),
            ws.generation,
            event.channel.as_str(),
            event.root.as_str(),
        );
        if awaiting_person(&mut tx, place).await? {
            return Admission::ignored("awaiting_person", mode);
        }
    }
    if !event.mention && ws.reply_mode == "mentions" {
        return Admission::ignored("mentions_only", mode);
    }
    let opens_thread = event.mention
        || matches!(ws.reply_mode.as_str(), "all" | "smart" | "smart_sleeping")
        || (ws.reply_mode == "every_conversation" && event.root == event.ts)
        || crate::actions::stop_reading(&event.text);
    if !opens_thread && event.root == event.ts {
        return Admission::ignored("not_in_thread", mode);
    }
    let inserted = sqlx::query(
        "INSERT INTO queue_inbox (team_id, generation, event_id, channel, ts)
         VALUES ($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
    )
    .bind(&event.team_id)
    .bind(ws.generation)
    .bind(&event.event_id)
    .bind(&event.channel)
    .bind(&event.ts)
    .execute(&mut *tx)
    .await?;
    if inserted.rows_affected() == 0 {
        return Admission::ignored("duplicate", mode);
    }

    let id = Uuid::new_v4();
    // The run keeps exactly the grants this admission was decided on.
    let snapshot: Vec<_> = ws.approved().cloned().collect();
    let request = policy::Request::admission(&ws, event, id, &snapshot);
    if !policy::allow(app, &ws, &request, &mut *tx).await? {
        tx.commit().await?;
        return Admission::ignored("policy_denied", mode);
    }
    if event.mention && ws.reply_mode == "smart_sleeping" {
        sqlx::query(
            "UPDATE channel_settings SET last_engagement_at=greatest(last_engagement_at,clock_timestamp())
             WHERE team_id=$1 AND generation=$2 AND channel=$3 AND scope_revision=$4",
        )
        .bind(&event.team_id)
        .bind(ws.generation)
        .bind(&event.channel)
        .bind(ws.scope_revision)
        .execute(&mut *tx)
        .await?;
    }

    // Fence the previous lease on receipt, even when all workers are busy.
    // Never interrupt an approval edit, watch or Slack delivery already in flight.
    if !event.automated() && event.root != event.ts && crate::actions::stop_run(&event.text) {
        let stopped = sqlx::query(
            "UPDATE queue_runs SET stage='cancelled', token=NULL, lease_until=NULL,
                text='', answer=NULL, slack_parts=NULL, proposal=NULL, proposal_until=NULL,
                handoff_evidence=false
             WHERE id=(
                SELECT id FROM queue_runs
                WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=$4
                  AND scope_revision=$5 AND actor=$6 AND stage IN ('read','send')
                  AND watch_parent IS NULL AND edit_version IS NULL AND mcp_ticket IS NULL
                  AND expires_at>now()
                  AND CASE WHEN ts ~ '^[0-9]{1,12}[.][0-9]{1,6}$' THEN ts::numeric END < $7::text::numeric
                ORDER BY cutoff DESC LIMIT 1 FOR UPDATE
             ) AND stage IN ('read','send')"
        )
        .bind(&event.team_id).bind(ws.generation).bind(&event.channel).bind(&event.root)
        .bind(ws.scope_revision).bind(&event.actor).bind(&event.ts)
        .execute(&mut *tx).await?;
        if stopped.rows_affected() == 0 {
            tx.commit().await?;
            return Admission::ignored("no_active_request", mode);
        }
    }

    // Budgets come after Stop and before the thread position, so every
    // admission takes its locks in one order. A refusal keeps only the retry
    // identifiers, like other ignored events.
    let charged = !budget::exempt(event);
    let over = if charged {
        budget::exceeded(&mut tx, app, event, ws.generation).await?
    } else {
        None
    };
    if opens_thread && let Some(reason) = over {
        let notify = budget::refuse(&mut tx, event, ws.generation, reason, event.mention).await?;
        tx.commit().await?;
        return Admission::refused(reason, mode, notify);
    }

    // Reserve a position for overlapping turns. Only a verified speaker may
    // extend the session. Pending predecessors are resolved in cutoff order.
    let allocate = if opens_thread {
        "INSERT INTO queue_threads (team_id, generation, channel, root, scope_revision, seq, active_until)
         VALUES ($1,$2,$3,$4,$5,1,'-infinity')
         ON CONFLICT (team_id, generation, channel, root, scope_revision) DO UPDATE
         SET seq = queue_threads.seq + 1
         RETURNING seq"
    } else {
        "UPDATE queue_threads SET seq = seq + 1
         WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=$4 AND scope_revision=$5
         AND NOT muted AND (active_until > clock_timestamp() OR EXISTS (
             SELECT 1 FROM queue_runs WHERE team_id=$1 AND generation=$2 AND channel=$3
              AND root=$4 AND scope_revision=$5 AND stage='read' AND NOT admitted
              AND received_at > clock_timestamp() - interval '30 minutes'
         )) RETURNING seq"
    };
    let cutoff: Option<i64> = sqlx::query_scalar(allocate)
        .bind(&event.team_id)
        .bind(ws.generation)
        .bind(&event.channel)
        .bind(&event.root)
        .bind(ws.scope_revision)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(cutoff) = cutoff else {
        // Keep only the retry identifiers. A later mention must not turn a
        // replay of this ignored follow-up into a newly admitted question.
        tx.commit().await?;
        return Admission::ignored("thread_inactive", mode);
    };
    if let Some(reason) = over {
        // A follow-up in a live thread. Its reserved position stays unused.
        let notify = budget::refuse(&mut tx, event, ws.generation, reason, true).await?;
        tx.commit().await?;
        return Admission::refused(reason, mode, notify);
    }

    sqlx::query(
        "INSERT INTO queue_runs (id, team_id, generation, channel, root, scope_revision,
          actor, ts, text, cutoff, model_revision, model, tools, org, project, project_id, environment, mention, grants, budgeted)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20)",
    )
    .bind(id)
    .bind(&event.team_id)
    .bind(ws.generation)
    .bind(&event.channel)
    .bind(&event.root)
    .bind(ws.scope_revision)
    .bind(&event.actor)
    .bind(&event.ts)
    .bind(&event.text)
    .bind(cutoff)
    .bind(ws.model_revision)
    .bind(ws.model)
    .bind(ws.tools)
    .bind(ws.org)
    .bind(ws.project)
    .bind(ws.project_id)
    .bind(ws.environment)
    .bind(event.mention)
    .bind(sqlx::types::Json(&snapshot))
    .bind(charged)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    app.work_ready.notify_one();
    let reason = if event.event_id.starts_with("button:") {
        "button"
    } else if event.mention {
        "mention"
    } else if event.root == event.ts {
        "ambient"
    } else {
        "follow_up"
    };
    Ok(Admission {
        run: Some(id),
        reason,
        reply_mode: Some(ws.reply_mode),
        refused: false,
        notify: false,
    })
}

/// Two apps must never keep each other talking. Once Hoot has spoken in a
/// thread, posts from other apps there wait until a person writes again.
pub(crate) async fn awaiting_person(
    db: &mut sqlx::PgConnection,
    (team, generation, channel, root): (&str, i64, &str, &str),
) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "WITH runs AS (
            SELECT stage, reply_ts, received_at, actor NOT LIKE 'B%' AND NOT scheduled
                AND watch_parent IS NULL AS person,
                CASE WHEN ts ~ '^[0-9]{1,12}[.][0-9]{1,6}$' THEN ts::numeric END AS said
            FROM queue_runs WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=$4
         ), hoot AS (
            SELECT max(CASE WHEN stage<>'sent' THEN extract(epoch FROM clock_timestamp())
                WHEN reply_ts ~ '^[0-9]{1,12}[.][0-9]{1,6}$' THEN reply_ts::numeric
                ELSE extract(epoch FROM received_at) END) AS spoke
            FROM runs WHERE stage IN ('send','reconcile','sent')
         )
         SELECT spoke IS NOT NULL
            AND NOT EXISTS(SELECT FROM runs WHERE person AND said>spoke) FROM hoot",
    )
    .bind(team)
    .bind(generation)
    .bind(channel)
    .bind(root)
    .fetch_one(db)
    .await?)
}

/// Native Slack Stop events use the same requester-only fence as text Stop,
/// but authenticate the clicker from the signed event and target only work
/// started before event_ts in that exact root. Cancellation commits before ack.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn native_stop(
    app: &App,
    team: &str,
    generation: i64,
    channel: &str,
    root: &str,
    actor: &str,
    event_id: &str,
    event_ts: &str,
) -> Result<bool> {
    let mut tx = app.db.begin().await?;
    let ws: Option<Workspace> = sqlx::query_as(
        "SELECT * FROM channel_workspace WHERE team_id=$1 AND generation=$2
         AND channel=$3 AND active",
    )
    .bind(team)
    .bind(generation)
    .bind(channel)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(ws) = ws else {
        tx.commit().await?;
        return Ok(false);
    };
    let inserted = sqlx::query(
        "INSERT INTO queue_inbox(team_id,generation,event_id,channel,ts)
         VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
    )
    .bind(team)
    .bind(generation)
    .bind(event_id)
    .bind(channel)
    .bind(event_ts)
    .execute(&mut *tx)
    .await?;
    if inserted.rows_affected() == 0 {
        tx.commit().await?;
        return Ok(false);
    }
    let targets: Vec<Job> = sqlx::query_as(
        "SELECT r.* FROM (
           SELECT qr.*, least(qr.expires_at,clock_timestamp()+interval '30 minutes') AS deadline
           FROM queue_runs qr
           JOIN channel_workspace w USING(team_id,generation,channel,scope_revision)
           WHERE qr.team_id=$1 AND qr.generation=$2 AND qr.channel=$3 AND qr.root=$4
             AND qr.scope_revision=$5 AND qr.actor=$6 AND w.active
             AND qr.stage IN ('read','send') AND qr.watch_parent IS NULL
             AND qr.edit_version IS NULL AND qr.expires_at>now()
             AND qr.ts ~ '^[0-9]{1,12}[.][0-9]{1,6}$'
             AND qr.ts::text::numeric < $7::text::numeric
           ORDER BY qr.cutoff DESC LIMIT 2 FOR UPDATE OF qr
         ) r",
    )
    .bind(team)
    .bind(generation)
    .bind(channel)
    .bind(root)
    .bind(ws.scope_revision)
    .bind(actor)
    .bind(event_ts)
    .fetch_all(&mut *tx)
    .await?;
    if targets.len() != 1 {
        tx.commit().await?;
        return Ok(false);
    }
    let target = targets.into_iter().next().expect("one target");
    sqlx::query(
        "UPDATE queue_runs SET stage='cancelled',token=NULL,lease_until=NULL,text='',
            answer=NULL,slack_parts=NULL,proposal=NULL,proposal_until=NULL,
            handoff_evidence=false,mcp_ticket=NULL,mcp_sealed=NULL,
            mcp_choice=NULL,mcp_until=NULL
         WHERE id=$1 AND stage IN ('read','send')",
    )
    .bind(target.id)
    .execute(&mut *tx)
    .await?;
    let cutoff: Option<i64> = sqlx::query_scalar(
        "UPDATE queue_threads SET seq=seq+1
         WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=$4 AND scope_revision=$5
         RETURNING seq",
    )
    .bind(team)
    .bind(generation)
    .bind(channel)
    .bind(root)
    .bind(ws.scope_revision)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(cutoff) = cutoff {
        let snapshot: Vec<_> = ws.approved().cloned().collect();
        sqlx::query(
            "INSERT INTO queue_runs(id,team_id,generation,channel,root,scope_revision,
              actor,ts,text,cutoff,model_revision,model,tools,org,project,project_id,
              environment,mention,grants)
             VALUES($1,$2,$3,$4,$5,$6,$7,$8,'stop',$9,$10,$11,$12,$13,$14,$15,$16,true,$17)",
        )
        .bind(Uuid::new_v4())
        .bind(team)
        .bind(generation)
        .bind(channel)
        .bind(root)
        .bind(ws.scope_revision)
        .bind(actor)
        .bind(event_ts)
        .bind(cutoff)
        .bind(ws.model_revision)
        .bind(&ws.model)
        .bind(ws.tools)
        .bind(&ws.org)
        .bind(&ws.project)
        .bind(&ws.project_id)
        .bind(&ws.environment)
        .bind(sqlx::types::Json(&snapshot))
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    let origin = target.edit_of.unwrap_or(target.id);
    let _ = crate::plan::stop_origin(app, origin).await;
    crate::worker::reconcile_session_status(app, &target).await;
    Ok(true)
}

/// One atomic claim, including recovery of expired leases. A run keeps the
/// model chosen at admission even if the workspace switches models mid-turn.
///
/// Deliveries go first: they are short and finish work already paid for.
/// Reads are shared out. The channel with the fewest reads in progress goes
/// first, then the channel served least recently, then the same two rules
/// for the member, then the oldest run. A deep backlog in one channel or
/// from one member therefore waits behind everyone else's next run instead
/// of in front of it. Both inputs are read once per claim from this
/// statement's snapshot, so workers that claim at the same instant can still
/// pick neighbours from one channel; the next claim sees them.
pub async fn claim(app: &App) -> Result<Option<Job>> {
    let job: Option<Job> = sqlx::query_as(
        "WITH busy AS MATERIALIZED (
            SELECT channel, actor FROM queue_runs
            WHERE team_id=$1 AND generation=$2 AND stage='read' AND lease_until > now()
         ), served AS MATERIALIZED (
            SELECT channel, actor, max(claimed_at) AS at FROM queue_runs
            WHERE team_id=$1 AND generation=$2 AND claimed_at > now() - interval '15 minutes'
            GROUP BY channel, actor
         ), candidate AS (
            SELECT r.id FROM queue_runs r
            JOIN channel_workspace w USING (team_id, generation, channel, scope_revision)
            WHERE w.active AND r.team_id=$1 AND r.generation=$2
              AND r.stage IN ('read','send','reconcile') AND r.attempts < 5
              AND (r.edit_version IS DISTINCT FROM 1 OR r.mcp_ticket IS NOT NULL)
              AND r.ready_at <= now() AND r.expires_at > now()
              AND (r.lease_until IS NULL OR r.lease_until <= now())
              AND (r.stage <> 'read' OR r.admitted OR NOT EXISTS (
                SELECT 1 FROM queue_runs prev
                 WHERE (prev.team_id,prev.generation,prev.channel,prev.root,prev.scope_revision)
                     = (r.team_id,r.generation,r.channel,r.root,r.scope_revision)
                   AND prev.cutoff < r.cutoff AND NOT prev.admitted AND prev.stage='read'
                   AND prev.expires_at > now() AND (prev.attempts < 5 OR prev.lease_until > now())
              ))
            ORDER BY r.stage='read',
              CASE WHEN r.stage='read' THEN (SELECT count(*) FROM busy b WHERE b.channel=r.channel) END NULLS FIRST,
              CASE WHEN r.stage='read' THEN (SELECT max(s.at) FROM served s WHERE s.channel=r.channel) END NULLS FIRST,
              CASE WHEN r.stage='read' THEN (SELECT count(*) FROM busy b WHERE b.actor=r.actor) END NULLS FIRST,
              CASE WHEN r.stage='read' THEN (SELECT max(s.at) FROM served s WHERE s.actor=r.actor) END NULLS FIRST,
              r.ready_at, r.id LIMIT 1 FOR UPDATE OF r SKIP LOCKED
         )
         UPDATE queue_runs r SET token=$3, lease_until=least(r.expires_at,clock_timestamp() + interval '30 seconds'),
             claimed_at=CASE WHEN r.stage='read' THEN clock_timestamp() ELSE r.claimed_at END,
             proposal=CASE WHEN r.stage='read' THEN NULL ELSE r.proposal END,
             proposal_until=CASE WHEN r.stage='read' THEN NULL ELSE r.proposal_until END,
             attempts=r.attempts+1
         FROM candidate WHERE r.id=candidate.id RETURNING r.*,
             (1000 * extract(epoch FROM clock_timestamp()-r.received_at))::bigint AS claim_ms,
             greatest(0,1000 * extract(epoch FROM r.ready_at-r.received_at))::bigint AS delay_ms,
             least(r.expires_at,clock_timestamp() + interval '30 minutes') AS deadline",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(Uuid::new_v4())
    .fetch_optional(&app.db)
    .await?;
    let Some(mut job) = job else { return Ok(None) };
    job.claimed = Some(std::time::Instant::now());
    if job.stage == Stage::Read {
        let reason = if guard(app, &job, policy::verify_audience(app, &job))
            .await?
            .is_err()
        {
            if job.audience.limited() {
                audience_limited(app, &job).await?;
                return Ok(None);
            }
            Some("audience_unverified")
        } else if !admit_speaker(app, &job).await? {
            Some("thread_closed")
        } else {
            None
        };
        if let Some(reason) = reason {
            cancel(app, &job).await?;
            tracing::info!(
                event = "run.finish",
                outcome = "cancelled",
                reason,
                run_id = %job.id,
                stage = job.stage.as_str(),
                attempt = job.attempts,
                "run cancelled at claim"
            );
            return Ok(None);
        }
    }
    Ok(Some(job))
}

// Only the initial eligibility check is ordered per root. Once it commits,
// either worker may finish its investigation first. Use ingress time so a
// delayed worker or a restarted lease cannot keep the conversation open.
async fn admit_speaker(app: &App, job: &Job) -> Result<bool> {
    let result = sqlx::query(
        "WITH accepted AS (
             UPDATE queue_runs r SET admitted=true FROM queue_threads t, channel_workspace w
             WHERE r.id=$1 AND r.token=$2 AND r.stage='read'
             AND r.lease_until > clock_timestamp() AND r.expires_at > clock_timestamp()
             AND (t.team_id,t.generation,t.channel,t.root,t.scope_revision)
               = (r.team_id,r.generation,r.channel,r.root,r.scope_revision)
             AND w.active AND (w.team_id,w.generation,w.channel,w.scope_revision)
               = (r.team_id,r.generation,r.channel,r.scope_revision)
             AND (NOT r.scheduled OR NOT t.muted)
             AND (r.mention OR (NOT t.muted AND (r.watch_parent IS NOT NULL OR w.reply_mode IN ('all','smart','smart_sleeping') OR (w.reply_mode='every_conversation' AND r.root=r.ts) OR (w.reply_mode IN ('threads','every_conversation') AND ($4 OR r.admitted OR t.active_until > r.received_at)))))
             RETURNING r.team_id,r.generation,r.channel,r.root,r.scope_revision,r.received_at, (NOT r.mention AND w.reply_mode IN ('smart','smart_sleeping')) AS triage
        )
        UPDATE queue_threads t
           SET active_until=CASE WHEN $3 OR a.triage THEN t.active_until ELSE greatest(t.active_until,a.received_at + interval '30 minutes') END
          FROM accepted a
         WHERE (t.team_id,t.generation,t.channel,t.root,t.scope_revision)
             = (a.team_id,a.generation,a.channel,a.root,a.scope_revision)",
    )
    .bind(job.id)
    .bind(job.token).bind(job.watch_parent.is_some()).bind(crate::actions::stop_reading(&job.text))
    .execute(&app.db)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Recheck the attempt as well as the data scope before a worker uses the
/// current settings. A lease can expire while an earlier call is in flight.
pub async fn live_workspace(app: &App, job: &Job) -> Result<Workspace> {
    let mut w = sqlx::query_as::<_, Workspace>(
        "SELECT w.* FROM channel_workspace w
         JOIN queue_runs r USING (team_id, generation, channel, scope_revision)
         WHERE w.active AND w.team_id=$1 AND w.generation=$2 AND r.id=$3
            AND (NOT r.scheduled OR EXISTS (SELECT FROM queue_threads t
                WHERE (t.team_id,t.generation,t.channel,t.root,t.scope_revision)=(r.team_id,r.generation,r.channel,r.root,r.scope_revision)
                AND NOT t.muted AND r.cutoff>t.forgotten_through))
            AND (r.evidence_epoch IS NULL OR r.stage='sent' OR (
                (r.evidence_until IS NULL OR r.evidence_until>clock_timestamp()) AND EXISTS(
                 SELECT FROM queue_threads t WHERE t.evidence_epoch=r.evidence_epoch
                 AND (t.team_id,t.generation,t.channel,t.root,t.scope_revision)=
                     (r.team_id,r.generation,r.channel,r.root,r.scope_revision))))
            AND r.channel=$6 AND r.scope_revision=$7
            AND r.actor=$8 AND r.root=$9 AND r.grants=$10
            AND (r.org,r.project,r.project_id,r.environment)=($11,$12,$13,$14)
            AND r.expires_at > clock_timestamp()
            AND (($15::uuid IS NULL AND r.token=$4 AND r.stage=$5 AND r.lease_until>clock_timestamp())
              OR ($15 IS NOT NULL AND $5='sent' AND NOT r.scheduled AND r.watch_parent IS NULL
                AND r.stage IN ('read','send','reconcile','sent') AND EXISTS (
                  SELECT FROM implementer_jobs j
                  JOIN channel_settings c USING (team_id,generation,channel)
                  WHERE j.id=$15 AND j.origin=r.ts AND j.model_pin->'repository'->>'parent'=r.id::text
                    AND (j.team_id,j.generation,j.channel,j.root,j.actor,j.scope_revision)=
                        (r.team_id,r.generation,r.channel,r.root,r.actor,r.scope_revision)
                    AND c.sandbox AND c.sandbox_revision=j.sandbox_revision
                    AND ((j.state IN ('working','blocked') AND j.token=$4
                          AND j.lease_until>clock_timestamp() AND j.deadline>clock_timestamp())
                      OR (j.state='succeeded' AND j.finished_at>clock_timestamp()-interval '1 minute')))))",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(job.id)
    .bind(job.token)
    .bind(job.stage.as_str())
    .bind(&job.channel)
    .bind(job.scope_revision)
    .bind(&job.actor)
    .bind(&job.root)
    .bind(&job.grants)
    // Reject a modified queue snapshot, including the columns still consumed
    // by older workers during rolling upgrades. Only grants authorize reads.
    .bind(&job.org)
    .bind(&job.project)
    .bind(&job.project_id)
    .bind(&job.environment)
    .bind(job.repository_job)
    .fetch_one(&app.db)
    .await?;
    let active: Vec<String> = sqlx::query_scalar(
        "SELECT p.plugin_id FROM plugin_pins p
         JOIN plugin_installations i USING(team_id,plugin_id,epoch)
         WHERE p.run_id=$1 AND p.team_id=$2 AND i.state='enabled'",
    )
    .bind(job.id)
    .bind(&app.config.team_id)
    .fetch_all(&app.db)
    .await?;
    w.grants.retain(|g| {
        active.contains(&g.plugin) && job.grants.as_ref().is_some_and(|p| p.contains(g))
    });
    Ok(w.for_channel())
}

/// A late answer to an earlier question is still invisible at an earlier
/// cutoff. Pending questions, unconfirmed posts and expired turns are omitted.
pub async fn history(app: &App, job: &Job) -> Result<Vec<Turn>> {
    retained(app, job, app.config.threads.turns).await
}

pub(crate) async fn retained(app: &App, job: &Job, limit: i64) -> Result<Vec<Turn>> {
    Ok(history::recent(app, job, limit)
        .await?
        .into_iter()
        .map(|(_, mut turn)| {
            // Callers quote questions and answers, never what a turn read.
            turn.tools.clear();
            turn
        })
        .collect())
}

/// Consume the original receipt only for a live confirmation in the same
/// thread. Reclaiming the confirmation must never reopen that receipt.
pub(crate) async fn consume_proposal(
    app: &App,
    job: &Job,
    proposal: Uuid,
) -> Result<Option<serde_json::Value>> {
    Ok(sqlx::query_scalar(
        "WITH owner AS MATERIALIZED (
            SELECT r.* FROM queue_runs r
            JOIN channel_workspace w USING (team_id,generation,channel,scope_revision)
            WHERE r.id=$1 AND r.token=$2 AND r.stage='read' AND w.active
              AND r.team_id=$3 AND r.generation=$4
            FOR UPDATE OF r
         ), locked AS MATERIALIZED (
            SELECT id,proposal_until FROM queue_runs
            WHERE id=$5 AND stage='sent' AND consumed_at IS NULL FOR UPDATE
         ), consumed AS (
         UPDATE queue_runs p SET consumed_at=clock_timestamp()
         FROM owner o, locked l WHERE p.id=l.id AND p.stage='sent' AND p.consumed_at IS NULL
           AND p.reply_ts<>p.root AND p.expires_at>clock_timestamp()
           AND NOT EXISTS (SELECT FROM queue_threads t
             WHERE (t.team_id,t.generation,t.channel,t.root)=(p.team_id,p.generation,p.channel,p.root)
             AND t.forgotten_through>=p.cutoff)
           AND NOT EXISTS (SELECT FROM plugin_pins pin
              JOIN plugin_installations i USING(team_id,plugin_id)
              LEFT JOIN plugin_pins confirm ON confirm.run_id=o.id AND confirm.plugin_id=pin.plugin_id
              WHERE pin.run_id=p.id AND (i.state<>'enabled' OR i.revision<>pin.revision
                OR confirm.revision IS DISTINCT FROM pin.revision))
           AND p.proposal IS NOT NULL AND l.proposal_until>clock_timestamp()
           AND o.lease_until>clock_timestamp() AND o.expires_at>clock_timestamp()
           AND (p.actor,p.team_id,p.generation,p.channel,p.root,p.scope_revision)
             = (o.actor,o.team_id,o.generation,o.channel,o.root,o.scope_revision)
         RETURNING p.id,p.reply_ts,CASE WHEN p.grants=o.grants THEN p.proposal - 'response_hook' ELSE '{}'::jsonb END AS payload
         )
         UPDATE queue_runs r SET edit_of=c.id,edit_ts=c.reply_ts,edit_version=1
         FROM consumed c WHERE r.id=$1 AND r.token=$2
         RETURNING c.payload",
    )
    .bind(job.id)
    .bind(job.token)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(proposal)
    .fetch_optional(&app.db)
    .await?)
}

/// Save the answer and enqueue exactly one delivery in the same update.
pub async fn complete(app: &App, job: &Job, answer: &str) -> Result<()> {
    complete_turn(app, job, answer, true).await
}

// Only a successful investigation can become learnable upon confirmation.
// Carry that distinction across delivery retries without inspecting reply prose.
pub(crate) async fn complete_turn(
    app: &App,
    job: &Job,
    answer: &str,
    eligible: bool,
) -> Result<()> {
    complete_with_files(app, job, answer, eligible, &[]).await
}

pub(crate) async fn complete_with_files(
    app: &App,
    job: &Job,
    answer: &str,
    eligible: bool,
    files: &[crate::files::Written],
) -> Result<()> {
    ensure!(
        answer.len() <= crate::limits::ANSWER_BYTES,
        "answer too large"
    );
    let parts = crate::slack::multipart(job, answer, &app.config.public_url).map(sqlx::types::Json);
    let recalled = job.recalled.lock().unwrap().clone();
    let exchange = history::seal_exchange(app, job)?;
    let transcript = (app.config.debug_transcripts
        && !job.scheduled
        && job.watch_parent.is_none()
        && job.edit_of.is_none()
        && crate::slack::timestamp(&job.ts))
    .then(|| serde_json::to_value(&*job.transcript.lock().unwrap()))
    .transpose()?;
    let mut tx = app.db.begin().await?;
    let updated = sqlx::query(
        "WITH owned AS MATERIALIZED (
            SELECT id,lease_until FROM queue_runs WHERE id=$1 AND token=$2 FOR UPDATE
         )
         UPDATE queue_runs r SET stage='send', slack_parts=CASE WHEN r.proposal IS NULL THEN $6::jsonb END, answer=$3, handoff_evidence=$4, recalled=$5, exchange=$7, debug_transcript=CASE WHEN r.proposal IS NULL THEN $8::jsonb END, token=NULL, lease_until=NULL,
            attempts=0, ready_at=now()
         FROM owned, channel_workspace w WHERE r.id=owned.id AND r.token=$2 AND r.stage='read'
            AND owned.lease_until > clock_timestamp() AND r.expires_at > clock_timestamp()
            AND w.active AND w.team_id=r.team_id AND w.generation=r.generation
            AND w.channel=r.channel AND w.scope_revision=r.scope_revision",
    )
    .bind(job.id)
    .bind(job.token)
    .bind(answer)
    .bind(eligible)
    .bind(sqlx::types::Json(recalled))
    .bind(parts)
    .bind(exchange)
    .bind(transcript)
    .execute(&mut *tx)
    .await?;
    if updated.rows_affected() != 1 {
        // Roll back now. A dropped transaction rolls back only when its
        // connection is next used, and until then its row lock makes the
        // next claim skip this run.
        tx.rollback().await?;
        anyhow::bail!("read lease or scope lost");
    }
    if !files.is_empty() || job.attempts > 1 {
        crate::files::save(&mut tx, app, job, files).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Write the uncertainty marker *before* chat.postMessage. An expired send
/// lease can now only be reconciled, never blindly sent a second time.
pub async fn mark_sending(app: &App, job: &Job) -> Result<bool> {
    let updated = sqlx::query(
        "WITH owned AS MATERIALIZED (
            SELECT id,lease_until FROM queue_runs WHERE id=$1 AND token=$2 FOR UPDATE
         )
         UPDATE queue_runs r SET stage='reconcile',
             proposal=CASE WHEN r.proposal IS NOT NULL
                  THEN r.proposal || jsonb_build_object('ephemeral',true) END
         FROM owned, channel_workspace w WHERE r.id=owned.id AND r.token=$2 AND r.stage='send'
            AND owned.lease_until > clock_timestamp() AND r.expires_at > clock_timestamp()
            AND w.active AND w.team_id=r.team_id AND w.generation=r.generation
            AND w.channel=r.channel AND w.scope_revision=r.scope_revision",
    )
    .bind(job.id)
    .bind(job.token)
    .execute(&app.db)
    .await?;
    Ok(updated.rows_affected() == 1)
}

// Once marked, this token owns reconciliation. Check that stage again
// before polling the HTTP future, including after a delayed marker response.
pub(crate) async fn dispatch(
    app: &App,
    job: &Job,
    post: impl Future<Output = crate::Delivery>,
) -> Result<crate::Delivery> {
    ensure!(
        job.stage == Stage::Send && mark_sending(app, job).await?,
        "send lease lost"
    );
    let mut marked = job.clone();
    marked.stage = Stage::Reconcile;
    guard(app, &marked, post).await
}

/// Post the answer. A proposal goes to the requester alone, in the thread.
pub(crate) async fn dispatch_reply(app: &App, job: &Job, text: &str) -> Result<crate::Delivery> {
    let Ok(card) = crate::proposals::preview(app, job).await else {
        // A revoked or superseded result must never fall back to a card
        // with working controls but no diff.
        return Ok(crate::Delivery::Rejected);
    };
    if job.proposal.is_some() {
        crate::waiting::announce(app, job).await?;
    }
    dispatch(
        app,
        job,
        app.slack.post(job, card.as_deref().unwrap_or(text)),
    )
    .await
}

pub async fn confirm(app: &App, job: &Job, reply_ts: &str) -> Result<()> {
    let changed = record_receipt(
        app,
        job.part_id.unwrap_or(job.id),
        reply_ts,
        Some(job.token),
        (&job.team_id, job.generation, &job.channel, &job.root),
    )
    .await?;
    if changed.is_some() {
        tracing::info!(
            event = "slack.receipt",
            outcome = "confirmed",
            reason = "response",
            ts = reply_ts,
            "reply confirmed by the Slack response"
        );
    } else {
        // The echo and HTTP response describe a single Slack post. Whichever
        // arrives second is a no-op only when both receipts match exactly.
        let confirmed: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM queue_runs WHERE id=$1
                AND team_id=$2 AND generation=$3 AND channel=$4 AND root=$5
                AND ((stage='sent' AND reply_ts=$6 AND coalesce(part_id,id)=$7)
                    OR part_receipts->>($7::uuid)::text=$6))",
        )
        .bind(job.id)
        .bind(&job.team_id)
        .bind(job.generation)
        .bind(&job.channel)
        .bind(&job.root)
        .bind(reply_ts)
        .bind(job.part_id.unwrap_or(job.id))
        .fetch_one(&app.db)
        .await?;
        ensure!(confirmed, "delivery lease lost or receipt mismatch");
    }
    Ok(())
}

/// Socket Mode has verified that this message was posted by our own bot.
/// An echo may win the race with the HTTP response or arrive after a crash.
pub async fn confirm_echo(
    app: &App,
    team: &str,
    generation: i64,
    channel: &str,
    root: &str,
    id: Uuid,
    ts: &str,
) -> Result<bool> {
    let changed = record_receipt(app, id, ts, None, (team, generation, channel, root)).await?;
    if changed.is_none()
        && crate::slack::handoff::echo(&app.db, team, generation, channel, root, id, ts).await?
    {
        return Ok(true);
    }
    // Echoes of replies already confirmed by the HTTP response are routine.
    if changed.is_some() {
        tracing::info!(
            event = "slack.receipt",
            outcome = "confirmed",
            reason = "echo",
            run_id = %id,
            channel,
            ts,
            "reply confirmed by the Socket Mode echo"
        );
        if let Some(Receipt::Complete(run)) = changed {
            tracing::info!(event = "run.finish", outcome = "sent", run_id = %run, "run finished");
        }
    } else {
        tracing::debug!(event = "slack.receipt", outcome = "ignored", run_id = %id, "echo for a settled run");
    }
    Ok(changed.is_some())
}

enum Receipt {
    Advanced,
    Complete(Uuid),
}

async fn record_receipt(
    app: &App,
    id: Uuid,
    ts: &str,
    token: Option<Uuid>,
    (team, generation, channel, root): (&str, i64, &str, &str),
) -> Result<Option<Receipt>> {
    let mut tx = app.db.begin().await?;
    let current: Option<(Uuid, i64, bool)> = sqlx::query_as(
        "SELECT id,scope_revision,coalesce(jsonb_array_length(slack_parts)>1,false) FROM queue_runs
         WHERE ((part_id IS NULL AND id=$1) OR part_id=$1)
           AND team_id=$2 AND generation=$3 AND channel=$4 AND root=$5
           AND ((stage='reconcile' AND edit_of IS NULL)
                OR (stage='send' AND edit_version=2 AND (edit_ts=$6 OR (proposal->>'ephemeral'='true' AND continuation_reply IS NOT NULL)) AND token=$7))
           AND expires_at > now() FOR UPDATE",
    )
    .bind(id)
    .bind(team)
    .bind(generation)
    .bind(channel)
    .bind(root)
    .bind(ts)
    .bind(token)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((id, scope, more)) = current else {
        return Ok(None);
    };
    if more {
        let changed = sqlx::query(
            "UPDATE queue_runs SET stage='send', attempts=0, token=NULL, lease_until=NULL,
                ready_at=clock_timestamp()+interval '1 second', slack_parts=slack_parts - 0,
                part_receipts=part_receipts || jsonb_build_object(coalesce(part_id,id)::text,$2::text),
                part_id=$3
             WHERE id=$1 AND ($4::uuid IS NULL OR (token=$4 AND lease_until>clock_timestamp()))"
        ).bind(id).bind(ts).bind(Uuid::new_v4()).bind(token).execute(&mut *tx).await?;
        if changed.rows_affected() == 0 {
            return Ok(None);
        }
        tx.commit().await?;
        return Ok(Some(Receipt::Advanced));
    }

    let seq: i64 = sqlx::query_scalar(
        "UPDATE queue_threads SET seq=seq+1
         WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=$4 AND scope_revision=$5
         RETURNING seq",
    )
    .bind(team)
    .bind(generation)
    .bind(channel)
    .bind(root)
    .bind(scope)
    .fetch_one(&mut *tx)
    .await?;
    let result = sqlx::query(
        "UPDATE queue_runs SET stage='sent', slack_parts=NULL, reply_seq=$2, reply_ts=$3, token=NULL, lease_until=NULL
         WHERE id=$1 AND ($4::uuid IS NULL OR (token=$4 AND lease_until > clock_timestamp()))",
    )
    .bind(id)
    .bind(seq)
    .bind(ts)
    .bind(token)
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() == 0 {
        return Ok(None);
    }
    sqlx::query(
        "UPDATE channel_settings c SET last_engagement_at=greatest(c.last_engagement_at,clock_timestamp())
         FROM queue_runs r
         WHERE r.id=$1 AND c.team_id=r.team_id AND c.generation=r.generation AND c.channel=r.channel
           AND c.scope_revision=r.scope_revision AND c.reply_mode='smart_sleeping'
           AND r.watch_parent IS NULL AND NOT r.scheduled AND r.ts NOT LIKE 'button:%'",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    history::append(app, &mut tx, id).await?;
    tx.commit().await?;
    Ok(Some(Receipt::Complete(id)))
}

/// Only for retryable reads and *definitive* Slack rejections (e.g. 429).
pub async fn retry(app: &App, job: &Job) -> Result<()> {
    release(app, job, job.stage.as_str()).await
}

/// A throttled check never permits delivery of an answer or a shared post.
/// Only a fixed, private diagnostic may go to the original Slack requester.
pub(crate) async fn audience_limited(app: &App, job: &Job) -> Result<()> {
    live_workspace(app, job).await?;
    cancel(app, job).await?;
    let message = format!(
        "Slack is rate-limiting Hoot. I couldn't finish verifying access. Please try again later. Reference: {}",
        crate::telemetry::reference(job.id)
    );
    let notified = matches!(
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            app.slack
                .ephemeral(&job.channel, &job.actor, Some(&job.root), &message)
        )
        .await,
        Ok(Ok(()))
    );
    tracing::warn!(event="run.finish", outcome="failed", reason="slack_rate_limited",
        run_id=%job.id, stage=job.stage.as_str(), notified, "Slack audience verification rate limited");
    Ok(())
}

pub async fn cancel(app: &App, job: &Job) -> Result<()> {
    release(app, job, "cancelled").await?;
    if job
        .proposal
        .as_ref()
        .is_some_and(|p| p["action"].get("ProposePr").is_some())
    {
        crate::proposals::discard(app, job.id).await?;
    }
    if job.edit_of.is_none() && !job.unattended() && !job.ts.starts_with("button:") {
        let _ = tokio::join!(
            tokio::time::timeout(
                std::time::Duration::from_secs(2),
                app.slack.withdraw_acknowledgement(job)
            ),
            crate::worker::reconcile_session_status(app, job)
        );
    }
    Ok(())
}

pub async fn uncertain(app: &App, job: &Job) -> Result<()> {
    release(app, job, "reconcile").await
}

async fn release(app: &App, job: &Job, next: &str) -> Result<()> {
    let updated = sqlx::query(
        "UPDATE queue_runs SET stage=CASE WHEN edit_version=1 THEN 'read' ELSE $3 END,
            token=NULL, lease_until=NULL,
            ready_at=greatest(ready_at,clock_timestamp() + (interval '1 second' * (1 << attempts))),
            text=CASE WHEN $3='cancelled' AND edit_version IS DISTINCT FROM 1 THEN '' ELSE text END,
            slack_parts=CASE WHEN $3='cancelled' THEN NULL ELSE slack_parts END,
            answer=CASE WHEN $3='cancelled' THEN NULL ELSE answer END
         WHERE id=$1 AND token=$2 AND lease_until > clock_timestamp()
            AND expires_at > clock_timestamp()",
    )
    .bind(job.id)
    .bind(job.token)
    .bind(next)
    .execute(&app.db)
    .await?;
    ensure!(updated.rows_affected() == 1, "job lease lost");
    Ok(())
}

/// Release a read for another attempt after `delay`, keeping its text, its
/// receipt reaction and its place in the thread. Like every delayed row it
/// becomes claimable once `ready_at` has passed. Returns false when no claim
/// is left or the run would expire first, so the caller reports the failure
/// instead. Approval edits and parked runs are never released this way.
pub(crate) async fn retry_read(app: &App, job: &Job, delay: std::time::Duration) -> Result<bool> {
    let delay = i64::try_from(delay.as_millis()).unwrap_or(i64::MAX);
    let updated = sqlx::query(
        "UPDATE queue_runs SET token=NULL, lease_until=NULL,
            ready_at=greatest(ready_at,clock_timestamp() + $3::bigint * interval '1 millisecond')
         WHERE id=$1 AND token=$2 AND stage='read' AND attempts < $4
            AND edit_version IS NULL AND mcp_ticket IS NULL
            AND lease_until > clock_timestamp()
            AND expires_at > clock_timestamp() + $3::bigint * interval '1 millisecond'",
    )
    .bind(job.id)
    .bind(job.token)
    .bind(delay)
    .bind(MAX_ATTEMPTS)
    .execute(&app.db)
    .await?;
    Ok(updated.rows_affected() == 1)
}

/// A read whose attempts ran out while no worker held it, for example after
/// repeated restarts, is never claimed again and would expire without a word.
/// Take one such admitted run with a fresh lease so the worker can tell its
/// requester. The extra attempt makes this a single try: `claim` skips the
/// run already and this query never matches it again. The same audience and
/// thread checks as a normal claim apply, and a failed check cancels quietly.
pub(crate) async fn claim_exhausted(app: &App) -> Result<Option<Job>> {
    loop {
        let job: Option<Job> = sqlx::query_as(
            "WITH candidate AS (
                SELECT r.id FROM queue_runs r
                JOIN channel_workspace w USING (team_id, generation, channel, scope_revision)
                WHERE w.active AND r.team_id=$1 AND r.generation=$2
                  AND r.stage='read' AND r.attempts=$4 AND r.admitted
                  AND r.edit_version IS NULL AND r.mcp_ticket IS NULL
                  AND r.watch_parent IS NULL AND r.ts NOT LIKE 'button:%'
                  AND r.ready_at <= now() AND r.expires_at > now()
                  AND (r.lease_until IS NULL OR r.lease_until <= now())
                ORDER BY r.ready_at, r.id LIMIT 1 FOR UPDATE OF r SKIP LOCKED
             )
             UPDATE queue_runs r SET token=$3,
                 lease_until=least(r.expires_at,clock_timestamp() + interval '30 seconds'),
                 proposal=NULL, proposal_until=NULL, attempts=r.attempts+1
             FROM candidate WHERE r.id=candidate.id RETURNING r.*,
                 (1000 * extract(epoch FROM clock_timestamp()-r.received_at))::bigint AS claim_ms,
                 greatest(0,1000 * extract(epoch FROM r.ready_at-r.received_at))::bigint AS delay_ms,
                 least(r.expires_at,clock_timestamp() + interval '30 minutes') AS deadline",
        )
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .bind(Uuid::new_v4())
        .bind(MAX_ATTEMPTS)
        .fetch_optional(&app.db)
        .await?;
        let Some(mut job) = job else { return Ok(None) };
        job.claimed = Some(std::time::Instant::now());
        let reason = if guard(app, &job, policy::verify_audience(app, &job))
            .await?
            .is_err()
        {
            if job.audience.limited() {
                audience_limited(app, &job).await?;
                continue;
            }
            "audience_unverified"
        } else if !admit_speaker(app, &job).await? {
            "thread_closed"
        } else {
            return Ok(Some(job));
        };
        cancel(app, &job).await?;
        tracing::info!(
            event = "run.finish",
            outcome = "cancelled",
            reason,
            run_id = %job.id,
            stage = job.stage.as_str(),
            attempt = job.attempts,
            "exhausted run cancelled at claim"
        );
    }
}

/// Conversation content has a shorter lifetime than delivery deduplication.
pub async fn cleanup(app: &App) -> Result<()> {
    crate::proposals::cleanup(app).await?;
    sqlx::query("DELETE FROM sandbox_results WHERE team_id=$1 AND expires_at<=clock_timestamp()")
        .bind(&app.config.team_id)
        .execute(&app.db)
        .await?;
    sqlx::query("UPDATE queue_runs SET mcp_sealed=NULL WHERE team_id=$1 AND generation=$2 AND mcp_until<=now() AND mcp_sealed IS NOT NULL")
        .bind(&app.config.team_id).bind(app.config.generation).execute(&app.db).await?;
    // Enqueue each due watch under a row lock, without holding it while polling the provider.
    // A follow-up keeps its parent's grants and never gains newer ones.
    sqlx::query("WITH due AS (
      UPDATE queue_runs SET next_poll=now()+interval '5 minutes'
      WHERE id IN (SELECT r.id FROM queue_runs r JOIN channel_workspace w USING(team_id,generation,channel,scope_revision)
       WHERE w.active AND r.team_id=$1 AND r.generation=$2 AND r.stage='sent' AND r.next_poll<=now() AND r.expires_at>now()
       ORDER BY next_poll LIMIT 10 FOR UPDATE OF r SKIP LOCKED) RETURNING *)
      INSERT INTO queue_runs(id,team_id,generation,channel,root,scope_revision,actor,ts,text,cutoff,model_revision,model,tools,org,project,project_id,environment,mention,admitted,watch_parent,grants)
      SELECT gen_random_uuid(),team_id,generation,channel,root,scope_revision,actor,'watch:'||gen_random_uuid()::text,'Plugin follow-up',cutoff,model_revision,model,tools,org,project,project_id,environment,false,true,id,COALESCE(grants,'[]') FROM due")
    .bind(&app.config.team_id).bind(app.config.generation).execute(&app.db).await?;
    // Runs that expire before a terminal stage are silent failures. Name them.
    let expired: Vec<(Uuid, String, i32)> = sqlx::query_as(
        "DELETE FROM queue_runs WHERE team_id=$1 AND expires_at <= now() RETURNING id, stage, attempts",
    )
    .bind(&app.config.team_id)
    .fetch_all(&app.db)
    .await?;
    let unfinished = expired
        .iter()
        .filter(|(_, stage, _)| matches!(stage.as_str(), "read" | "send" | "reconcile"));
    for (id, stage, attempts) in unfinished.clone().take(50) {
        tracing::warn!(
            event = "run.finish",
            outcome = "expired",
            reason = if *attempts >= MAX_ATTEMPTS { "attempts_exhausted" } else { "not_finished" },
            run_id = %id,
            stage = stage.as_str(),
            attempt = attempts,
            "run expired before it finished"
        );
    }
    if unfinished.clone().count() > 50 {
        tracing::warn!(
            event = "queue.expire",
            outcome = "expired",
            count = unfinished.count(),
            "more unfinished runs expired than were logged"
        );
    }
    history::purge(app).await?;
    for stmt in [
        "DELETE FROM mcp_context c USING queue_runs r WHERE r.id=c.run_id AND r.team_id=$1 AND c.expires_at<=now()",
        "DELETE FROM visual_artifacts WHERE team_id=$1 AND expires_at <= now()",
        "DELETE FROM run_files WHERE team_id=$1 AND expires_at <= now()",
        // The daily cap looks back 24 hours. Older rows hold no prompt and
        // are kept a month for spend questions, then go.
        "DELETE FROM image_generations WHERE team_id=$1 AND created_at < now() - interval '30 days'",
        "DELETE FROM channel_costs WHERE team_id=$1 AND day < (now() - interval '400 days')::date",
        "DELETE FROM thread_wakes WHERE team_id=$1 AND due_at<now()-interval '24 hours'",
        "DELETE FROM queue_threads t WHERE team_id=$1 AND forgotten_through=0 AND active_until < now() - interval '24 hours'
         AND NOT EXISTS (SELECT FROM thread_wakes s WHERE (s.team_id,s.generation,s.channel,s.root,s.scope_revision)=(t.team_id,t.generation,t.channel,t.root,t.scope_revision))
         AND NOT EXISTS (SELECT FROM thread_turns h WHERE (h.team_id,h.generation,h.channel,h.root,h.scope_revision)=(t.team_id,t.generation,t.channel,t.root,t.scope_revision))
         AND NOT EXISTS (
            SELECT FROM queue_runs r WHERE r.team_id=t.team_id AND r.generation=t.generation
              AND r.channel=t.channel AND r.root=t.root AND r.scope_revision=t.scope_revision
         )",
        "DELETE FROM channel_invitations WHERE team_id=$1 AND created_at < now() - interval '7 days'",
        "DELETE FROM queue_inbox WHERE team_id=$1 AND received_at < now() - interval '7 days'",
    ] {
        sqlx::query(stmt).bind(&app.config.team_id).execute(&app.db).await?;
    }
    crate::plan::cleanup(app).await?;
    crate::notes::cleanup(app).await?;
    crate::auth::cleanup(app).await?;
    // Last, so a database without the function's grant still gets the rest.
    crate::expire_audit(app).await
}

// A queued question must enter through retained(), even when Slack still
// serves it. Retry identifiers outlive the content after queue cleanup.
pub(crate) async fn queued(app: &App, job: &Job, times: &[String]) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT ts FROM queue_runs WHERE team_id=$1 AND channel=$2 AND ts=ANY($3)
        UNION SELECT ts FROM thread_turns WHERE team_id=$1 AND channel=$2 AND ts=ANY($3)
        UNION SELECT ts FROM queue_inbox WHERE team_id=$1 AND channel=$2 AND ts=ANY($3)
        AND received_at <= now()-interval '24 hours'",
    )
    .bind(&job.team_id)
    .bind(&job.channel)
    .bind(times)
    .fetch_all(&app.db)
    .await?)
}

pub(crate) async fn check_thread(app: &App, job: &Job) -> Result<()> {
    sqlx::query(
        "SELECT 1 FROM queue_runs r
        JOIN queue_threads t USING(team_id,generation,channel,root,scope_revision)
        JOIN channel_workspace w USING(team_id,generation,channel,scope_revision)
        WHERE r.id=$1 AND r.token=$2 AND r.team_id=$3 AND r.generation=$4
          AND r.channel=$5 AND r.root=$6 AND r.ts=$7 AND r.actor=$8
          AND r.stage='read' AND r.admitted AND w.active
          AND (r.mention OR (NOT t.muted AND w.reply_mode IN ('threads','all','smart','smart_sleeping','every_conversation')))
          AND r.lease_until > clock_timestamp() AND r.expires_at > clock_timestamp()",
    )
    .bind(job.id)
    .bind(job.token)
    .bind(&job.team_id)
    .bind(job.generation)
    .bind(&job.channel)
    .bind(&job.root)
    .bind(&job.ts)
    .bind(&job.actor)
    .fetch_one(&app.db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    mod leases;
    mod retention;

    async fn active(pool: PgPool) -> Result<App> {
        let app = crate::fixtures::app(pool).await;
        sqlx::query(
            "UPDATE workspace SET active=true, reply_mode='threads', channel='C1',
                linear_scope='workspace', linear_key_revision=1,
                model='google/flash', tools=true WHERE team_id='T1'",
        )
        .execute(&app.db)
        .await?;
        crate::settings::fixture_connection(&app, "linear").await?;
        crate::fixtures::activate_channel(&app).await;
        Ok(app)
    }

    fn event(actor: &str, ts: &str, root: &str) -> Event {
        Event {
            team_id: "T1".into(),
            event_id: format!("E{ts}"),
            actor: actor.into(),
            channel: "C1".into(),
            root: root.into(),
            ts: ts.into(),
            text: format!("Question from {actor}"),
            mention: root == ts,
        }
    }

    async fn next(app: &App, stage: Stage) -> Result<Job> {
        let job = claim(app).await?.expect("one job should be ready");
        assert_eq!(job.stage, stage);
        Ok(job)
    }

    async fn answer(app: &App, job: &Job, text: &str, ts: &str) -> Result<()> {
        complete(app, job, text).await?;
        let out = next(app, Stage::Send).await?;
        assert_eq!(out.id, job.id);
        assert!(mark_sending(app, &out).await?);
        confirm(app, &out, ts).await
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn stop_run_fences_only_the_requesters_thread(pool: PgPool) -> Result<()> {
        let app = active(pool).await?;
        assert!(admit(&app, &event("U1", "1.0", "1.0")).await?);
        let first = next(&app, Stage::Read).await?;
        assert!(admit(&app, &event("U2", "2.0", "1.0")).await?);
        let other = next(&app, Stage::Read).await?;
        assert!(admit(&app, &event("U1", "3.0", "3.0")).await?);
        let separate = next(&app, Stage::Read).await?;
        let mut stop = event("U1", "4.0", "1.0");
        stop.text = "please stop!".into();
        assert!(admit(&app, &stop).await?);
        assert!(!admit(&app, &stop).await?);
        assert!(lease::renew(&app, &first).await?.is_none());
        assert!(complete(&app, &first, "late reply").await.is_err());
        assert!(lease::renew(&app, &other).await?.is_some());
        assert!(lease::renew(&app, &separate).await?.is_some());
        let receipt = next(&app, Stage::Read).await?;
        assert_eq!(receipt.ts, stop.ts);
        crate::worker::process(&app, &receipt).await?;
        let response = next(&app, Stage::Send).await?;
        assert!(
            response
                .answer
                .as_deref()
                .unwrap()
                .starts_with("Stopped your request")
        );
        assert!(mark_sending(&app, &response).await?);
        let mut late = event("U1", "5.0", "1.0");
        late.text = "stop".into();
        assert!(!admit(&app, &late).await?);
        confirm(&app, &response, "6.0").await?;
        Ok(())
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn history_uses_confirmation_order_and_immutable_cutoffs(pool: PgPool) -> Result<()> {
        let app = active(pool).await?;
        let first = event("U1", "1.0", "1.0");
        let mut duplicate = first.clone();
        duplicate.event_id = "different-id-same-message".into();
        let (a, b) = tokio::try_join!(admit(&app, &first), admit(&app, &duplicate))?;
        assert_ne!(a, b);
        let one = next(&app, Stage::Read).await?;
        assert!(claim(&app).await?.is_none());

        assert!(admit(&app, &event("U2", "2.0", "1.0")).await?);
        let two = next(&app, Stage::Read).await?;
        assert!(history(&app, &two).await?.is_empty());
        answer(&app, &two, "Second finishes first", "3.0").await?;
        assert!(history(&app, &one).await?.is_empty());

        assert!(admit(&app, &event("U3", "4.0", "1.0")).await?);
        let three = next(&app, Stage::Read).await?;
        answer(&app, &one, "First finishes second", "5.0").await?;
        let snapshot = history(&app, &three).await?;
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot[0].actor, "U2");

        assert!(admit(&app, &event("U1", "6.0", "1.0")).await?);
        let four = next(&app, Stage::Read).await?;
        let both = history(&app, &four).await?;
        assert_eq!(both.len(), 2);
        assert_eq!(both[0].question, "Question from U2");
        assert_eq!(both[0].answer, "Second finishes first");
        assert_eq!(both[1].actor, "U1");
        assert_eq!(both[1].answer, "First finishes second");
        assert!(admit(&app, &event("U1", "7.0", "7.0")).await?);
        let isolated = next(&app, Stage::Read).await?;
        assert!(history(&app, &isolated).await?.is_empty());
        Ok(())
    }

    async fn make_due(app: &App, id: Uuid) -> Result<()> {
        sqlx::query(
            "UPDATE queue_runs SET ready_at=now() - interval '1 second',
               lease_until=now() - interval '1 second' WHERE id=$1",
        )
        .bind(id)
        .execute(&app.db)
        .await?;
        Ok(())
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn leases_fence_stale_workers_and_recover_ambiguous_sends(pool: PgPool) -> Result<()> {
        let app = active(pool).await?;
        assert!(admit(&app, &event("U1", "1.0", "1.0")).await?);
        let (a, b) = tokio::try_join!(claim(&app), claim(&app))?;
        let stale = a
            .xor(b)
            .expect("exactly one worker should acquire this lease");
        let id = stale.id;
        // A crash after staging must not attach stale controls to a different answer.
        sqlx::query("UPDATE queue_runs SET proposal='{}',proposal_until=now()+interval '10 minutes' WHERE id=$1").bind(id).execute(&app.db).await?;
        assert_eq!(live_workspace(&app, &stale).await?.model, "google/flash");
        make_due(&app, id).await?;
        assert!(live_workspace(&app, &stale).await.is_err());
        assert!(complete(&app, &stale, "late").await.is_err());
        sqlx::query("UPDATE workspace SET model='other', model_revision=model_revision+1")
            .execute(&app.db)
            .await?;
        let current = next(&app, Stage::Read).await?;
        assert!(current.proposal.is_none());
        assert_eq!(current.id, id);
        assert_ne!(current.token, stale.token);
        assert_eq!(current.model, "google/flash");
        assert_eq!(live_workspace(&app, &current).await?.model, "other");
        assert!(live_workspace(&app, &stale).await.is_err());
        assert_eq!(current.attempts, 2);
        assert!(cancel(&app, &stale).await.is_err());
        complete(&app, &current, "one answer").await?;

        let send = next(&app, Stage::Send).await?;
        assert_eq!(send.attempts, 1);
        assert!(mark_sending(&app, &send).await?);
        assert!(!mark_sending(&app, &send).await?);
        retry(&app, &send).await?; // definitive rejection
        assert!(claim(&app).await?.is_none());
        make_due(&app, id).await?;
        let second = next(&app, Stage::Send).await?;
        assert!(mark_sending(&app, &second).await?);
        make_due(&app, id).await?; // crashed after the network write
        let recovery = next(&app, Stage::Reconcile).await?;
        assert!(confirm(&app, &second, "2.0").await.is_err());
        assert!(retry(&app, &second).await.is_err());
        uncertain(&app, &recovery).await?;
        make_due(&app, id).await?;
        let reconciler = next(&app, Stage::Reconcile).await?;
        assert!(!mark_sending(&app, &reconciler).await?);
        assert!(!confirm_echo(&app, "T1", 1, "C1", "OTHER", id, "2.0").await?);
        assert!(!confirm_echo(&app, "T1", 2, "C1", "1.0", id, "2.0").await?);
        assert!(confirm_echo(&app, "T1", 1, "C1", "1.0", id, "2.0").await?);
        assert!(!confirm_echo(&app, "T1", 1, "C1", "1.0", id, "2.0").await?);
        confirm(&app, &reconciler, "2.0").await?;
        assert!(confirm(&app, &reconciler, "9.0").await.is_err());
        assert!(claim(&app).await?.is_none());
        assert!(admit(&app, &event("U2", "3.0", "1.0")).await?);
        let follow = next(&app, Stage::Read).await?;
        assert_eq!(follow.model, "other");
        assert_eq!(history(&app, &follow).await?[0].answer, "one answer");
        Ok(())
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn windows_scope_changes_and_expiry_are_independent(pool: PgPool) -> Result<()> {
        let app = active(pool).await?;
        let q = event("U1", "1.0", "1.0");
        let mut foreign = q.clone();
        foreign.channel = "C2".into();
        assert!(!admit(&app, &foreign).await?);
        assert!(admit(&app, &q).await?);
        let run = next(&app, Stage::Read).await?;
        answer(&app, &run, "prior answer", "2.0").await?;
        sqlx::query("UPDATE queue_threads SET active_until=now()-interval '1 second'")
            .execute(&app.db)
            .await?;
        assert!(!admit(&app, &q).await?);
        assert!(!admit(&app, &event("U2", "3.0", "1.0")).await?);
        let mut restart = event("U2", "4.0", "1.0");
        restart.mention = true;
        assert!(admit(&app, &restart).await?);
        assert!(!admit(&app, &event("U2", "3.0", "1.0")).await?);
        let current = next(&app, Stage::Read).await?;
        assert_eq!(history(&app, &current).await?.len(), 1);
        complete(&app, &current, "queued before pause").await?;
        let pending = next(&app, Stage::Send).await?;
        sqlx::query("UPDATE workspace SET active=false, scope_revision=scope_revision+1")
            .execute(&app.db)
            .await?;
        assert!(!mark_sending(&app, &pending).await?);
        assert!(live_workspace(&app, &pending).await.is_err());
        sqlx::query("UPDATE workspace SET active=true")
            .execute(&app.db)
            .await?;
        crate::fixtures::activate_channel(&app).await;
        make_due(&app, pending.id).await?;
        assert!(claim(&app).await?.is_none());
        assert!(!admit(&app, &event("U2", "5.0", "1.0")).await?);
        let mut fresh = event("U2", "6.0", "1.0");
        fresh.mention = true;
        assert!(admit(&app, &fresh).await?);
        let after = next(&app, Stage::Read).await?;
        assert!(history(&app, &after).await?.is_empty());

        sqlx::query("UPDATE queue_runs SET expires_at=now()-interval '1 second'")
            .execute(&app.db)
            .await?;
        cleanup(&app).await?;
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM queue_runs")
            .fetch_one(&app.db)
            .await?;
        assert_eq!(n, 0);
        assert!(!admit(&app, &fresh).await?);
        Ok(())
    }
}
