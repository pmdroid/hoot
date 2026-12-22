use super::*;
use crate::{Job, tools::Invocation};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    channel: String,
    version: Option<String>,
    tools: Option<Vec<String>>,
    allow_all: Option<bool>,
}

#[derive(sqlx::FromRow)]
struct Current {
    snapshot: String,
    version: Option<Uuid>,
    allow_all: bool,
    tools: Vec<String>,
}
impl Current {
    fn tag(&self) -> String {
        format!("{}:{}", self.snapshot, self.version.unwrap_or_default())
    }
}

async fn current(
    db: &mut sqlx::PgConnection,
    app: &App,
    channel: &str,
) -> Result<Current, ApiError> {
    sqlx::query_as("WITH s AS (
        SELECT w.team_id,w.generation,w.channel,encode(sha256(convert_to(jsonb_build_array(
          w.scope_revision,w.grants,(SELECT jsonb_object_agg(i.plugin_id,i.revision)
            FROM plugin_installations i WHERE i.team_id=w.team_id AND i.state='enabled'
            AND EXISTS(SELECT FROM jsonb_array_elements(w.grants) g WHERE g->>'plugin'=i.plugin_id)))::text,'UTF8')),'hex') snapshot
        FROM channel_workspace w WHERE w.team_id=$1 AND w.generation=$2 AND w.channel=$3 AND w.active)
        SELECT s.snapshot,p.version,coalesce(p.allow_all,false) allow_all,
            CASE WHEN p.snapshot=s.snapshot THEN p.tools ELSE '{}'::text[] END tools
        FROM s LEFT JOIN channel_action_policy p USING(team_id,generation,channel)")
        .bind(&app.config.team_id).bind(app.config.generation).bind(channel)
        .fetch_optional(db).await?.ok_or_else(stale)
}

// Serialize policy edits and auto-write reservations even before a policy row exists.
async fn lock_channel(
    db: &mut sqlx::PgConnection,
    app: &App,
    channel: &str,
    edit: bool,
) -> Result<(), ApiError> {
    let query = if edit {
        "SELECT 1 FROM channel_settings WHERE team_id=$1 AND generation=$2 AND channel=$3 FOR UPDATE"
    } else {
        "SELECT 1 FROM channel_settings WHERE team_id=$1 AND generation=$2 AND channel=$3 FOR SHARE"
    };
    sqlx::query(query)
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .bind(channel)
        .fetch_optional(db)
        .await?
        .ok_or_else(stale)?;
    Ok(())
}

async fn save(
    db: &mut sqlx::PgConnection,
    app: &App,
    channel: &str,
    actor: &str,
    cur: &Current,
    allow_all: bool,
    tools: &[String],
) -> Result<Uuid, ApiError> {
    let version = Uuid::new_v4();
    let rows=sqlx::query("INSERT INTO channel_action_policy(team_id,generation,channel,actor,snapshot,version,allow_all,tools)
        VALUES ($1,$2,$3,$4,$5,$6,$7,$8)
        ON CONFLICT(team_id,generation,channel) DO UPDATE SET actor=$4,snapshot=$5,version=$6,allow_all=$7,tools=$8,updated_at=clock_timestamp()
        WHERE channel_action_policy.version=$9")
        .bind(&app.config.team_id).bind(app.config.generation).bind(channel).bind(actor)
        .bind(&cur.snapshot).bind(version).bind(allow_all).bind(tools).bind(cur.version).execute(db).await?;
    if rows.rows_affected() != 1 {
        return Err(stale());
    }
    tracing::info!(
        event = "channel.approvals",
        outcome = "changed",
        count = tools.len()
    );
    Ok(version)
}

pub(super) async fn configure(
    State(app): State<App>,
    headers: HeaderMap,
    body: Body<Change>,
) -> Response {
    let admin = auth::require(&app, &headers, true).await?;
    let change = parse(body)?;
    let channel = &change.channel;
    let catalog = crate::registry::load(&app, None).await?;
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &admin).await?;
    let editing = change.allow_all.is_some() || change.tools.is_some();
    if editing {
        lock_channel(&mut tx, &app, channel, true).await?;
    }
    let mut cur = current(&mut tx, &app, channel).await?;
    let w:Workspace=sqlx::query_as("SELECT * FROM channel_workspace WHERE team_id=$1 AND generation=$2 AND channel=$3 AND active")
      .bind(&app.config.team_id).bind(app.config.generation).bind(channel).fetch_one(&mut *tx).await?;
    let mut available = catalog.tools.write_names(&w);
    // Approved native MCP writes of a grant whose write switch is on.
    for key in super::native_mcp_channel::write_keys(&app, channel).await {
        if !available.contains(&key) {
            available.push(key);
        }
    }
    // The host-owned personal Linear handoff, in its configured channel.
    let handoff = super::personal_oauth::handoff::POLICY_KEY.to_owned();
    if super::personal_oauth::handoff::configured_channel(&app, channel)
        && !available.contains(&handoff)
    {
        available.push(handoff);
    }
    // Individual remote targets come from operator-approved Slack previews,
    // never from a browser-supplied tool name.
    for tool in &cur.tools {
        if tool.matches('/').count() > 1 && !available.contains(tool) {
            available.push(tool.clone())
        }
    }
    if editing {
        // A request from an older dashboard with just a tool list is an explicit allowlist.
        let allow_all = change.allow_all.unwrap_or(false);
        let mut tools = if allow_all {
            Vec::new()
        } else {
            change.tools.unwrap_or_default()
        };
        tools.sort();
        tools.dedup();
        if change.version.as_deref() != Some(&cur.tag())
            || !tools.iter().all(|k| available.contains(k))
        {
            return Err(stale());
        }
        cur.version = Some(
            save(
                &mut tx,
                &app,
                channel,
                &admin.actor,
                &cur,
                allow_all,
                &tools,
            )
            .await?,
        );
        cur.allow_all = allow_all;
        cur.tools = tools;
    }
    tx.commit().await?;
    Ok(Json(
        json!({"version":cur.tag(),"available":available,"allow_all":cur.allow_all,"tools":cur.tools}),
    ))
}

fn key(call: &Invocation, target: &Value) -> String {
    let mut path = format!("{}/{}", call.plugin, call.tool);
    for name in ["remote", "inner"]
        .iter()
        .filter_map(|k| target[*k].as_str())
    {
        path.push('/');
        path.push_str(name);
    }
    path
}

pub(crate) async fn button(app: &App, j: &Job, call: &Invocation, target: &Value) -> Option<Value> {
    if app.tools.watch(call) {
        return None;
    }
    button_for(app, j, key(call, target)).await
}

/// The "always" button of a native MCP write, under the same rules.
pub(crate) async fn native_button(app: &App, j: &Job, target: &Value) -> Option<Value> {
    button_for(app, j, target["key"].as_str()?.to_owned()).await
}

/// The "always" button of the personal Linear handoff, under the same rules.
pub(crate) async fn handoff_button(app: &App, j: &Job) -> Option<Value> {
    button_for(
        app,
        j,
        super::personal_oauth::handoff::POLICY_KEY.to_owned(),
    )
    .await
}

async fn button_for(app: &App, j: &Job, key: String) -> Option<Value> {
    let mut db = app.db.acquire().await.ok()?;
    if !crate::actions::admin(&mut db, j).await.ok()? {
        return None;
    }
    let cur = current(&mut db, app, &j.channel).await.ok()?;
    (!cur.allow_all).then(|| json!({"version":cur.tag(),"tool":key}))
}

pub(crate) async fn remember(
    app: &App,
    j: &Job,
    call: &Invocation,
    button: &Value,
    target: &Value,
) -> Result<(), ApiError> {
    if app.tools.watch(call) {
        return Err(stale());
    }
    remember_key(app, j, button, key(call, target)).await
}

/// Save a native write's "always" press as a channel exception.
pub(crate) async fn remember_native(
    app: &App,
    j: &Job,
    button: &Value,
    target: &Value,
) -> Result<(), ApiError> {
    let key = target["key"].as_str().ok_or_else(stale)?;
    remember_key(app, j, button, key.to_owned()).await
}

/// Save a personal Linear handoff's "always" press as a channel exception.
pub(crate) async fn remember_handoff(app: &App, j: &Job, button: &Value) -> Result<(), ApiError> {
    remember_key(
        app,
        j,
        button,
        super::personal_oauth::handoff::POLICY_KEY.to_owned(),
    )
    .await
}

async fn remember_key(app: &App, j: &Job, button: &Value, key: String) -> Result<(), ApiError> {
    let mut tx = app.db.begin().await?;
    lock_channel(&mut tx, app, &j.channel, true).await?;
    let mut cur = current(&mut tx, app, &j.channel).await?;
    if !crate::actions::admin(&mut tx, j).await?
        || cur.allow_all
        || button["version"] != cur.tag()
        || button["tool"] != key
    {
        return Err(stale());
    }
    cur.tools.push(key);
    cur.tools.sort();
    cur.tools.dedup();
    save(&mut tx, app, &j.channel, &j.actor, &cur, false, &cur.tools).await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn reserve(
    app: &App,
    j: &Job,
    call: &Invocation,
    target: &Value,
) -> anyhow::Result<Option<Uuid>> {
    if !call.writes
        || app.tools.watch(call)
        || j.scheduled
        || j.watch_parent.is_some()
        || j.edit_of.is_some()
        || j.ts.starts_with("button:")
    {
        return Ok(None);
    }
    let mut tx = app.db.begin().await?;
    lock_channel(&mut tx, app, &j.channel, false)
        .await
        .map_err(|_| anyhow!("channel unavailable"))?;
    let cur = current(&mut tx, app, &j.channel)
        .await
        .map_err(|_| anyhow!("channel unavailable"))?;
    if !cur.allow_all
        && !cur.tools.contains(&key(call, target))
        && !cur.tools.contains(&key(call, &Value::Null))
    {
        return Ok(None);
    }
    let live = sqlx::query(
        "SELECT 1 FROM queue_runs r
        JOIN channel_workspace w USING(team_id,generation,channel,scope_revision)
        LEFT JOIN channel_action_policy p USING(team_id,generation,channel)
        WHERE r.id=$1 AND r.token=$2 AND r.stage='read' AND r.scope_revision=$3 AND w.active
        AND p.version IS NOT DISTINCT FROM $4
        AND (p.updated_at IS NULL OR r.received_at>=p.updated_at) AND r.lease_until>clock_timestamp()
        AND EXISTS(SELECT FROM jsonb_array_elements(w.grants) g WHERE g->>'plugin'=$5
            AND g->>'operation'='write' AND (g->>'approved')::boolean
            AND r.grants @> jsonb_build_array(g))
        FOR SHARE OF r",
    )
    .bind(j.id)
    .bind(j.token)
    .bind(j.scope_revision)
    .bind(cur.version)
    .bind(&call.plugin)
    .fetch_optional(&mut *tx)
    .await?;
    if live.is_none() {
        return Ok(None);
    }
    let receipt = Uuid::new_v4();
    let rows=sqlx::query("INSERT INTO channel_action_runs(run_id,fingerprint,receipt) VALUES($1,sha256($2),$3) ON CONFLICT DO NOTHING")
        .bind(j.id).bind(serde_json::to_vec(call)?).bind(receipt).execute(&mut *tx).await?;
    ensure!(rows.rows_affected() == 1, "already attempted");
    tx.commit().await?;
    Ok(Some(receipt))
}

/// The native MCP counterpart of [`reserve`], with confirmation as the
/// default: an approved native write runs without the requester's
/// confirmation only where the channel's saved write policy lists its exact
/// key. Neither a channel that never saved a policy nor one that allows all
/// (plugin) writes exempts a native write. The run's reservation makes it at
/// most one attempt.
pub(crate) async fn reserve_native(
    app: &App,
    j: &Job,
    call: &crate::tools::NativeWrite,
    target: &Value,
) -> anyhow::Result<Option<Uuid>> {
    if j.scheduled || j.watch_parent.is_some() || j.edit_of.is_some() || j.ts.starts_with("button:")
    {
        return Ok(None);
    }
    let key = target["key"].as_str().context("native write key")?;
    let mut tx = app.db.begin().await?;
    lock_channel(&mut tx, app, &j.channel, false)
        .await
        .map_err(|_| anyhow!("channel unavailable"))?;
    let cur = current(&mut tx, app, &j.channel)
        .await
        .map_err(|_| anyhow!("channel unavailable"))?;
    if cur.version.is_none() || !cur.tools.iter().any(|tool| tool == key) {
        return Ok(None);
    }
    let live = sqlx::query(
        "SELECT 1 FROM queue_runs r
        JOIN channel_workspace w USING(team_id,generation,channel,scope_revision)
        LEFT JOIN channel_action_policy p USING(team_id,generation,channel)
        WHERE r.id=$1 AND r.token=$2 AND r.stage='read' AND r.scope_revision=$3 AND w.active
        AND p.version IS NOT DISTINCT FROM $4
        AND (p.updated_at IS NULL OR r.received_at>=p.updated_at) AND r.lease_until>clock_timestamp()
        AND EXISTS(SELECT FROM public.hoot_native_mcp_live_write($1,$2,$5,false))
        FOR SHARE OF r",
    )
    .bind(j.id)
    .bind(j.token)
    .bind(j.scope_revision)
    .bind(cur.version)
    .bind(call.grant)
    .fetch_optional(&mut *tx)
    .await?;
    if live.is_none() {
        return Ok(None);
    }
    let receipt = Uuid::new_v4();
    let rows=sqlx::query("INSERT INTO channel_action_runs(run_id,fingerprint,receipt) VALUES($1,sha256($2),$3) ON CONFLICT DO NOTHING")
        .bind(j.id).bind(serde_json::to_vec(call)?).bind(receipt).execute(&mut *tx).await?;
    ensure!(rows.rows_affected() == 1, "already attempted");
    tx.commit().await?;
    Ok(Some(receipt))
}

/// The personal Linear handoff counterpart of [`reserve`]. The same channel
/// write policy decides whether it may run without the requester's
/// confirmation, and the run's reservation makes it at most one attempt.
/// The write still runs only as the requester's own linked account.
pub(crate) async fn reserve_handoff(
    app: &App,
    j: &Job,
    call: &crate::tools::Handoff,
) -> anyhow::Result<Option<Uuid>> {
    if j.scheduled
        || j.watch_parent.is_some()
        || j.edit_of.is_some()
        || j.ts.starts_with("button:")
        || !super::personal_oauth::handoff::configured_channel(app, &j.channel)
    {
        return Ok(None);
    }
    let key = super::personal_oauth::handoff::POLICY_KEY;
    let mut tx = app.db.begin().await?;
    lock_channel(&mut tx, app, &j.channel, false)
        .await
        .map_err(|_| anyhow!("channel unavailable"))?;
    let cur = current(&mut tx, app, &j.channel)
        .await
        .map_err(|_| anyhow!("channel unavailable"))?;
    if !cur.allow_all && !cur.tools.iter().any(|tool| tool == key) {
        return Ok(None);
    }
    let live = sqlx::query(
        "SELECT 1 FROM queue_runs r
        JOIN channel_workspace w USING(team_id,generation,channel,scope_revision)
        LEFT JOIN channel_action_policy p USING(team_id,generation,channel)
        WHERE r.id=$1 AND r.token=$2 AND r.stage='read' AND r.scope_revision=$3 AND w.active
        AND p.version IS NOT DISTINCT FROM $4
        AND (p.updated_at IS NULL OR r.received_at>=p.updated_at) AND r.lease_until>clock_timestamp()
        FOR SHARE OF r",
    )
    .bind(j.id)
    .bind(j.token)
    .bind(j.scope_revision)
    .bind(cur.version)
    .fetch_optional(&mut *tx)
    .await?;
    if live.is_none() {
        return Ok(None);
    }
    let receipt = Uuid::new_v4();
    let rows=sqlx::query("INSERT INTO channel_action_runs(run_id,fingerprint,receipt) VALUES($1,sha256($2),$3) ON CONFLICT DO NOTHING")
        .bind(j.id).bind(serde_json::to_vec(call)?).bind(receipt).execute(&mut *tx).await?;
    ensure!(rows.rows_affected() == 1, "already attempted");
    tx.commit().await?;
    Ok(Some(receipt))
}
