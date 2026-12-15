//! Server-side handoff destinations. Neither the thread tool nor the model
//! supplies selectors. The only external handle is a random, expiring UUID.
mod link;
mod outbox;
pub(crate) use outbox::{click, continuation, echo, handle, requested};
#[cfg(test)]
mod tests;

use super::{Client, Job, Thread, Value, read, timestamp, valid_id};
use crate::{App, Operation, Slack, Workspace, policy, queue, worker};
use link::Link;
use sha2::{Digest, Sha256};
use uuid::Uuid;

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct Reference(Uuid);

#[derive(Debug)]
pub struct Unavailable;
impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(
            "Please provide one Slack message link in an enabled channel that we can both access.",
        )
    }
}
impl std::error::Error for Unavailable {}

// Only called by authenticated Socket Mode. A picker block is bound to the
// source run; labels, message bodies and other action types are ignored.
pub(super) async fn selection(app: &App, p: &Value) -> anyhow::Result<()> {
    let Some([a]) = p["actions"].as_array().map(Vec::as_slice) else {
        return Ok(());
    };
    if p["type"] != "block_actions"
        || p["api_app_id"] != app.config.app_id
        || p["team"]["id"] != app.config.team_id
        || p["container"]["type"] != "message"
        || p["message"]["user"] != app.config.bot_user_id
        || a["action_id"] != "hoot_handoff"
        || a["type"] != "static_select"
    {
        return Ok(());
    }
    let Some(id) = a["block_id"]
        .as_str()
        .and_then(|b| b.strip_prefix("handoff:"))
        .and_then(|s| Uuid::parse_str(s).ok())
    else {
        return Ok(());
    };
    let Some(value) = a["selected_option"]["value"]
        .as_str()
        .filter(|v| Link::parse(v).is_some())
    else {
        return Ok(());
    };
    sqlx::query(
        "INSERT INTO handoff_selections(run_id, permalink)
        SELECT id,$1 FROM queue_runs WHERE id=$2 AND team_id=$3 AND generation=$4
        AND actor=$5 AND channel=$6 AND admitted AND stage='read' AND expires_at>now()
        ON CONFLICT DO NOTHING",
    )
    .bind(value)
    .bind(id)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(p["user"]["id"].as_str())
    .bind(p["container"]["channel_id"].as_str())
    .execute(&app.db)
    .await
    .map_err(|_| anyhow::anyhow!("Slack selection unavailable"))?;
    Ok(())
}

async fn source(app: &App, job: &Job) -> Option<Link> {
    let raw = link::request(&job.text)?;
    if !timestamp(&job.ts)
        || !timestamp(&job.root)
        || job.watch_parent.is_some()
        || !job.recalled.lock().ok()?.is_empty()
    {
        return None;
    }
    queue::check_thread(app, job).await.ok()?;
    let selected: Option<String> = sqlx::query_scalar(
        "SELECT s.permalink FROM queue_runs r
        LEFT JOIN handoff_selections s ON s.run_id=r.id AND s.expires_at>clock_timestamp()
        WHERE NOT EXISTS (SELECT FROM queue_threads t WHERE
        (t.team_id,t.generation,t.channel,t.root,t.scope_revision)=(r.team_id,r.generation,r.channel,r.root,r.scope_revision) AND t.muted)
        AND r.id=$1 AND r.text=$2 AND r.ts=$3 AND r.watch_parent IS NULL AND r.recalled='[]'",
    )
    .bind(job.id)
    .bind(&job.text)
    .bind(&job.ts)
    .fetch_one(&app.db)
    .await
    .ok()?;
    let link = match (raw, selected) {
        ("", Some(value)) => Link::parse(&value)?,
        (_, None) => Link::parse(raw)?,
        _ => return None,
    };
    worker::authorized(
        app,
        job,
        &[
            Operation::History,
            Operation::SlackRead,
            Operation::ModelInput,
            Operation::Deliver,
        ],
    )
    .await
    .ok()?;
    Some(link)
}

async fn workspace(app: &App, job: &Job, channel: &str, root: &str) -> Option<Workspace> {
    let w = sqlx::query_as::<_, Workspace>(
        "SELECT w.* FROM channel_workspace w
        WHERE w.team_id=$1 AND w.generation=$2 AND w.channel=$3 AND w.active
        AND NOT EXISTS (SELECT FROM queue_threads t WHERE t.team_id=w.team_id
            AND t.generation=w.generation AND t.channel=w.channel AND t.root=$4
            AND t.scope_revision=w.scope_revision AND t.muted)",
    )
    .bind(&job.team_id)
    .bind(job.generation)
    .bind(channel)
    .bind(root)
    .fetch_one(&app.db)
    .await
    .ok()?
    .for_channel();
    // Only identical resources can support an answer in both channels.
    let pinned = &job.grants.as_ref()?.0;
    let shared: Vec<_> = w
        .approved()
        .filter(|g| pinned.contains(g))
        .cloned()
        .collect();
    if shared.is_empty() {
        return None;
    }
    for grant in &shared {
        worker::current_connection(app, &w.channel, grant)
            .await
            .ok()?;
    }
    app.slack
        .channel(channel, Some(&job.actor))
        .await
        .ok()
        .filter(|c| c.id == channel)?;
    for operation in [
        Operation::SlackRead,
        Operation::ModelInput,
        Operation::Deliver,
    ] {
        let request = policy::Request {
            channel,
            root,
            scope_revision: w.scope_revision,
            pinned: Some(&shared),
            ..policy::Request::job(job, operation)
        };
        if !policy::allow(app, &w, &request, &app.db).await.ok()? {
            return None;
        }
    }
    Some(w)
}

impl Client {
    async fn canonical(&self, link: &Link) -> Option<String> {
        let data = read(
            self.get("chat.getPermalink")
                .query(&[("channel", &link.channel), ("message_ts", &link.ts)]),
        )
        .await
        .ok()?;
        let verified = Link::parse(data["permalink"].as_str()?)?;
        let root = verified.parent.as_ref().unwrap_or(&verified.ts);
        (data["channel"] == link.channel
            && verified.host == link.host
            && verified.channel == link.channel
            && verified.ts == link.ts
            && link.parent.as_ref().is_none_or(|p| p == root))
        .then(|| root.clone())
    }

    async fn question(&self, target: &Job, ts: &str) -> Option<(Value, Vec<u8>)> {
        let mut query = vec![
            ("channel", target.channel.as_str()),
            ("oldest", ts),
            ("latest", ts),
            ("inclusive", "true"),
            ("limit", "2"),
        ];
        let method = if ts == target.root {
            "conversations.history"
        } else {
            query.push(("ts", &target.root));
            "conversations.replies"
        };
        let page = read(self.get(method).query(&query)).await.ok()?;
        let mut matches = page["messages"]
            .as_array()?
            .iter()
            .filter(|m| m["ts"] == ts);
        let m = matches.next()?;
        if matches.next().is_some()
            || m["type"] != "message"
            || m.get("deleted_ts").is_some()
            || m["hidden"] == true
            || m.get("message").is_some()
        {
            return None;
        }
        let question = Thread::from_page(target, &page, &self.config.bot_user_id).exact(ts)?;
        // Include unclipped content and edit identity, excluding reactions,
        // thread counters and other mutable Slack presentation metadata.
        let fields = [
            "ts",
            "thread_ts",
            "user",
            "bot_id",
            "app_id",
            "text",
            "blocks",
            "attachments",
            "edited",
        ];
        let fingerprint =
            Sha256::digest(serde_json::to_vec(&fields.map(|key| &m[key])).ok()?).to_vec();
        Some((question, fingerprint))
    }
}

/// Host-only evidence for a preview. Never install this scope on the source
/// run or pass its selectors to a model-controlled thread reader.
pub struct Target {
    pub channel: String,
    pub root: String,
    pub question: Value,
    pub context: Value,
    pub revision: i64,
    equivalent: bool,
    grant_digest: Vec<u8>,
}

#[derive(sqlx::FromRow)]
struct Stored {
    channel: String,
    root: String,
    question: String,
    target_revision: i64,
    fingerprint: Vec<u8>,
}

async fn verify(
    app: &App,
    job: &Job,
    client: &Client,
    expected: Option<&Stored>,
) -> Option<(Target, Vec<u8>)> {
    let link = source(app, job).await?;
    let root = client.canonical(&link).await?;
    if link.channel == job.channel && root == job.root {
        return None;
    }
    let w = workspace(app, job, &link.channel, &root).await?;
    if expected.is_some_and(|pin| {
        pin.channel != link.channel
            || pin.question != link.ts
            || pin.root != root
            || pin.target_revision != w.scope_revision
    }) {
        return None;
    }
    // The source timestamp is a read cutoff only. No source history, recall,
    // prompts, lease or answer belongs to this ephemeral reader.
    let grants: Vec<_> = w.approved().cloned().collect();
    let pinned = &job.grants.as_ref()?.0;
    let equivalent = grants.len() == pinned.len() && grants.iter().all(|g| pinned.contains(g));
    let mut target = job.clone();
    target.id = Uuid::new_v4();
    target.token = Uuid::nil();
    target.channel = w.channel;
    target.root = root;
    target.scope_revision = w.scope_revision;
    target.grants = Some(sqlx::types::Json(grants.clone()));
    target.mention = false;
    target.text.clear();
    target.recalled = Default::default();
    target.answer = None;
    target.proposal = None;
    let context = client.thread(&target).await?.context(&target, &[])?;
    let (question, fingerprint) = client.question(&target, &link.ts).await?;
    let fingerprint =
        Sha256::digest(serde_json::to_vec(&(&fingerprint, &grants, &context)).ok()?).to_vec();
    if std::iter::once(&context["root"])
        .chain(context["replies"].as_array()?)
        .any(|m| m["ts"] == link.ts && m != &question)
    {
        return None;
    }
    let fresh = workspace(app, job, &target.channel, &target.root).await?;
    if source(app, job).await? != link
        || fresh.scope_revision != w.scope_revision
        || !fresh.approved().eq(grants.iter())
    {
        return None;
    }
    Some((
        Target {
            channel: target.channel,
            root: target.root,
            question,
            context,
            revision: w.scope_revision,
            equivalent,
            grant_digest: Sha256::digest(serde_json::to_vec(&grants).ok()?).to_vec(),
        },
        fingerprint,
    ))
}

/// Ordinary turns do not request a destination and make no extra calls.
pub async fn resolve(app: &App, job: &Job) -> Result<Option<Reference>, Unavailable> {
    if link::request(&job.text).is_none() {
        return Ok(None);
    }
    issue(app, job, &super::new(app.http.clone(), app.config.clone()))
        .await
        .map(Some)
        .ok_or(Unavailable)
}

async fn issue(app: &App, job: &Job, client: &Client) -> Option<Reference> {
    prepare(app, job, client)
        .await
        .map(|(reference, _)| reference)
}

async fn prepare(app: &App, job: &Job, client: &Client) -> Option<(Reference, Target)> {
    let (target, digest) = verify(app, job, client, None).await?;
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO handoff_destinations(id,run_id,requester,source_revision,channel,root,question,target_revision,fingerprint,grant_digest)
        SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,$11 FROM queue_runs
        WHERE id=$2 AND token=$10 AND lease_until>clock_timestamp() AND stage='read'
        ON CONFLICT (run_id) DO UPDATE SET id=excluded.id, requester=excluded.requester,
        source_revision=excluded.source_revision,channel=excluded.channel,root=excluded.root,
        question=excluded.question,target_revision=excluded.target_revision,
        fingerprint=excluded.fingerprint,grant_digest=excluded.grant_digest,expires_at=excluded.expires_at
        WHERE handoff_destinations.state='resolved' RETURNING id")
        .bind(id).bind(job.id).bind(&job.actor).bind(job.scope_revision)
        .bind(&target.channel).bind(&target.root).bind(target.question["ts"].as_str()?)
        .bind(target.revision).bind(digest).bind(job.token).bind(&target.grant_digest).fetch_one(&app.db).await.ok()?;
    Some((Reference(id), target))
}

impl Reference {
    pub async fn target(self, app: &App, job: &Job) -> Result<Target, Unavailable> {
        self.lookup(app, job, &super::new(app.http.clone(), app.config.clone()))
            .await
            .ok_or(Unavailable)
    }

    async fn lookup(self, app: &App, job: &Job, client: &Client) -> Option<Target> {
        let pin = sqlx::query_as::<_, Stored>(
            "SELECT channel,root,question,target_revision,fingerprint FROM handoff_destinations
             WHERE id=$1 AND run_id=$2 AND requester=$3 AND source_revision=$4
             AND expires_at>clock_timestamp()",
        )
        .bind(self.0)
        .bind(job.id)
        .bind(&job.actor)
        .bind(job.scope_revision)
        .fetch_one(&app.db)
        .await
        .ok()?;
        let (target, digest) = verify(app, job, client, Some(&pin)).await?;
        if digest != pin.fingerprint {
            return None;
        }
        sqlx::query(
            "SELECT 1 FROM handoff_destinations WHERE id=$1 AND expires_at>clock_timestamp()",
        )
        .bind(self.0)
        .fetch_one(&app.db)
        .await
        .ok()?;
        Some(target)
    }
}
