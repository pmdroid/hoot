use super::*;
use crate::{Job, tools::Invocation};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    channel: String,
    version: Option<String>,
    tools: Option<Vec<String>>,
    allow_all: Option<bool>,
    /// Tools that still run without asking once outside content is in the run.
    after_outside: Option<Vec<String>>,
}

#[derive(sqlx::FromRow)]
struct Current {
    snapshot: String,
    version: Option<Uuid>,
    allow_all: bool,
    tools: Vec<String>,
    after_outside: Vec<String>,
}
impl Current {
    fn tag(&self) -> String {
        format!("{}:{}", self.snapshot, self.version.unwrap_or_default())
    }

    /// Whether the channel lets this call run without asking. Once outside
    /// content has entered the run, the tool must also be excepted for that.
    fn allows(&self, keys: &[String], outside: bool) -> bool {
        (self.allow_all || listed(&self.tools, keys))
            && (!outside || listed(&self.after_outside, keys))
    }

    /// [`Self::allows`], noting when only the outside content made it ask.
    fn permits(&self, keys: &[String], outside: bool) -> bool {
        let allowed = self.allows(keys, outside);
        if !allowed && self.allows(keys, false) {
            tracing::info!(
                event = "channel.approvals",
                outcome = "asked",
                reason = "outside_content"
            );
        }
        allowed
    }
}

/// The names an exception for this call can have: its exact remote target
/// first, then the whole tool.
fn keys(call: &Invocation, target: &Value) -> [String; 2] {
    [key(call, target), key(call, &Value::Null)]
}

fn listed(tools: &[String], keys: &[String]) -> bool {
    keys.iter().any(|key| tools.contains(key))
}

/// A `plugin/tool` key or one of its remote targets.
fn covers(names: &[String], key: &str) -> bool {
    names.iter().any(|name| {
        key.strip_prefix(name.as_str())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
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
            CASE WHEN p.snapshot=s.snapshot THEN p.tools ELSE '{}'::text[] END tools,
            CASE WHEN p.snapshot=s.snapshot THEN p.after_outside ELSE '{}'::text[] END after_outside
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

/// Writes the lists in `next` over the saved version it was read at.
async fn save(
    db: &mut sqlx::PgConnection,
    app: &App,
    channel: &str,
    actor: &str,
    next: &Current,
) -> Result<Uuid, ApiError> {
    let version = Uuid::new_v4();
    let rows=sqlx::query("INSERT INTO channel_action_policy(team_id,generation,channel,actor,snapshot,version,allow_all,tools,after_outside)
        VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$10)
        ON CONFLICT(team_id,generation,channel) DO UPDATE SET actor=$4,snapshot=$5,version=$6,allow_all=$7,tools=$8,after_outside=$10,updated_at=clock_timestamp()
        WHERE channel_action_policy.version=$9")
        .bind(&app.config.team_id).bind(app.config.generation).bind(channel).bind(actor)
        .bind(&next.snapshot).bind(version).bind(next.allow_all).bind(&next.tools).bind(next.version)
        .bind(&next.after_outside).execute(db).await?;
    if rows.rows_affected() != 1 {
        return Err(stale());
    }
    tracing::info!(
        event = "channel.approvals",
        outcome = "changed",
        count = next.tools.len()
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
    let base = change.allow_all.is_some() || change.tools.is_some();
    let editing = base || change.after_outside.is_some();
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
    // Paid and delegated tools ask every time. Listing one changes nothing,
    // so the dashboard shows them apart and no exception may name one.
    let always_ask: Vec<String> = catalog
        .tools
        .delegating_names(&w)
        .into_iter()
        .filter(|name| available.contains(name))
        .collect();
    if editing {
        // A request from an older dashboard with just a tool list is an explicit allowlist.
        let allow_all = if base {
            change.allow_all.unwrap_or(false)
        } else {
            cur.allow_all
        };
        let mut tools = if allow_all {
            Vec::new()
        } else if base {
            change.tools.unwrap_or_default()
        } else {
            cur.tools.clone()
        };
        tools.sort();
        tools.dedup();
        // An older dashboard does not send this list and keeps what is saved.
        let named = change.after_outside.is_some();
        let mut after_outside = change
            .after_outside
            .unwrap_or_else(|| cur.after_outside.clone());
        after_outside.sort();
        after_outside.dedup();
        if change.version.as_deref() != Some(&cur.tag())
            || !tools.iter().all(|k| available.contains(k))
            || (named
                && !after_outside
                    .iter()
                    .all(|k| available.contains(k) && !covers(&always_ask, k)))
        {
            return Err(stale());
        }
        // The second exception only narrows the first: it cannot outlive it.
        after_outside.retain(|k| !covers(&always_ask, k) && (allow_all || covers(&tools, k)));
        cur.allow_all = allow_all;
        cur.tools = tools;
        cur.after_outside = after_outside;
        cur.version = Some(save(&mut tx, &app, channel, &admin.actor, &cur).await?);
    }
    tx.commit().await?;
    Ok(Json(json!({
        "version":cur.tag(),"available":available,"always_ask":always_ask,
        "allow_all":cur.allow_all,"tools":cur.tools,"after_outside":cur.after_outside
    })))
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
    if app.tools.watch(call) || call.delegates() {
        return None;
    }
    button_for(app, j, &keys(call, target)).await
}

/// The "always" button of a native MCP write, under the same rules.
pub(crate) async fn native_button(app: &App, j: &Job, target: &Value) -> Option<Value> {
    button_for(app, j, &[target["key"].as_str()?.to_owned()]).await
}

/// The "always" button of the personal Linear handoff, under the same rules.
pub(crate) async fn handoff_button(app: &App, j: &Job) -> Option<Value> {
    button_for(
        app,
        j,
        &[super::personal_oauth::handoff::POLICY_KEY.to_owned()],
    )
    .await
}

async fn button_for(app: &App, j: &Job, keys: &[String]) -> Option<Value> {
    let mut db = app.db.acquire().await.ok()?;
    if !crate::actions::admin(&mut db, j).await.ok()? {
        return None;
    }
    let cur = current(&mut db, app, &j.channel).await.ok()?;
    // A tool that is already excepted asked because of outside content. Only
    // the dashboard can except it for that, so offer nothing that does not help.
    (!cur.allow_all && !listed(&cur.tools, keys))
        .then(|| json!({"version":cur.tag(),"tool":keys[0]}))
}

pub(crate) async fn remember(
    app: &App,
    j: &Job,
    call: &Invocation,
    button: &Value,
    target: &Value,
) -> Result<(), ApiError> {
    if app.tools.watch(call) || call.delegates() {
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
    cur.allow_all = false;
    save(&mut tx, app, &j.channel, &j.actor, &cur).await?;
    tx.commit().await?;
    Ok(())
}

/// A receipt lets the write run in the same turn. `None` asks the requester.
/// `outside` is the host's mark that content the requester did not type has
/// entered the run. Paid and delegated calls never get a receipt.
pub(crate) async fn reserve(
    app: &App,
    j: &Job,
    call: &Invocation,
    target: &Value,
    outside: bool,
) -> anyhow::Result<Option<Uuid>> {
    if !call.writes
        || call.delegates()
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
    if !cur.permits(&keys(call, target), outside) {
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
/// (plugin) writes exempts a native write. `outside` narrows the exceptions
/// exactly as it does for a plugin write. The run's reservation makes it at
/// most one attempt.
pub(crate) async fn reserve_native(
    app: &App,
    j: &Job,
    call: &crate::tools::NativeWrite,
    target: &Value,
    outside: bool,
) -> anyhow::Result<Option<Uuid>> {
    if j.scheduled || j.watch_parent.is_some() || j.edit_of.is_some() || j.ts.starts_with("button:")
    {
        return Ok(None);
    }
    let key = target["key"]
        .as_str()
        .context("native write key")?
        .to_owned();
    let mut tx = app.db.begin().await?;
    lock_channel(&mut tx, app, &j.channel, false)
        .await
        .map_err(|_| anyhow!("channel unavailable"))?;
    let cur = current(&mut tx, app, &j.channel)
        .await
        .map_err(|_| anyhow!("channel unavailable"))?;
    let exempted = cur.version.is_some() && cur.tools.contains(&key);
    if !exempted || !cur.permits(std::slice::from_ref(&key), outside) {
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
    outside: bool,
) -> anyhow::Result<Option<Uuid>> {
    if j.scheduled
        || j.watch_parent.is_some()
        || j.edit_of.is_some()
        || j.ts.starts_with("button:")
        || !super::personal_oauth::handoff::configured_channel(app, &j.channel)
    {
        return Ok(None);
    }
    let key = [super::personal_oauth::handoff::POLICY_KEY.to_owned()];
    let mut tx = app.db.begin().await?;
    lock_channel(&mut tx, app, &j.channel, false)
        .await
        .map_err(|_| anyhow!("channel unavailable"))?;
    let cur = current(&mut tx, app, &j.channel)
        .await
        .map_err(|_| anyhow!("channel unavailable"))?;
    if !cur.permits(&key, outside) {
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

#[cfg(test)]
#[test]
fn a_native_write_asks_unless_its_exact_key_is_exempted() {
    let key = ["native-mcp/approval/create_note".to_owned()];
    let mut cur = Current {
        snapshot: String::new(),
        version: None,
        allow_all: false,
        tools: Vec::new(),
        after_outside: Vec::new(),
    };
    // A channel without a saved policy, and an exception for another approval.
    assert!(!cur.permits(&key, false));
    cur.tools = vec!["native-mcp/earlier/create_note".into()];
    assert!(!cur.permits(&key, false));
    // An exception alone ends once outside content has entered the run.
    cur.tools = key.to_vec();
    assert!(cur.permits(&key, false));
    assert!(!cur.permits(&key, true));
    cur.after_outside = key.to_vec();
    assert!(cur.permits(&key, true));
}
