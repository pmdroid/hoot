use super::*;
use crate::{Job, tools::Invocation};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    channel: String,
    version: Option<String>,
    tools: Option<Vec<String>>,
}

#[derive(sqlx::FromRow)]
struct Current {
    snapshot: String,
    version: Option<Uuid>,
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
        SELECT s.snapshot,p.version,CASE WHEN p.snapshot=s.snapshot THEN p.tools ELSE '{}'::text[] END tools
        FROM s LEFT JOIN channel_action_policy p USING(team_id,generation,channel)")
        .bind(&app.config.team_id).bind(app.config.generation).bind(channel)
        .fetch_optional(db).await?.ok_or_else(stale)
}

async fn save(
    db: &mut sqlx::PgConnection,
    app: &App,
    channel: &str,
    actor: &str,
    cur: &Current,
    tools: &[String],
) -> Result<Uuid, ApiError> {
    let version = Uuid::new_v4();
    let rows=sqlx::query("INSERT INTO channel_action_policy(team_id,generation,channel,actor,snapshot,version,tools)
        VALUES ($1,$2,$3,$4,$5,$6,$7)
        ON CONFLICT(team_id,generation,channel) DO UPDATE SET actor=$4,snapshot=$5,version=$6,tools=$7,updated_at=clock_timestamp()
        WHERE channel_action_policy.version=$8")
        .bind(&app.config.team_id).bind(app.config.generation).bind(channel).bind(actor)
        .bind(&cur.snapshot).bind(version).bind(tools).bind(cur.version).execute(db).await?;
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
    let mut cur = current(&mut tx, &app, channel).await?;
    let w:Workspace=sqlx::query_as("SELECT * FROM channel_workspace WHERE team_id=$1 AND generation=$2 AND channel=$3 AND active")
      .bind(&app.config.team_id).bind(app.config.generation).bind(channel).fetch_one(&mut *tx).await?;
    let mut available = catalog.tools.write_names(&w);
    available.retain(|name| name != "paws/paws_start_work");
    // Individual remote targets come from operator-approved Slack previews,
    // never from a browser-supplied tool name.
    for tool in &cur.tools {
        if tool.matches('/').count() > 1 && !available.contains(tool) {
            available.push(tool.clone())
        }
    }
    if let Some(mut tools) = change.tools {
        tools.sort();
        tools.dedup();
        if change.version.as_deref() != Some(&cur.tag())
            || !tools.iter().all(|k| available.contains(k))
        {
            return Err(stale());
        }
        cur.version = Some(save(&mut tx, &app, channel, &admin.actor, &cur, &tools).await?);
        cur.tools = tools;
    }
    tx.commit().await?;
    Ok(Json(
        json!({"version":cur.tag(),"available":available,"tools":cur.tools}),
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

fn requires_confirmation(call: &Invocation) -> bool {
    // Starting Paws can spend runner capacity and publish code. Keep the
    // requester in the loop even in channels that auto-allow other writes.
    call.plugin == "paws" && call.operation == "create"
}

pub(crate) async fn button(app: &App, j: &Job, call: &Invocation, target: &Value) -> Option<Value> {
    if requires_confirmation(call) || app.tools.watch(call) {
        return None;
    }
    let mut db = app.db.acquire().await.ok()?;
    if !crate::actions::admin(&mut db, j).await.ok()? {
        return None;
    }
    let cur = current(&mut db, app, &j.channel).await.ok()?;
    Some(json!({"version":cur.tag(),"tool":key(call,target)}))
}

pub(crate) async fn remember(
    app: &App,
    j: &Job,
    call: &Invocation,
    button: &Value,
    target: &Value,
) -> Result<(), ApiError> {
    let mut tx = app.db.begin().await?;
    let mut cur = current(&mut tx, app, &j.channel).await?;
    if !crate::actions::admin(&mut tx, j).await?
        || requires_confirmation(call)
        || button["version"] != cur.tag()
        || button["tool"] != key(call, target)
        || app.tools.watch(call)
    {
        return Err(stale());
    }
    cur.tools.push(key(call, target));
    cur.tools.sort();
    cur.tools.dedup();
    save(&mut tx, app, &j.channel, &j.actor, &cur, &cur.tools).await?;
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
        || requires_confirmation(call)
        || app.tools.watch(call)
        || j.watch_parent.is_some()
        || j.edit_of.is_some()
        || j.ts.starts_with("button:")
    {
        return Ok(None);
    }
    let mut tx = app.db.begin().await?;
    let cur = current(&mut tx, app, &j.channel)
        .await
        .map_err(|_| anyhow!("channel unavailable"))?;
    if !cur.tools.contains(&key(call, target)) && !cur.tools.contains(&key(call, &Value::Null)) {
        return Ok(None);
    }
    let live = sqlx::query(
        "SELECT 1 FROM channel_action_policy p JOIN queue_runs r USING(team_id,generation,channel)
        WHERE r.id=$1 AND r.token=$2 AND r.stage='read' AND r.scope_revision=$3 AND p.version=$4
        AND r.received_at>=p.updated_at AND r.lease_until>clock_timestamp() FOR SHARE OF p",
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
