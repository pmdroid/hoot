//! Advisory metadata only. Live broker observations remain the only source
//! of read authority. A discovery record can never approve a remote call.
use crate::{App, Job, broker::mcp::tool_name, visuals};
use anyhow::Result;
use serde_json::{Value, json};
use uuid::Uuid;

fn field(run: Uuid, plugin: &str, connection: &str, kind: &str) -> String {
    format!("mcp-context/{run}/{plugin}/{connection}/{kind}")
}

pub(super) async fn remember(
    app: &App,
    job: &Job,
    plugin: &str,
    connection: &str,
    kind: &str,
    value: &Value,
) -> Result<()> {
    let id = Uuid::new_v4();
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > 32000 {
        return Ok(());
    }
    let sealed = visuals::seal(
        &app.config,
        id,
        &field(job.id, plugin, connection, kind),
        &bytes,
    )?;
    sqlx::query(
        "INSERT INTO mcp_context(id,run_id,plugin_id,connection_id,kind,sealed,expires_at)
        SELECT $1,r.id,$2,$3,$4,$5,CASE WHEN $4='route' THEN r.expires_at
         ELSE least(r.expires_at,clock_timestamp()+interval '45 minutes') END
        FROM queue_runs r WHERE r.id=$6 AND r.token=$7 AND r.stage='read'
        AND r.lease_until>clock_timestamp() AND r.watch_parent IS NULL",
    )
    .bind(id)
    .bind(plugin)
    .bind(connection)
    .bind(kind)
    .bind(sealed)
    .bind(job.id)
    .bind(job.token)
    .execute(&app.db)
    .await?;
    Ok(())
}

pub(super) async fn signed_in(app: &App, job: &Job, plugin: &str) -> Result<()> {
    sqlx::query("UPDATE plugin_installations SET discovery_since=clock_timestamp() WHERE team_id=$1 AND plugin_id=$2")
        .bind(&job.team_id).bind(plugin).execute(&app.db).await?;
    Ok(())
}

pub(super) fn route(tool: &str, body: &Value) -> Option<String> {
    if body["method"] != "tools/call" {
        return None;
    }
    let params = &body["params"];
    let name = params["name"].as_str().filter(|s| tool_name(s))?;
    let mut route = format!("{tool} → {name}");
    if let Some(inner) = params["arguments"]["tool_name"]
        .as_str()
        .filter(|s| tool_name(s))
    {
        route.push_str(" / ");
        route.push_str(inner);
    }
    Some(route)
}

#[derive(sqlx::FromRow)]
struct Record {
    id: Uuid,
    run_id: Uuid,
    plugin_id: String,
    connection_id: String,
    kind: String,
    sealed: Vec<u8>,
    reply_ts: String,
}
pub(super) async fn context(
    app: &App,
    job: &Job,
    remote: &mut Vec<(String, String, Value)>,
    used: &mut Vec<(String, String)>,
) -> Result<Option<Value>> {
    if !job.tools
        || !job.pinned_grants().iter().any(|g| {
            g.approved
                && app
                    .tools
                    .registry
                    .get(&g.plugin)
                    .is_ok_and(|d| d.operations.values().any(|op| op.mcp.is_some()))
        })
    {
        return Ok(None);
    }
    let live = crate::queue::live_workspace(app, job).await?;
    // Both runs must still resolve to the same approved grants and installed
    // release. Private receipts are visible only to their original speaker.
    let rows=sqlx::query_as::<_,Record>(concat!(include_str!("../queue/access.sql"),"
        SELECT c.id,c.run_id,c.plugin_id,c.connection_id,c.kind,c.sealed,r.reply_ts
        FROM queue_runs j
        JOIN authorized_thread_runs r USING(team_id,generation,channel,scope_revision,grants)
        JOIN mcp_context c ON c.run_id=r.id
        JOIN plugin_pins p ON p.run_id=r.id AND p.plugin_id=c.plugin_id
        JOIN plugin_pins q ON q.run_id=j.id AND q.plugin_id=p.plugin_id AND q.revision=p.revision
        JOIN plugin_installations i ON i.team_id=j.team_id AND i.plugin_id=p.plugin_id AND i.revision=p.revision
        JOIN queue_threads t ON (t.team_id,t.generation,t.channel,t.root,t.scope_revision)=(r.team_id,r.generation,r.channel,r.root,r.scope_revision)
        WHERE j.id=$1 AND j.token=$2 AND j.stage='read' AND j.lease_until>clock_timestamp()
        AND r.stage='sent' AND r.cutoff>t.forgotten_through AND r.expires_at>clock_timestamp()
        AND (r.actor=j.actor OR (r.edit_of IS NULL AND r.proposal IS NULL AND r.recalled='[]'))
        AND c.expires_at>clock_timestamp()
        AND ((c.kind='catalog' AND r.received_at>=i.discovery_since)
            OR (c.kind='route' AND r.root=j.root AND r.reply_seq<j.cutoff))
        ORDER BY c.created_at DESC LIMIT 32"))
        .bind(job.id).bind(job.token).fetch_all(&app.db).await?;
    let mut routes = vec![];
    let mut known = vec![];
    let mut seen = std::collections::BTreeSet::new();
    let mut room = 6000usize;
    for row in rows {
        let allowed = job.pinned_grants().iter().any(|g| {
            if !g.approved || g.plugin != row.plugin_id || g.connection != row.connection_id {
                return false;
            }
            let request = crate::policy::Request::plugin(job, &g.plugin, g.operation);
            let decision = app.policy.decide(&live, &request);
            decision.allowed && decision.revision == job.scope_revision
        });
        if !allowed {
            continue;
        }
        let key = field(row.run_id, &row.plugin_id, &row.connection_id, &row.kind);
        let Ok(bytes) = visuals::open(&app.config, &app.config.key_id, row.id, &key, &row.sealed)
        else {
            continue;
        };
        let Ok(data) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        if row.kind == "route" {
            // Host-recorded successful calls, newest first. A route stays
            // offered only if this run's live offer registers it.
            if let Some(route) = data.as_str()
                && used.len() < 6
                && !used.iter().any(|(p, r)| p == &row.plugin_id && r == route)
            {
                used.push((row.plugin_id.clone(), route.to_owned()));
            }
            if routes.len() < 6 {
                routes.push(json!({"reply_ts":row.reply_ts,"route":data}));
            }
            continue;
        }
        for item in data.as_array().into_iter().flatten() {
            if !seen.insert((
                row.plugin_id.clone(),
                item["name"].as_str().unwrap_or_default().to_owned(),
            )) {
                continue;
            }
            let mut hint = item.clone();
            if let Some(fields) = hint.as_object_mut()
                && fields.remove("parameters").is_some()
                && remote.len() < 32
            {
                remote.push((
                    row.plugin_id.clone(),
                    row.connection_id.clone(),
                    item.clone(),
                ));
            }
            let tool = json!({"plugin":row.plugin_id,"tool":hint});
            let size = tool.to_string().len();
            if size <= room {
                room -= size;
                known.push(tool);
            }
        }
    }
    Ok((!known.is_empty() || !routes.is_empty())
        .then(|| json!({"known_tools":known,"recent_tool_routes":routes})))
}

#[test]
fn only_names_are_in_the_route() {
    let body = json!({"method":"tools/call","params":{"name":"Use","arguments":{"tool_name":"Mail.Send","inputs":{"body":"private"},"query_id":"opaque"}}});
    assert_eq!(
        route("demo_call", &body).as_deref(),
        Some("demo_call → Use / Mail.Send")
    );
}
