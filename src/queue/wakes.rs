//! Approved one-shot prompts. The thread cutoff is allocated at wake time so
//! intervening replies are visible. No Slack or model calls inside the lock.
use crate::{App, Job, Operation, tools::Schedule, worker};
use anyhow::{Result, ensure};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) fn preview(s: &Schedule) -> Value {
    let when = match (s.delay_seconds, &s.at) {
        (Some(n @ 1..=2592000), None) => {
            let (count, unit) = if n % 86400 == 0 {
                (n / 86400, "day")
            } else if n % 3600 == 0 {
                (n / 3600, "hour")
            } else if n % 60 == 0 {
                (n / 60, "minute")
            } else {
                (n, "second")
            };
            format!(
                "{count} {unit}{} after approval",
                if count == 1 { "" } else { "s" }
            )
        }
        (None, Some(at)) => {
            let Ok(at) = DateTime::parse_from_rfc3339(at) else {
                return json!({"clarification":"What date, time and time zone should I use?"});
            };
            let now = Utc::now();
            if at <= now || at > now + Duration::days(30) {
                return json!({"clarification":"Choose a future time within 30 days."});
            }
            at.to_rfc3339()
        }
        _ => return json!({"clarification":"Choose one time within the next 30 days."}),
    };
    json!({"summary":format!("Wake Hoot once in this thread ({when}). The reply will be visible here. Read-only prompt\n{}",s.prompt)})
}

/// Binds a stored prompt to its wake, thread and requester.
pub(super) fn aad(
    id: Uuid,
    team: &str,
    generation: i64,
    channel: &str,
    root: &str,
    scope_revision: i64,
    actor: &str,
) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&(
        "wake",
        id,
        team,
        generation,
        channel,
        root,
        scope_revision,
        actor,
    ))?)
}

pub(crate) async fn save(app: &App, j: &Job, id: Uuid, s: &Schedule) -> Result<DateTime<Utc>> {
    ensure!(!j.scheduled && preview(s)["summary"].is_string());
    worker::authorized(app, j, &[Operation::Configure]).await?;
    let due = match s.delay_seconds {
        Some(n) => Utc::now() + Duration::seconds(n),
        None => DateTime::parse_from_rfc3339(s.at.as_deref().unwrap_or_default())?.to_utc(),
    };
    let aad = aad(
        id,
        &j.team_id,
        j.generation,
        &j.channel,
        &j.root,
        j.scope_revision,
        &j.actor,
    )?;
    let sealed = super::history::seal(app, &aad, s.prompt.as_bytes())?;
    Ok(sqlx::query_scalar(concat!(include_str!("access.sql"),
        "INSERT INTO thread_wakes(id, team_id,generation,channel,root,scope_revision,actor,cutoff,access_scope,due_at,sealed)
         SELECT $1,r.team_id,r.generation,r.channel,r.root,r.scope_revision,r.actor,r.cutoff,r.access_scope,$4,$5
         FROM authorized_thread_runs r JOIN queue_threads t USING(team_id,generation,channel,root,scope_revision)
         WHERE r.id=$2 AND r.token=$3 AND r.stage='read' AND r.lease_until>clock_timestamp()
           AND NOT t.muted AND r.cutoff>t.forgotten_through AND $4>clock_timestamp()
         RETURNING due_at"))
        .bind(id).bind(j.id).bind(j.token).bind(due).bind(sealed).fetch_one(&app.db).await?)
}

#[derive(sqlx::FromRow)]
struct Wake {
    id: Uuid,
    team_id: String,
    generation: i64,
    channel: String,
    root: String,
    scope_revision: i64,
    actor: String,
    sealed: Vec<u8>,
}

pub(crate) async fn enqueue_due(app: &App) -> Result<()> {
    let mut tx = app.db.begin().await?;
    let Some(w) = sqlx::query_as::<_, Wake>(
        "SELECT * FROM thread_wakes WHERE team_id=$1 AND generation=$2 AND due_at<=now()
         ORDER BY due_at LIMIT 1 FOR UPDATE SKIP LOCKED",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_optional(&mut *tx)
    .await?
    else {
        tx.commit().await?;
        return Ok(());
    };
    let aad = aad(
        w.id,
        &w.team_id,
        w.generation,
        &w.channel,
        &w.root,
        w.scope_revision,
        &w.actor,
    )?;
    let Ok(prompt) = super::history::open(app, &aad, &w.sealed) else {
        // A corrupt record must not block all following wakes.
        tracing::warn!(event="schedule.wake",schedule_id=%w.id,reason="invalid_prompt","cannot authenticate scheduled prompt");
        sqlx::query("DELETE FROM thread_wakes WHERE id=$1")
            .bind(w.id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(());
    };
    let text = format!(
        "Scheduled follow-up due now. Reply here using the latest thread context. Only read tools are available. Do not schedule again. Task: {}",
        std::str::from_utf8(&prompt)?
    );
    let queued=sqlx::query(concat!(include_str!("access.sql"),
        ", position AS (
          UPDATE queue_threads t SET seq=t.seq+1 FROM thread_wakes s
          JOIN thread_access a USING(team_id,generation,channel,scope_revision,access_scope)
          WHERE s.id=$1 AND (t.team_id,t.generation,t.channel,t.root,t.scope_revision)=
               (s.team_id,s.generation,s.channel,s.root,s.scope_revision)
            AND NOT t.muted AND s.cutoff>t.forgotten_through
            AND s.due_at>now()-interval '24 hours'
          RETURNING t.seq,s.*
         )
         INSERT INTO queue_runs(id,team_id,generation,channel,root,scope_revision,actor,ts,text,cutoff,
            model_revision,model,tools,org,project,project_id,environment,mention,grants,scheduled)
         SELECT gen_random_uuid(),s.team_id,s.generation,s.channel,s.root,s.scope_revision,s.actor,
            extract(epoch FROM clock_timestamp())::text,$2,s.seq,
            w.model_revision,w.model,w.tools,w.org,w.project,w.project_id,w.environment,true,s.access_scope->0,true
         FROM position s JOIN channel_workspace w USING(team_id,generation,channel,scope_revision)
         WHERE w.active"))
        .bind(w.id).bind(text).execute(&mut *tx).await?.rows_affected();
    sqlx::query("DELETE FROM thread_wakes WHERE id=$1")
        .bind(w.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    tracing::info!(event="schedule.wake",schedule_id=%w.id, queued, "thread wake processed");
    Ok(())
}

#[test]
fn thread_wake_requires_one_future_time() {
    let mut s = Schedule {
        prompt: "Check the rollout".into(),
        delay_seconds: Some(900),
        at: None,
    };
    assert!(
        preview(&s)["summary"]
            .as_str()
            .unwrap()
            .contains("15 minutes")
    );
    for delay in [None, Some(0), Some(-1), Some(2592001)] {
        s.delay_seconds = delay;
        assert!(preview(&s)["clarification"].is_string());
    }
    s.at = Some((Utc::now() + Duration::hours(1)).to_rfc3339());
    assert!(preview(&s)["clarification"].is_string());
    s.delay_seconds = None;
    assert!(preview(&s)["summary"].is_string());
    for at in ["tomorrow", "2020-01-01T08:00:00Z", "2099-01-01T12:00:00Z"] {
        s.at = Some(at.into());
        assert!(preview(&s)["clarification"].is_string());
    }
}
