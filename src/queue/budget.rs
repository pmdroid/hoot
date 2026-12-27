//! Admission budgets. One member and one channel may each hold only so many
//! open runs. PostgreSQL counts them inside the admission transaction, so the
//! limit holds across workers and replicas. Nothing here calls Slack while a
//! database lock is held.
use std::time::Duration;

use anyhow::Result;
use sqlx::PgConnection;

use crate::{App, Event};

/// Stable `slack.admission` reasons, also stored with the refused event.
pub(super) const MEMBER: &str = "actor_budget";
pub(super) const CHANNEL: &str = "channel_budget";

/// At most one notice per person and channel in this window.
const NOTICE_INTERVAL: &str = "10 minutes";

/// Stop requests, approval decisions and private downloads act on work that
/// already exists. A full budget must never keep anyone from them, and they
/// are not charged. A regenerate click starts new work and is charged.
pub(super) fn exempt(event: &Event) -> bool {
    if event.automated() {
        return false;
    }
    if event.event_id.starts_with("button:") {
        return !event.event_id.starts_with("button:regen:");
    }
    crate::actions::stop_reading(&event.text)
        || (event.root != event.ts && crate::actions::stop_run(&event.text))
}

/// Serialize admissions for this channel and this member, then count the
/// charged runs each still has open. A run is open until it is sent,
/// cancelled or expired; one that used up its attempts no longer counts.
/// Returns the refusal reason when a budget is full.
pub(super) async fn exceeded(
    tx: &mut PgConnection,
    app: &App,
    event: &Event,
    generation: i64,
) -> Result<Option<&'static str>> {
    let (member, channel) = app.config.limits.open_runs();
    let key = |kind: &str, id: &str| {
        format!(
            "hoot.budget\u{1f}{}\u{1f}{generation}\u{1f}{kind}\u{1f}{id}",
            event.team_id
        )
    };
    // One total order over both keys, so two admissions never wait on each
    // other. Both locks end with the admission transaction.
    sqlx::query(
        "SELECT pg_advisory_xact_lock(k) FROM (
            SELECT hashtextextended(v,0) AS k FROM unnest($1::text[]) AS v ORDER BY 1
         ) keys",
    )
    .bind(vec![
        key("channel", &event.channel),
        key("member", &event.actor),
    ])
    .execute(&mut *tx)
    .await?;
    let (by_member, by_channel): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE actor=$3), count(*) FILTER (WHERE channel=$4)
         FROM queue_runs
         WHERE team_id=$1 AND generation=$2 AND budgeted
           AND stage IN ('read','send','reconcile') AND expires_at>now()
           AND (attempts<5 OR lease_until>now())
           AND (actor=$3 OR channel=$4)",
    )
    .bind(&event.team_id)
    .bind(generation)
    .bind(&event.actor)
    .bind(&event.channel)
    .fetch_one(&mut *tx)
    .await?;
    Ok(if by_member >= member {
        Some(MEMBER)
    } else if by_channel >= channel {
        Some(CHANNEL)
    } else {
        None
    })
}

/// Record the refusal on the event's retry identifiers. Returns whether to
/// tell the requester: only when they addressed Hoot, and only once per
/// person and channel in a while, so a flood cannot become a flood of Slack
/// calls. The caller still holds the member lock, which makes this exact.
pub(super) async fn refuse(
    tx: &mut PgConnection,
    event: &Event,
    generation: i64,
    reason: &'static str,
    addressed: bool,
) -> Result<bool> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "UPDATE queue_inbox i SET refusal=$4, refused_actor=$5,
            noticed=$6 AND NOT EXISTS (
                SELECT FROM queue_inbox p
                WHERE p.team_id=$1 AND p.generation=$2 AND p.refusal IS NOT NULL
                  AND p.channel=i.channel AND p.refused_actor=$5 AND p.noticed
                  AND p.received_at > now() - interval '{NOTICE_INTERVAL}')
         WHERE i.team_id=$1 AND i.generation=$2 AND i.event_id=$3
         RETURNING i.noticed"
    )))
    .bind(&event.team_id)
    .bind(generation)
    .bind(&event.event_id)
    .bind(reason)
    .bind(&event.actor)
    .bind(addressed)
    .fetch_one(&mut *tx)
    .await?)
}

enum Notice {
    Sent,
    Skipped(&'static str),
}

/// After the acknowledgement and best effort. The requester is checked like
/// the audience of a run before anything is sent: someone who may not use
/// Hoot here, or whom Slack cannot confirm right now, is told nothing. The
/// text is fixed and only the requester can see it.
pub(super) async fn notice(app: App, event: Event, reason: &'static str) {
    let outcome = tokio::time::timeout(Duration::from_secs(10), deliver(&app, &event, reason))
        .await
        .unwrap_or(Ok(Notice::Skipped("timeout")));
    let (outcome, reason) = match outcome {
        Ok(Notice::Sent) => ("sent", reason),
        Ok(Notice::Skipped(why)) => ("skipped", why),
        Err(_) => ("failed", "slack_error"),
    };
    tracing::info!(
        event = "slack.notice",
        outcome,
        reason,
        event_ref = event.event_id.as_str(),
        channel = event.channel.as_str(),
        "budget refusal notice"
    );
}

async fn deliver(app: &App, event: &Event, reason: &'static str) -> Result<Notice> {
    let verified = async {
        let member = app.slack.member(&event.actor).await?;
        anyhow::ensure!(
            member.eligible && member.team_id == event.team_id && member.id == event.actor,
            "unverified audience"
        );
        let channel = app
            .slack
            .channel(&event.channel, Some(&event.actor))
            .await?;
        anyhow::ensure!(channel.id == event.channel, "unverified audience");
        Ok(())
    };
    if verified.await.is_err() {
        return Ok(Notice::Skipped("audience_unverified"));
    }
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM channel_workspace
         WHERE team_id=$1 AND generation=$2 AND channel=$3 AND active)",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(&event.channel)
    .fetch_one(&app.db)
    .await?;
    if !active {
        return Ok(Notice::Skipped("channel_not_active"));
    }
    let text = if reason == MEMBER {
        "Hoot didn't pick up this message because you already have several requests in progress. Wait for one to finish, or stop one, and then ask again."
    } else {
        "Hoot didn't pick up this message because this channel already has many requests in progress. Please ask again in a few minutes."
    };
    app.slack
        .ephemeral(&event.channel, &event.actor, Some(&event.root), text)
        .await?;
    Ok(Notice::Sent)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(event_id: &str, ts: &str, root: &str, text: &str) -> Event {
        Event {
            team_id: "T1".into(),
            event_id: event_id.into(),
            actor: "U1".into(),
            channel: "C1".into(),
            root: root.into(),
            ts: ts.into(),
            text: text.into(),
            mention: false,
        }
    }

    #[test]
    fn only_new_work_is_charged() {
        for charged in [
            event("E1", "1.0", "1.0", "why is checkout slow?"),
            event("E2", "2.0", "1.0", "and yesterday?"),
            // Stop outside a thread names no run and is an ordinary message.
            event("E3", "3.0", "3.0", "stop"),
            event("button:regen:1", "button:regen:1", "1.0", ""),
        ] {
            assert!(!exempt(&charged), "{}", charged.event_id);
        }
        for free in [
            event("E4", "4.0", "1.0", "stop"),
            event("E5", "5.0", "1.0", "cancel this run"),
            event("E6", "6.0", "6.0", "stop reading this channel"),
            event(
                "button:0190a000-0000-7000-8000-000000000001",
                "button:1",
                "1.0",
                "",
            ),
            event("button:download:1", "button:download:1", "1.0", ""),
        ] {
            assert!(exempt(&free), "{}", free.event_id);
        }
    }
}
