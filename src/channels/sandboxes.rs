//! Read-only view of the running sandbox VMs for workspace admins: whose each
//! one is, how long it may still run and what it uses. Identifiers and
//! figures only. Commands, output and preview links are never selected.
use super::*;
use crate::sandbox::stats::{FRESH, Stats};

/// VMs listed. A host runs a handful at once.
const LISTED: i64 = 200;

#[derive(FromRow)]
struct Row {
    vm_id: Uuid,
    host: String,
    channel: String,
    channel_name: Option<String>,
    actor: Option<String>,
    background: bool,
    mode: String,
    state: String,
    age_ms: i64,
    stats: Option<Value>,
    /// Since the last sample, or since the start when there was none.
    silent_ms: i64,
}

pub(super) async fn overview(
    State(app): State<App>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    if !member(&app, &headers, false).await?.1 {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Only a Hoot admin can view the sandboxes.",
        ));
    }
    let mut rows: Vec<Row> = sqlx::query_as(
        "SELECT v.vm_id, v.host, v.channel, c.name AS channel_name,
            coalesce(j.actor, r.actor) AS actor, j.id IS NOT NULL AS background,
            v.mode, v.state, v.stats,
            greatest(0, 1000 * extract(epoch FROM clock_timestamp() - v.started_at))::bigint
                AS age_ms,
            greatest(0, 1000 * extract(epoch FROM
                clock_timestamp() - coalesce(v.stats_at, v.started_at)))::bigint AS silent_ms
         FROM sandbox_vms v
         LEFT JOIN queue_runs r ON r.id=v.run_id
         LEFT JOIN implementer_jobs j ON j.id=v.run_id
         LEFT JOIN channel_settings c
            ON (c.team_id,c.generation,c.channel)=(v.team_id,v.generation,v.channel)
         WHERE v.team_id=$1 AND v.generation=$2 AND v.state<>'stopped'
         ORDER BY v.started_at, v.vm_id LIMIT $3",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(LISTED + 1)
    .fetch_all(&app.db)
    .await?;
    let truncated = rows.len() as i64 > LISTED;
    rows.truncate(LISTED as usize);
    let now = chrono::Utc::now();
    let left = |at: chrono::DateTime<chrono::Utc>| (at - now).num_milliseconds().max(0);
    let sandboxes: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            let reporting = u128::try_from(row.silent_ms).unwrap_or(0) <= FRESH.as_millis();
            // Old figures would look like current ones. During an upgrade the
            // other process may also write a sample this one cannot read.
            let stats = row
                .stats
                .filter(|_| reporting)
                .and_then(|stats| serde_json::from_value::<Stats>(stats).ok());
            let preview = stats.as_ref().and_then(|s| s.preview);
            json!({
                "id": row.vm_id,
                "host": row.host,
                "channel": row.channel,
                "channel_name": row.channel_name,
                "actor": row.actor,
                "kind": match (&preview, row.background) {
                    (Some(_), _) => "preview",
                    (None, true) => "implementer",
                    (None, false) => "chat",
                },
                "mode": row.mode,
                "state": row.state,
                "reporting": reporting,
                "age_ms": row.age_ms,
                "left_ms": stats
                    .as_ref()
                    .map(|s| left(preview.map_or(s.ends_at, |p| p.ends_at.min(s.ends_at)))),
                "idle_left_ms": preview.map(|p| left(p.idle_ends_at)),
                "vcpus": stats.as_ref().and_then(|s| s.vcpus),
                "cpu_percent": stats.as_ref().and_then(|s| s.cpu_percent),
                "memory_bytes": stats.as_ref().and_then(|s| s.memory_bytes),
                "memory_limit_bytes": stats.as_ref().and_then(|s| s.memory_limit_bytes),
                "disk_bytes": stats.as_ref().and_then(|s| s.disk_bytes),
                "disk_limit_bytes": stats.as_ref().and_then(|s| s.disk_limit_bytes),
            })
        })
        .collect();
    Ok(Json(
        json!({ "sandboxes": sandboxes, "truncated": truncated }),
    ))
}
