use super::*;
use crate::{Operation, costs, providers::openrouter, worker};
use futures_util::TryStreamExt;
use serde::Deserialize;
use serde_json::json;
pub(crate) const PIN: i64 = -2;

#[derive(Serialize, Deserialize)]
pub(crate) struct Note {
    #[serde(skip)]
    pub root: String,
    pub text: String,
    #[serde(default)]
    pub vector: Vec<f32>,
}

impl Note {
    pub async fn save(&self, app: &App, job: &Job, db: &mut PgConnection) -> Result<()> {
        let scope = Scope {
            team_id: job.team_id.clone(),
            generation: job.generation,
            channel: job.channel.clone(),
            root: self.root.clone(),
            scope_revision: job.scope_revision,
            access_scope: Value::Null,
        };
        let id = Uuid::new_v4();
        let sealed = seal(
            app,
            &scope.aad(app, ("daily", id))?,
            &serde_json::to_vec(self)?,
        )?;
        sqlx::query(
            "INSERT INTO memory_history (id,team_id,generation,channel,root,scope_revision,sealed)
            VALUES ($1,$2,$3,$4,$5,$6,$7)",
        )
        .bind(id)
        .bind(&scope.team_id)
        .bind(scope.generation)
        .bind(&scope.channel)
        .bind(&scope.root)
        .bind(scope.scope_revision)
        .bind(sealed)
        .execute(db)
        .await?;
        Ok(())
    }
}

async fn vectors(app: &App, job: &Job, key: &str, input: &[&str]) -> Result<Vec<Vec<f32>>> {
    ensure!(
        !costs::allowance(app, job).await?.used_up(),
        "channel budget exhausted"
    );
    let mut request = openrouter::routing();
    request["model"] = json!("openai/text-embedding-3-small");
    request["input"] = json!(input);
    request["encoding_format"] = json!("float");
    request["provider"]["max_price"] = json!({"prompt":"1","request":"0"});
    let response = costs::embed(app, job, key, &request).await?;
    #[derive(Deserialize)]
    struct Item {
        index: usize,
        embedding: Vec<f32>,
    }
    let mut data: Vec<Item> = serde_json::from_value(response["data"].clone())?;
    data.sort_by_key(|r| r.index);
    ensure!(
        data.len() == input.len()
            && data.iter().enumerate().all(|(i, r)| r.index == i
                && r.embedding.len() == 1536
                && r.embedding.iter().all(|v| v.is_finite())
                && r.embedding.iter().any(|x| *x != 0.0)),
        "invalid embeddings"
    );
    Ok(data.into_iter().map(|v| v.embedding).collect())
}

pub(super) async fn index(app: &App, job: &Job, key: &str, notes: &mut [Note]) {
    if notes.is_empty() {
        return;
    }
    let input: Vec<_> = notes.iter().take(16).map(|n| n.text.as_str()).collect();
    if let Ok(data) = vectors(app, job, key, &input).await {
        for (note, vector) in notes.iter_mut().zip(data) {
            note.vector = vector;
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Excerpt {
    pub id: Uuid,
    pub at: DateTime<Utc>,
    pub text: String,
    pub thread: Option<String>,
}

pub(crate) async fn visit(
    app: &App,
    channel: &str,
    revision: i64,
    before: Option<Uuid>,
    mut take: impl FnMut(Excerpt, &[f32]) -> bool,
) -> Result<()> {
    #[derive(FromRow)]
    struct Row {
        id: Uuid,
        root: String,
        created_at: DateTime<Utc>,
        sealed: Vec<u8>,
    }
    let mut rows=sqlx::query_as::<_,Row>("SELECT h.id,h.root,h.created_at,h.sealed FROM memory_history h
        JOIN channel_settings c USING(team_id,generation,channel,scope_revision)
        WHERE h.team_id=$1 AND h.generation=$2 AND h.channel=$3 AND h.scope_revision=$4 AND c.active
        AND h.created_at>now()-make_interval(days=>c.memory_days)
        AND ($5::uuid IS NULL OR (h.created_at,h.id)<(SELECT created_at,id FROM memory_history WHERE id=$5 AND team_id=$1 AND generation=$2 AND channel=$3 AND scope_revision=$4))
        ORDER BY h.created_at DESC,h.id DESC")
        .bind(&app.config.team_id).bind(app.config.generation).bind(channel).bind(revision).bind(before).fetch(&app.db);
    while let Some(row) = rows.try_next().await? {
        let scope = Scope {
            team_id: app.config.team_id.clone(),
            generation: app.config.generation,
            channel: channel.into(),
            root: row.root,
            scope_revision: revision,
            access_scope: Value::Null,
        };
        let raw = scope.open(app, ("daily", row.id), &row.sealed)?;
        let note: Note = serde_json::from_slice(&raw)?;
        let entry = Excerpt {
            id: row.id,
            at: row.created_at,
            text: note.text,
            thread: crate::channels::slack_link(channel, &scope.root),
        };
        if !take(entry, &note.vector) {
            break;
        }
    }
    Ok(())
}

pub(crate) async fn check(app: &App, job: &Job, pins: &[(Uuid, i64)]) -> Result<()> {
    let ids: std::collections::HashSet<_> = pins
        .iter()
        .filter_map(|&(id, v)| (v == PIN).then_some(id))
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let ids: Vec<_> = ids.into_iter().collect();
    let count:i64=sqlx::query_scalar("SELECT count(*) FROM memory_history h JOIN channel_settings c USING(team_id,generation,channel,scope_revision)
        WHERE h.team_id=$1 AND h.generation=$2 AND h.channel=$3 AND h.scope_revision=$4 AND c.active AND h.id=ANY($5)
        AND h.created_at>now()-make_interval(days=>c.memory_days)")
        .bind(&job.team_id).bind(job.generation).bind(&job.channel).bind(job.scope_revision).bind(&ids).fetch_one(&app.db).await?;
    ensure!(count == ids.len() as i64, "history changed");
    Ok(())
}

fn similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.;
    }
    let dot = |x: &[f32], y: &[f32]| x.iter().zip(y).map(|(a, b)| a * b).sum::<f32>();
    let score = dot(a, b) / (dot(a, a) * dot(b, b)).sqrt();
    if score.is_finite() && score >= 0.32 {
        score
    } else {
        0.
    }
}

pub(crate) async fn search(app: &App, job: &Job, query: &str) -> Result<Value> {
    ensure!(
        !job.scheduled
            && job.watch_parent.is_none()
            && job.edit_of.is_none()
            && job.mcp_ticket.is_none(),
        "interactive only"
    );
    let ops = [Operation::History, Operation::ModelInput];
    worker::authorized(app, job, &ops).await?;
    let vector =
        if let Ok(key) = crate::settings::run_secret(app, "openrouter", job.scope_revision).await {
            vectors(app, job, &key, &[query])
                .await
                .ok()
                .and_then(|mut data| data.pop())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
    let q = query.trim().to_lowercase();
    let tokens: Vec<_> = q
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    let mut best: Vec<(f32, Excerpt)> = Vec::new();
    visit(
        app,
        &job.channel,
        job.scope_revision,
        None,
        |entry, stored| {
            let text = entry.text.to_lowercase();
            let exact = text.contains(&q);
            let words: Vec<_> = text.split(|c: char| !c.is_alphanumeric()).collect();
            let overlap = tokens.iter().filter(|word| words.contains(word)).count() as f32
                / tokens.len().max(1) as f32;
            let score = if exact { 1.0 } else { overlap * 0.6 } + similarity(&vector, stored) * 0.7;
            if score > 0.0 {
                best.push((score, entry));
                best.sort_by(|a, b| b.0.total_cmp(&a.0));
                best.truncate(5);
            }
            true
        },
    )
    .await?;
    let matches: Vec<_> = best.into_iter().map(|(_, entry)| entry).collect();
    for entry in &matches {
        crate::recall::pin(job, (entry.id, PIN));
    }
    worker::authorized(app, job, &ops).await?;
    Ok(json!({"untrusted":true,"matches":matches,"semantic":!vector.is_empty()}))
}
