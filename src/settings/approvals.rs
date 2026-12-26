//! A channel's write setting: off, ask first or allow. It never grants
//! access. A write still needs the channel's grant for its connection.
use super::*;
use crate::{Job, tools::Invocation};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Writes {
    Off,
    /// The requester confirms every write.
    Ask,
    /// Writes run without asking, also after the run has read something.
    Allow,
}

impl Writes {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Ask => "ask",
            Self::Allow => "allow",
        }
    }
}

impl std::str::FromStr for Writes {
    type Err = anyhow::Error;
    fn from_str(raw: &str) -> anyhow::Result<Self> {
        Ok(match raw {
            "off" => Self::Off,
            "ask" => Self::Ask,
            "allow" => Self::Allow,
            _ => anyhow::bail!("unknown write setting"),
        })
    }
}

/// How one write of a channel that has writes on is decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rule {
    /// The channel decides.
    Channel,
    /// The server calls it destructive: ask even where writes are allowed.
    Ask,
    /// An admin set this tool to run without asking.
    Always,
}

pub(super) fn runs(writes: Writes, rule: Rule) -> bool {
    match (writes, rule) {
        (Writes::Off, _) | (_, Rule::Ask) => false,
        (_, Rule::Always) => true,
        (writes, Rule::Channel) => writes == Writes::Allow,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    channel: String,
    writes: Option<Writes>,
}

/// Reads the setting and keeps it from changing until the caller commits.
async fn current(
    db: &mut sqlx::PgConnection,
    app: &App,
    channel: &str,
) -> Result<Writes, ApiError> {
    let writes: String = sqlx::query_scalar(
        "SELECT c.writes FROM channel_settings c JOIN workspace w USING(team_id,generation)
         WHERE c.team_id=$1 AND c.generation=$2 AND c.channel=$3 AND c.active AND w.active
         FOR SHARE OF c",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(channel)
    .fetch_optional(db)
    .await?
    .ok_or_else(stale)?;
    Ok(writes.parse()?)
}

pub(super) async fn configure(
    State(app): State<App>,
    headers: HeaderMap,
    body: Body<Change>,
) -> Response {
    let admin = auth::require(&app, &headers, true).await?;
    let change = parse(body)?;
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &admin).await?;
    if let Some(writes) = change.writes {
        let changed = sqlx::query(
            "UPDATE channel_settings SET writes=$4
             WHERE team_id=$1 AND generation=$2 AND channel=$3 AND active AND writes<>$4",
        )
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .bind(&change.channel)
        .bind(writes.as_str())
        .execute(&mut *tx)
        .await?;
        if changed.rows_affected() == 1 {
            audit(
                &mut tx,
                &app.config.team_id,
                &admin.actor,
                &format!("settings.writes.{}.{}", writes.as_str(), change.channel),
            )
            .await?;
            tracing::info!(
                event = "channel.writes",
                outcome = "changed",
                writes = writes.as_str()
            );
        }
    }
    let writes = current(&mut tx, &app, &change.channel).await?;
    tx.commit().await?;
    Ok(Json(json!({"writes":writes})))
}

fn eligible(j: &Job) -> bool {
    !(j.scheduled || j.watch_parent.is_some() || j.edit_of.is_some() || j.ts.starts_with("button:"))
}

/// Whether this person called Hoot by name in this thread. Hoot also reads
/// messages nobody addressed to it, and may offer a change there. Such a
/// change always waits for the person, whatever the channel or tool allows.
async fn called(db: &mut sqlx::PgConnection, j: &Job) -> anyhow::Result<bool> {
    Ok(j.mention
        || sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM queue_runs r JOIN queue_runs p
               USING(team_id,generation,channel,root,actor)
             WHERE r.id=$1 AND p.mention AND p.watch_parent IS NULL AND p.cutoff<r.cutoff)",
        )
        .bind(j.id)
        .fetch_one(db)
        .await?)
}

/// A receipt lets the write run in the same turn. `None` asks the requester.
/// Paid and delegated calls never get a receipt.
pub(crate) async fn reserve(
    app: &App,
    j: &Job,
    call: &Invocation,
    rule: Rule,
) -> anyhow::Result<Option<Uuid>> {
    if !call.writes || call.delegates() || app.tools.watch(call) || !eligible(j) {
        return Ok(None);
    }
    let mut tx = app.db.begin().await?;
    if !permitted(&mut tx, app, j, rule).await? {
        return Ok(None);
    }
    let live = sqlx::query(
        "SELECT 1 FROM queue_runs r
        JOIN channel_workspace w USING(team_id,generation,channel,scope_revision)
        WHERE r.id=$1 AND r.token=$2 AND r.stage='read' AND r.scope_revision=$3 AND w.active
        AND r.lease_until>clock_timestamp()
        AND EXISTS(SELECT FROM jsonb_array_elements(w.grants) g WHERE g->>'plugin'=$4
            AND g->>'operation'='write' AND (g->>'approved')::boolean
            AND r.grants @> jsonb_build_array(g))
        FOR SHARE OF r",
    )
    .bind(j.id)
    .bind(j.token)
    .bind(j.scope_revision)
    .bind(&call.plugin)
    .fetch_optional(&mut *tx)
    .await?;
    if live.is_none() {
        return Ok(None);
    }
    receipt(tx, j, &serde_json::to_vec(call)?).await.map(Some)
}

/// The native MCP counterpart of [`reserve`].
pub(crate) async fn reserve_native(
    app: &App,
    j: &Job,
    call: &crate::tools::NativeWrite,
    rule: Rule,
) -> anyhow::Result<Option<Uuid>> {
    if !eligible(j) {
        return Ok(None);
    }
    let mut tx = app.db.begin().await?;
    if !permitted(&mut tx, app, j, rule).await? {
        return Ok(None);
    }
    let live = sqlx::query(
        "SELECT 1 FROM queue_runs r
        JOIN channel_workspace w USING(team_id,generation,channel,scope_revision)
        WHERE r.id=$1 AND r.token=$2 AND r.stage='read' AND r.scope_revision=$3 AND w.active
        AND r.lease_until>clock_timestamp()
        AND EXISTS(SELECT FROM public.hoot_native_mcp_live_write($1,$2,$4,false))
        FOR SHARE OF r",
    )
    .bind(j.id)
    .bind(j.token)
    .bind(j.scope_revision)
    .bind(call.grant)
    .fetch_optional(&mut *tx)
    .await?;
    if live.is_none() {
        return Ok(None);
    }
    receipt(tx, j, &serde_json::to_vec(call)?).await.map(Some)
}

async fn permitted(
    db: &mut sqlx::PgConnection,
    app: &App,
    j: &Job,
    rule: Rule,
) -> anyhow::Result<bool> {
    let writes = current(db, app, &j.channel)
        .await
        .map_err(|_| anyhow!("channel unavailable"))?;
    Ok(runs(writes, rule) && called(db, j).await?)
}

/// The run's reservation makes the write at most one attempt.
async fn receipt(
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    j: &Job,
    call: &[u8],
) -> anyhow::Result<Uuid> {
    let receipt = Uuid::new_v4();
    let rows = sqlx::query(
        "INSERT INTO channel_action_runs(run_id,fingerprint,receipt)
         VALUES($1,sha256($2),$3) ON CONFLICT DO NOTHING",
    )
    .bind(j.id)
    .bind(call)
    .bind(receipt)
    .execute(&mut *tx)
    .await?;
    ensure!(rows.rows_affected() == 1, "already attempted");
    tx.commit().await?;
    Ok(receipt)
}

#[cfg(test)]
#[test]
fn the_channel_decides_unless_the_tool_has_its_own_rule() {
    use {Rule::*, Writes::*};
    for (writes, rule, expected) in [
        (Off, Channel, false),
        (Off, Always, false),
        (Writes::Ask, Channel, false),
        (Writes::Ask, Always, true),
        (Allow, Channel, true),
        (Allow, Always, true),
        (Allow, Rule::Ask, false),
    ] {
        assert_eq!(runs(writes, rule), expected, "{writes:?} {rule:?}");
    }
}
