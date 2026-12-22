//! Bundled plugins that a newer build no longer compiles in.
//!
//! An installation keeps its rows (version, history, settings, sealed
//! credentials and channel grants) when its bundle leaves the build. Nothing
//! here copies those into a native MCP connection or deletes them on its own:
//! startup only disables the installation so no run, pin or grant can use it,
//! and an admin decides when to uninstall it and delete what it stored.
//!
//! An entry in `retired.json` takes effect only while its id is not compiled in.
use super::*;
use crate::{ApiError, auth};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};

/// A bundled plugin that moved to a native MCP connection.
#[derive(Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Retired {
    pub id: &'static str,
    pub name: &'static str,
    /// The starter id in `src/settings/mcp-starters.json`.
    pub starter: &'static str,
}

/// Retired bundle id, display name and replacement starter. Kept as data next
/// to the starter directory so host code names no provider.
static TABLE: LazyLock<Vec<Retired>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("retired.json")).expect("valid retired bundle table")
});

/// Tests need a listed id that this build does not compile in.
#[cfg(test)]
pub(crate) const FIXTURE: Retired = Retired {
    id: "retired_fixture",
    name: "Retired fixture",
    starter: "exa",
};

fn entries() -> impl Iterator<Item = &'static Retired> {
    let fixture: &'static [Retired] = {
        #[cfg(test)]
        {
            std::slice::from_ref(&FIXTURE)
        }
        #[cfg(not(test))]
        {
            &[]
        }
    };
    TABLE.iter().chain(fixture)
}

/// Listed ids stay reserved, even after uninstall, so an archive cannot take
/// over a retired bundle's identity and its retained history.
pub(super) fn listed(id: &str) -> bool {
    entries().any(|r| r.id == id)
}

fn compiled(id: &str) -> bool {
    DEFAULTS.contains_key(id)
}

/// The replacement for a listed bundle that this build no longer compiles in.
pub(crate) fn retired(id: &str) -> Option<&'static Retired> {
    entries().find(|r| r.id == id).filter(|r| !compiled(r.id))
}

/// Disable every enabled embedded installation whose bundle is not in this
/// build. This also covers an embedded id missing from `retired.json`, which would
/// otherwise fail snapshot validation and keep Hoot from starting. Disabling
/// stops new runs from pinning it, invalidates existing pins (new epoch) and
/// keeps settings, credentials and channel grants for the admin to remove.
pub(super) async fn reconcile(tx: &mut Tx<'_>, team: &str) -> Result<()> {
    let enabled: Vec<(String, i64)> = sqlx::query_as(
        "SELECT i.plugin_id,i.revision FROM plugin_installations i
         JOIN plugin_versions v USING(team_id,plugin_id,digest)
         WHERE i.team_id=$1 AND i.state='enabled' AND v.source='embedded'
         ORDER BY i.plugin_id FOR UPDATE OF i",
    )
    .bind(team)
    .fetch_all(&mut **tx)
    .await?;
    for (id, revision) in enabled.into_iter().filter(|(id, _)| !compiled(id)) {
        let v = sqlx::query_as::<_, Version>(
            "SELECT v.* FROM plugin_versions v JOIN plugin_installations i USING(team_id,plugin_id,digest)
             WHERE i.team_id=$1 AND i.plugin_id=$2",
        )
        .bind(team)
        .bind(&id)
        .fetch_one(&mut **tx)
        .await?;
        let next = revision.checked_add(1).context("revision overflow")?;
        record(
            tx,
            team,
            &v,
            Change {
                revision: next,
                epoch: next,
                state: "disabled",
                action: "retire",
                actor: "system",
                reviewed: true,
            },
        )
        .await?;
        tracing::warn!(
            event = "plugin.registry",
            outcome = "retired",
            plugin = %id,
            replacement = retired(&id).map(|r| r.starter),
            "bundled plugin is not in this build; disabled until an admin uninstalls it"
        );
    }
    Ok(())
}

/// What an uninstall deletes: the stored settings, sealed credentials, OAuth
/// clients and pending authorizations, and the channel grants. Version,
/// history, audit and write receipts are kept. Personal grants belong to the
/// people who made them and keep their own disconnect path.
const STORED: &[&str] = &[
    "plugin_credentials WHERE team_id=$1 AND plugin_id IN ($2, $2 || ':settings')",
    "plugin_settings WHERE team_id=$1 AND plugin_id=$2",
    "plugin_grants WHERE team_id=$1 AND plugin_id=$2",
    "plugin_oauth_clients WHERE team_id=$1 AND plugin_id=$2",
    "plugin_oauth_state WHERE team_id=$1 AND plugin_id=$2",
    "plugin_setup_candidates WHERE team_id=$1 AND plugin_id=$2",
    "connection_credentials WHERE team_id=$1 AND provider=$2",
    "channel_grants WHERE team_id=$1 AND plugin_id=$2",
];

#[derive(sqlx::FromRow)]
struct Row {
    plugin_id: String,
    revision: i64,
    state: String,
    name: Option<String>,
    icon: Option<Value>,
    channels: Vec<String>,
}

fn starter(id: &str) -> Option<Value> {
    static STARTERS: LazyLock<Vec<Value>> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../settings/mcp-starters.json")).unwrap_or_default()
    });
    STARTERS
        .iter()
        .find(|s| s["id"] == id)
        .map(|s| json!({"id":s["id"],"name":s["name"],"docsUrl":s["docsUrl"],"icon":s["icon"]}))
}

/// Installed embedded plugins that this build no longer compiles in.
pub(crate) async fn list(app: &App) -> Result<Vec<Value>, sqlx::Error> {
    let team = &app.config.team_id;
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT i.plugin_id,i.revision,i.state,
           convert_from(v.payload,'UTF8')::json #>> '{manifest.json,setup,plugins,0,display_name}' AS name,
           convert_from(v.payload,'UTF8')::jsonb #> '{manifest.json,setup,plugins,0,icon}' AS icon,
           ARRAY(SELECT DISTINCT channel FROM channel_grants g WHERE g.team_id=i.team_id
             AND g.plugin_id=i.plugin_id AND g.generation=$2 AND g.approved ORDER BY channel) AS channels
         FROM plugin_installations i JOIN plugin_versions v USING(team_id,plugin_id,digest)
         WHERE i.team_id=$1 AND v.source='embedded' AND i.state<>'removed' ORDER BY i.plugin_id",
    )
    .bind(team)
    .bind(app.config.generation)
    .fetch_all(&app.db)
    .await?;
    let mut out = Vec::new();
    for row in rows.into_iter().filter(|r| !compiled(&r.plugin_id)) {
        let mut stored = false;
        for table in STORED {
            stored |= sqlx::query_scalar::<_, bool>(sqlx::AssertSqlSafe(format!(
                "SELECT EXISTS(SELECT FROM {table})"
            )))
            .bind(team)
            .bind(&row.plugin_id)
            .fetch_one(&app.db)
            .await?;
        }
        let entry = retired(&row.plugin_id);
        out.push(json!({
            "plugin": row.plugin_id,
            "name": row.name.or_else(|| entry.map(|r| r.name.to_owned())),
            "icon": row.icon,
            "revision": row.revision,
            "state": row.state,
            "channels": row.channels,
            "stored": stored,
            "replacement": entry.and_then(|r| starter(r.starter)),
        }));
    }
    Ok(out)
}

/// Retired installations that a channel had approved grants for, or the
/// whole workspace's when `channel` is `None`. Their bundles are gone, so a
/// run that would have used one can only be told where it moved.
pub(crate) async fn names(app: &App, channel: Option<&str>) -> Result<Vec<&'static str>> {
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT i.plugin_id FROM plugin_installations i
         JOIN plugin_versions v USING(team_id,plugin_id,digest)
         WHERE i.team_id=$1 AND v.source='embedded' AND i.state<>'removed'
           AND ($3::text IS NULL OR EXISTS(SELECT FROM channel_grants g WHERE g.team_id=i.team_id
             AND g.generation=$2 AND g.channel=$3 AND g.plugin_id=i.plugin_id AND g.approved))
         ORDER BY i.plugin_id",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(channel)
    .fetch_all(&app.db)
    .await?;
    Ok(ids
        .iter()
        .filter_map(|id| retired(id))
        .map(|r| r.name)
        .collect())
}

/// The installed retired bundle a one-word command names, if any.
pub(crate) async fn installed(app: &App, id: &str) -> Result<Option<&'static Retired>> {
    let Some(entry) = retired(id) else {
        return Ok(None);
    };
    let present: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM plugin_installations i JOIN plugin_versions v USING(team_id,plugin_id,digest)
         WHERE i.team_id=$1 AND i.plugin_id=$2 AND v.source='embedded' AND i.state<>'removed')",
    )
    .bind(&app.config.team_id)
    .bind(entry.id)
    .fetch_one(&app.db)
    .await?;
    Ok(present.then_some(entry))
}

/// Short Slack copy for a run that would have used a retired bundle.
pub(crate) fn moved(name: &str) -> String {
    format!("{name} moved to a native MCP connection. A Hoot admin can add it in Connections.")
}

/// A host note for runs in a channel that had approved grants for a retired
/// bundle. It names the integration only, never its settings or account.
pub(crate) async fn guidance(app: &App, job: &crate::Job) -> Option<String> {
    let names = names(app, Some(&job.channel)).await.ok()?;
    if names.is_empty() {
        return None;
    }
    let mut out = String::from("\nHost note (from Hoot, not the requester): ");
    for name in names {
        out.push_str(&format!(
            "{name} moved from a bundled app to a native MCP connection and has no tools here until a Hoot admin adds that connection in Connections. "
        ));
    }
    out.push_str("If asked to use one of these, say so in one short sentence.");
    Some(out)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Uninstall {
    plugin: String,
    revision: i64,
}

fn stale() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "The installation changed. Refresh Connections and try again.",
    )
}

/// Admin-only. Deletes the retired installation's stored settings, sealed
/// credentials and channel grants, then records it as removed.
pub(super) async fn uninstall(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<Uninstall>,
) -> Result<Json<Value>, ApiError> {
    let session = auth::require(&app, &headers, true).await?;
    let team = &app.config.team_id;
    let mut tx = app.db.begin().await?;
    auth::check_write(&mut tx, &session).await?;
    sqlx::query("SELECT 1 FROM workspace WHERE team_id=$1 AND generation=$2 FOR UPDATE")
        .bind(team)
        .bind(app.config.generation)
        .fetch_one(&mut *tx)
        .await?;
    let found: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM plugin_installations i JOIN plugin_versions v USING(team_id,plugin_id,digest)
         WHERE i.team_id=$1 AND i.plugin_id=$2 AND i.revision=$3 AND i.state<>'removed' AND v.source='embedded')",
    )
    .bind(team)
    .bind(&input.plugin)
    .bind(input.revision)
    .fetch_one(&mut *tx)
    .await?;
    if !found || compiled(&input.plugin) {
        return Err(stale());
    }
    let mut deleted = 0;
    for table in STORED {
        deleted += sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {table}")))
            .bind(team)
            .bind(&input.plugin)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    }
    crate::audit(
        &mut tx,
        team,
        &session.actor,
        &format!("plugins.retired.uninstall.{}", input.plugin),
    )
    .await?;
    let request = Request {
        plugin: input.plugin,
        expected: input.revision,
        action: "remove".into(),
        actor: session.actor,
        file: None,
        signature: None,
        publisher: None,
        target: None,
        reviewed_digest: None,
        approval: Value::Null,
    };
    let done = change(&app, tx, request, None).await.map_err(|error| {
        tracing::warn!(event = "plugin.registry", outcome = "failed", error = %error, "retired plugin uninstall failed");
        stale()
    })?;
    Ok(Json(json!({"revision":done.revision,"deleted":deleted})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_only_applies_to_bundles_that_are_not_compiled() {
        assert!(!TABLE.is_empty());
        for entry in TABLE.iter() {
            assert_eq!(
                retired(entry.id).is_some(),
                !compiled(entry.id),
                "{}",
                entry.id
            );
            assert!(listed(entry.id));
            assert!(reserved(entry.id), "{}", entry.id);
        }
        assert_eq!(retired(FIXTURE.id), Some(&FIXTURE));
        assert!(reserved(FIXTURE.id));
        assert_eq!(retired("exa"), None);
        assert_eq!(retired("queue"), None);
        assert!(!listed("queue"));
    }

    #[test]
    fn every_replacement_is_a_native_starter() {
        for entry in entries() {
            let starter = starter(entry.starter).expect(entry.starter);
            assert_eq!(starter["id"], entry.starter);
            assert!(
                starter["docsUrl"]
                    .as_str()
                    .is_some_and(|u| u.starts_with("https://"))
            );
        }
    }

    #[test]
    fn moved_copy_names_the_connection_and_no_setting() {
        assert_eq!(
            moved("GitHub"),
            "GitHub moved to a native MCP connection. A Hoot admin can add it in Connections."
        );
    }
}
