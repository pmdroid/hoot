//! Optional semantic retrieval. Disabled by default; never contacts a provider
//! or requires pgvector until an operator opts in and installs the optional DDL.
use crate::{
    App, Config, Job,
    notes::{File, Scope, crypto},
    providers::openrouter::valid_model,
};
use anyhow::{Result, anyhow, ensure};
use rig::{
    http_client::{
        self as http, Bytes, HttpClientExt, LazyBody, MultipartForm, Request, Response,
        StreamingResponse,
    },
    providers::openai::{OpenAIConfig, wire::OPENROUTER},
};
use serde_json::Value;
use sqlx::PgPool;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use uuid::Uuid;

const MAX_EMBED_BYTES: usize = 4096;

#[async_trait::async_trait]
pub(crate) trait Embedder: Send + Sync {
    async fn embed(
        &self,
        app: &App,
        job: &Job,
        model: &str,
        dimensions: usize,
        text: &str,
    ) -> Result<Vec<f32>>;
}

pub(crate) struct RigEmbedder;

#[async_trait::async_trait]
impl Embedder for RigEmbedder {
    async fn embed(
        &self,
        app: &App,
        job: &Job,
        model: &str,
        dimensions: usize,
        text: &str,
    ) -> Result<Vec<f32>> {
        ensure!(valid_model(model), "invalid embedding model");
        let key = crate::settings::run_secret(app, "openrouter", job.scope_revision).await?;
        let transport = Once {
            key: key.as_str().to_owned(),
            model: model.to_owned(),
            providers: app.providers.clone(),
            used: AtomicBool::new(false),
        };
        let client =
            OpenAIConfig::with_key(&OPENROUTER, "").connect(http::DynHttpClient::new(transport));
        let model = client.embedding(model, Some(dimensions));
        let embedding = model
            .embed_text(text)
            .await
            .map_err(|_| anyhow!("embedding exchange failed"))?;
        Ok(embedding.vec.into_iter().map(|x| x as f32).collect())
    }
}

// One try, one credential resolution. Rig cannot retry or replay a call.
struct Once {
    key: String,
    model: String,
    providers: Arc<dyn crate::Providers>,
    used: AtomicBool,
}

impl HttpClientExt for Once {
    fn send(
        &self,
        request: Request<Bytes>,
    ) -> impl Future<Output = http::Result<Response<LazyBody>>> + Send + 'static {
        let reject = || http::Error::permanent("Embedding exchange failed");
        let fresh = !self.used.swap(true, Ordering::SeqCst);
        let key = self.key.clone();
        let model = self.model.clone();
        let providers = self.providers.clone();
        async move {
            if !fresh
                || request.method() != http::Method::POST
                || !request.uri().path().ends_with("/embeddings")
            {
                return Err(reject());
            }
            let body: Value = serde_json::from_slice(request.body()).map_err(|_| reject())?;
            if body["model"] != model.as_str() || body["input"].as_array().map(Vec::len) != Some(1)
            {
                return Err(reject());
            }
            let data = providers
                .embed(&key, &body)
                .await
                .map_err(|_| http::Error::permanent("Embedding exchange failed"))?;
            let bytes = Bytes::from(serde_json::to_vec(&data).map_err(|_| reject())?);
            let body: LazyBody = Box::pin(async move { Ok(bytes) });
            Ok(Response::builder()
                .header("content-type", "application/json")
                .body(body)?)
        }
    }
    fn send_multipart(
        &self,
        _: Request<MultipartForm>,
    ) -> impl Future<Output = http::Result<Response<LazyBody>>> + Send + 'static {
        std::future::ready(Err(http::Error::permanent("Unsupported multipart request")))
    }
    async fn send_streaming(&self, _: Request<Bytes>) -> http::Result<StreamingResponse> {
        Err(http::Error::permanent("Unsupported streaming request"))
    }
}

fn clip(text: &str, max: usize) -> &str {
    &text[..text.floor_char_boundary(text.len().min(max))]
}

fn input(file: &File) -> String {
    format!(
        "{}\n{}\n{}",
        file.path, file.current.title, file.current.markdown
    )
}

pub(crate) fn model_key(config: &Config, model: &str, dimensions: usize) -> Result<Vec<u8>> {
    crypto::tag(
        config,
        ("semantic-model", &config.key_id, model, dimensions),
    )
    .map_err(|_| anyhow!("semantic key failed"))
}

fn literal(vector: &[f32]) -> String {
    let values: Vec<String> = vector.iter().map(|v| v.to_string()).collect();
    format!("[{}]", values.join(","))
}

fn valid(vector: &[f32], dimensions: usize) -> bool {
    vector.len() == dimensions && vector.iter().all(|v| v.is_finite())
}

pub(crate) async fn available(db: &PgPool) -> bool {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM pg_extension WHERE extname='vector')
            AND to_regclass('memory_vectors') IS NOT NULL",
    )
    .fetch_one(db)
    .await
    .unwrap_or(false)
}

pub(crate) async fn insert(
    app: &App,
    scope: &[u8],
    model_key: &[u8],
    dimensions: usize,
    file: &File,
    vector: &[f32],
) -> Result<bool> {
    let written = sqlx::query(
        "INSERT INTO memory_vectors(scope,file_id,revision,model_key,dimensions,embedding)
         SELECT $1,$2,$3,$4,$5,$6::vector
         FROM note_files f
         WHERE f.scope=$1 AND f.id=$2 AND f.revision=$3
           AND f.expires_at>clock_timestamp() AND f.path_key IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM note_deletions d WHERE d.scope=f.scope AND d.file_id=f.id)
         ON CONFLICT(scope,file_id,revision,model_key,dimensions)
         DO UPDATE SET embedding=EXCLUDED.embedding",
    )
    .bind(scope)
    .bind(file.id)
    .bind(file.current.revision)
    .bind(model_key)
    .bind(dimensions as i32)
    .bind(literal(vector))
    .execute(&app.db)
    .await?;
    Ok(written.rows_affected() == 1)
}

pub(crate) async fn candidates(
    app: &App,
    job: &Job,
    files: &[File],
    query: &str,
) -> Option<Vec<(Uuid, i64)>> {
    let cfg = &app.config.semantic;
    if !cfg.enabled || !job.channel.starts_with('C') || files.is_empty() {
        return None;
    }
    if !available(&app.db).await {
        return None;
    }
    let scope = Scope::Channel {
        channel: job.channel.clone(),
        revision: job.scope_revision,
    };
    let scope_key = scope.key(&app.config).ok()?;
    let model_key = model_key(&app.config, &cfg.model, cfg.dimensions).ok()?;
    let started = std::time::Instant::now();
    let work = async {
        let existing: Vec<(Uuid, i64)> = sqlx::query_as(
            "SELECT file_id,revision FROM memory_vectors
             WHERE scope=$1 AND model_key=$2 AND dimensions=$3",
        )
        .bind(&scope_key)
        .bind(&model_key)
        .bind(cfg.dimensions as i32)
        .fetch_all(&app.db)
        .await?;
        for file in files
            .iter()
            .filter(|f| !existing.contains(&(f.id, f.current.revision)))
            .take(cfg.backfill_limit)
        {
            let vector = app
                .embeddings
                .embed(
                    app,
                    job,
                    &cfg.model,
                    cfg.dimensions,
                    clip(&input(file), MAX_EMBED_BYTES),
                )
                .await?;
            ensure!(
                valid(&vector, cfg.dimensions),
                "invalid embedding dimensions"
            );
            insert(app, &scope_key, &model_key, cfg.dimensions, file, &vector).await?;
        }
        let query_vector = app
            .embeddings
            .embed(
                app,
                job,
                &cfg.model,
                cfg.dimensions,
                clip(query, MAX_EMBED_BYTES),
            )
            .await?;
        ensure!(
            valid(&query_vector, cfg.dimensions),
            "invalid embedding dimensions"
        );
        let rows: Vec<(Uuid, i64)> = sqlx::query_as(
            "SELECT v.file_id,v.revision FROM memory_vectors v
             JOIN note_files f ON f.scope=v.scope AND f.id=v.file_id AND f.revision=v.revision
             WHERE v.scope=$1 AND v.model_key=$2 AND v.dimensions=$3
               AND vector_dims(v.embedding)=$3
               AND f.expires_at>clock_timestamp() AND f.path_key IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM note_deletions d WHERE d.scope=f.scope AND d.file_id=f.id)
             ORDER BY v.embedding <=> $4::vector, v.file_id, v.revision
             LIMIT $5",
        )
        .bind(&scope_key)
        .bind(&model_key)
        .bind(cfg.dimensions as i32)
        .bind(literal(&query_vector))
        .bind(files.len().max(1) as i64)
        .fetch_all(&app.db)
        .await?;
        Ok::<_, anyhow::Error>(rows)
    };
    let elapsed_ms = crate::telemetry::ms(started.elapsed());
    match tokio::time::timeout(std::time::Duration::from_millis(cfg.timeout_ms), work).await {
        Ok(Ok(rows)) => {
            tracing::info!(
                event = "memory.semantic",
                outcome = "ok",
                count = rows.len(),
                elapsed_ms,
                "semantic recall candidates retrieved"
            );
            Some(rows)
        }
        Ok(Err(_)) => {
            tracing::warn!(
                event = "memory.semantic",
                outcome = "failed",
                reason = "dependency",
                elapsed_ms,
                "semantic recall fell back to lexical order"
            );
            None
        }
        Err(_) => {
            tracing::warn!(
                event = "memory.semantic",
                outcome = "timeout",
                reason = "deadline",
                elapsed_ms,
                "semantic recall timed out; using lexical order"
            );
            None
        }
    }
}

pub(crate) async fn maintain(app: &App) -> Result<()> {
    if !available(&app.db).await {
        return Ok(());
    }
    let cfg = &app.config.semantic;
    if !cfg.enabled {
        let removed = sqlx::query("DELETE FROM memory_vectors")
            .execute(&app.db)
            .await?;
        if removed.rows_affected() > 0 {
            tracing::info!(
                event = "memory.semantic",
                outcome = "purged",
                count = removed.rows_affected(),
                "semantic vectors purged while disabled"
            );
        }
        return Ok(());
    }
    let key = model_key(&app.config, &cfg.model, cfg.dimensions)?;
    let removed = sqlx::query(
        "DELETE FROM memory_vectors v
         WHERE v.model_key<>$1 OR v.dimensions<>$2
            OR NOT EXISTS (
              SELECT 1 FROM note_files f
              WHERE f.scope=v.scope AND f.id=v.file_id AND f.revision=v.revision
                AND f.expires_at>clock_timestamp() AND f.path_key IS NOT NULL
                AND NOT EXISTS (SELECT 1 FROM note_deletions d WHERE d.scope=f.scope AND d.file_id=f.id))",
    )
    .bind(&key)
    .bind(cfg.dimensions as i32)
    .execute(&app.db)
    .await?;
    if removed.rows_affected() > 0 {
        tracing::info!(
            event = "memory.semantic",
            outcome = "cleaned",
            count = removed.rows_affected(),
            "stale semantic vectors removed"
        );
    }
    Ok(())
}
