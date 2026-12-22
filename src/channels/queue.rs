//! Read-only queue view for workspace admins: what is queued or running in
//! each channel, and what the admission budgets refused lately. Identifiers,
//! counts and timings only. Message text and answers are never selected.
use super::*;

/// Individual runs listed after the per-channel counts.
const LISTED: i64 = 200;

#[derive(FromRow)]
struct OpenRun {
    id: Uuid,
    channel: String,
    actor: String,
    stage: String,
    state: String,
    kind: String,
    attempts: i32,
    charged: bool,
    age_ms: i64,
}

fn tally(entry: &mut Value, state: &str, n: i64) {
    entry[state] = json!(entry[state].as_i64().unwrap_or(0) + n);
}

pub(super) async fn overview(
    State(app): State<App>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    if !member(&app, &headers, false).await?.1 {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Only a Hoot admin can view the queue.",
        ));
    }
    let team = &app.config.team_id;
    let generation = app.config.generation;
    // A run is open until it is sent, cancelled or expired. `paused` covers a
    // paused channel and a run admitted under an access scope that has since
    // changed. `stalled` used up its attempts and waits to expire.
    const OPEN: &str = "WITH open AS (
        SELECT r.id, r.channel, r.actor, r.stage, r.attempts, r.budgeted, r.received_at,
          CASE WHEN r.lease_until > now() THEN 'running'
               WHEN r.attempts >= 5 THEN 'stalled'
               WHEN NOT EXISTS (SELECT FROM channel_workspace w WHERE w.active
                    AND (w.team_id,w.generation,w.channel,w.scope_revision)
                      = (r.team_id,r.generation,r.channel,r.scope_revision)) THEN 'paused'
               WHEN r.ready_at > now() OR (r.edit_version = 1 AND r.mcp_ticket IS NULL)
                    THEN 'waiting'
               ELSE 'queued' END AS state,
          CASE WHEN r.scheduled THEN 'scheduled'
               WHEN r.watch_parent IS NOT NULL THEN 'watch'
               WHEN r.edit_of IS NOT NULL THEN 'approval'
               WHEN r.ts LIKE 'button:%' THEN 'button'
               WHEN r.mention THEN 'mention'
               WHEN r.project_reply THEN 'project'
               WHEN r.root = r.ts THEN 'ambient'
               ELSE 'follow_up' END AS kind
        FROM queue_runs r
        WHERE r.team_id=$1 AND r.generation=$2
          AND r.stage IN ('read','send','reconcile') AND r.expires_at > now()
    ) ";
    let counts: Vec<(String, String, i64, i64, Option<i64>)> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "{OPEN} SELECT channel, state, count(*), count(*) FILTER (WHERE budgeted),
            (1000 * extract(epoch FROM now() - min(received_at)))::bigint
         FROM open GROUP BY channel, state"
        )))
        .bind(team)
        .bind(generation)
        .fetch_all(&app.db)
        .await?;
    let runs: Vec<OpenRun> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{OPEN} SELECT id, channel, actor, stage, state, kind, attempts, budgeted AS charged,
            greatest(0, 1000 * extract(epoch FROM now() - received_at))::bigint AS age_ms
         FROM open
         ORDER BY array_position(ARRAY['running','queued','waiting','paused','stalled'], state),
            received_at, id
         LIMIT $3"
    )))
    .bind(team)
    .bind(generation)
    .bind(LISTED + 1)
    .fetch_all(&app.db)
    .await?;
    let refused: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT channel, refusal, count(*) FROM queue_inbox
         WHERE team_id=$1 AND generation=$2 AND refusal IS NOT NULL
           AND received_at > now() - interval '1 hour'
         GROUP BY channel, refusal",
    )
    .bind(team)
    .bind(generation)
    .fetch_all(&app.db)
    .await?;
    let names: BTreeMap<String, String> = sqlx::query_as(
        "SELECT channel, name FROM channel_settings WHERE team_id=$1 AND generation=$2",
    )
    .bind(team)
    .bind(generation)
    .fetch_all(&app.db)
    .await?
    .into_iter()
    .collect();

    const STATES: [&str; 5] = ["running", "queued", "waiting", "paused", "stalled"];
    let blank = |channel: &str| {
        let mut entry = json!({
            "channel": channel,
            "name": names.get(channel),
            "charged": 0,
            "oldest_queued_ms": null,
            "refused_last_hour": 0,
        });
        for state in STATES {
            entry[state] = json!(0);
        }
        entry
    };
    let mut totals = blank("");
    let mut channels: BTreeMap<String, Value> = BTreeMap::new();
    for (channel, state, n, charged, oldest_ms) in counts {
        if !STATES.contains(&state.as_str()) {
            continue;
        }
        let entry = channels
            .entry(channel.clone())
            .or_insert_with(|| blank(&channel));
        for entry in [entry, &mut totals] {
            tally(entry, &state, n);
            tally(entry, "charged", charged);
            if state == "queued" {
                let known = entry["oldest_queued_ms"].as_i64();
                entry["oldest_queued_ms"] = json!(known.max(oldest_ms.map(|ms| ms.max(0))));
            }
        }
    }
    let mut refused_by_reason = json!({"actor_budget": 0, "channel_budget": 0});
    for (channel, reason, n) in refused {
        let entry = channels
            .entry(channel.clone())
            .or_insert_with(|| blank(&channel));
        tally(entry, "refused_last_hour", n);
        tally(&mut totals, "refused_last_hour", n);
        if refused_by_reason.get(&reason).is_some() {
            tally(&mut refused_by_reason, &reason, n);
        }
    }
    if let Some(totals) = totals.as_object_mut() {
        totals.remove("channel");
        totals.remove("name");
        totals.insert("refused_by_reason".into(), refused_by_reason);
    }
    let truncated = runs.len() as i64 > LISTED;
    let runs: Vec<Value> = runs
        .into_iter()
        .take(LISTED as usize)
        .map(|run| {
            json!({
                "id": run.id,
                "reference": crate::telemetry::reference(run.id),
                "channel": run.channel,
                "actor": run.actor,
                "stage": run.stage,
                "state": run.state,
                "kind": run.kind,
                "attempts": run.attempts,
                "charged": run.charged,
                "age_ms": run.age_ms,
            })
        })
        .collect();
    let (member_open_runs, channel_open_runs) = app.config.limits.open_runs();
    Ok(Json(json!({
        "limits": {
            "member_open_runs": member_open_runs,
            "channel_open_runs": channel_open_runs,
        },
        "totals": totals,
        "channels": channels.into_values().collect::<Vec<_>>(),
        "runs": runs,
        "truncated": truncated,
    })))
}
