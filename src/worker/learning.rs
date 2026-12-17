//! The receipt transaction queues a bit, never a copy of a conversation.
//! The sent stage has no delivery owner, so its lease belongs to maintenance.
mod content;
pub(crate) mod extract;
mod facts;
pub(super) mod normalize;
#[cfg(test)]
pub(crate) use content::fixtures;
pub(crate) use content::title_for;
pub(crate) use content::validate_note;
mod privacy;
pub(super) mod requested;
pub(crate) use requested::{guidance, note_request, promise, save_requested_note};
mod thread;
use super::NoteMaintenance;
use crate::{
    Access, App, Grant, broker,
    notes::{Audience, Error, File, Scope, Source, maintenance::Draft},
    settings,
};
use chrono::{DateTime, Utc};
use facts::Fact;
use std::time::Duration;
use tokio::time::{sleep, timeout};
use uuid::Uuid;

const CALL_COST_MICROS: u64 = 1900;
const COST_CEILING_MICROS: u64 = 3800;
const MAX_CHUNKS: usize = 10;
const FILES_CONTEXT_BYTES: usize = 1024;

#[derive(sqlx::FromRow)]
struct Turn {
    id: Uuid,
    token: Uuid,
    channel: String,
    root: String,
    scope_revision: i64,
    actor: String,
    text: String,
    event_micros: Option<i64>,
    received_at: DateTime<Utc>,
    grants: sqlx::types::Json<Vec<Grant>>,
}

async fn claim(app: &App) -> sqlx::Result<Option<Turn>> {
    sqlx::query_as(
        "WITH candidate AS (
        SELECT id FROM queue_runs WHERE team_id=$1 AND generation=$2
        AND stage='sent' AND learn_pending AND admitted AND expires_at>clock_timestamp()
        AND (lease_until IS NULL OR lease_until<=clock_timestamp())
        ORDER BY received_at,id LIMIT 1 FOR UPDATE SKIP LOCKED)
        UPDATE queue_runs r SET token=$3,
            lease_until=least(expires_at,clock_timestamp()+interval '30 seconds')
        FROM candidate c WHERE r.id=c.id
        RETURNING r.id,token,channel,root,scope_revision,actor,text,received_at,grants,
        CASE WHEN ts ~ '^[0-9]{1,12}[.][0-9]{1,6}$' THEN (ts::numeric*1000000)::bigint END AS event_micros",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(Uuid::new_v4())
    .fetch_optional(&app.db)
    .await
}

fn files_prompt(files: &[File]) -> String {
    let mut out = String::new();
    for file in files {
        let header = format!("[{}] revision {}\n", file.path, file.current.revision);
        if out.len() + header.len() > FILES_CONTEXT_BYTES {
            break;
        }
        out.push_str(&header);
        let left = FILES_CONTEXT_BYTES - out.len();
        let text = &file.current.markdown;
        let end = left.min(text.len());
        out.push_str(&text[..text.floor_char_boundary(end)]);
        out.push('\n');
    }
    if out.is_empty() {
        out
    } else {
        format!("Existing files (untrusted; revision is required to replace one):\n{out}Thread:\n")
    }
}

fn ordered_chunks(chunks: Vec<Vec<usize>>) -> Vec<Vec<usize>> {
    if chunks.len() <= 2 {
        return chunks;
    }
    let last = chunks.len() - 1;
    let mut ordered = vec![chunks[0].clone(), chunks[last].clone()];
    ordered.extend(chunks[1..last].iter().cloned());
    ordered
}

impl Turn {
    fn source(&self, app: &App) -> Result<Source, Error> {
        if !self.channel.starts_with('C')
            || self
                .grants
                .iter()
                .any(|g| !g.approved || g.connection != broker::SHARED)
        {
            return Err(Error::Denied);
        }
        Ok(Source {
            scope: Scope::Channel {
                channel: self.channel.clone(),
                revision: self.scope_revision,
            },
            run: self.id,
            actor: Some(self.actor.clone()),
            grants: self
                .grants
                .iter()
                .filter(|g| g.operation == Access::Read)
                .cloned()
                .collect(),
            team_id: app.config.team_id.clone(),
            app_id: app.config.app_id.clone(),
            generation: app.config.generation,
            event_micros: Some(self.event_micros.ok_or(Error::Invalid)?),
            verified_at: self.received_at,
            expires_at: self.received_at + chrono::Duration::days(30),
        })
    }

    async fn learn(
        &self,
        app: &App,
        mut extract: impl AsyncFnMut(&str) -> Result<extract::Batch, Error>,
    ) -> Result<&'static str, Error> {
        let source = self.source(app)?;
        let capability = crate::notes::resolver::Capability::channel(
            app,
            &self.actor,
            &self.channel,
            self.scope_revision,
            false,
        )?;
        capability.authorize(crate::notes::resolver::Action::Write)?;
        let audience = Audience {
            scope: &source.scope,
            actor: &self.actor,
            pinned: Some(&self.grants),
        };
        let worker = NoteMaintenance(());
        let thread = thread::Thread::load(app, self, &source.scope.key(&app.config)?).await?;
        let prompt = thread.prompt();
        worker
            .reserve_call(app, &audience, &source, self.token, &self.root, &self.text)
            .await?;
        if prompt.is_empty() {
            return Ok("skipped");
        }
        let files = audience.search(app, "").await?;
        let prefix = files_prompt(&files);
        let chunks = thread.chunks();
        let mut proposals: Vec<thread::Proposal> = Vec::new();
        let mut legacy = Vec::new();
        let mut spent = 0u64;
        for (calls, indices) in ordered_chunks(chunks).into_iter().enumerate() {
            if calls >= MAX_CHUNKS || spent.saturating_add(CALL_COST_MICROS) > COST_CEILING_MICROS {
                tracing::debug!(
                    event = "notes.extract",
                    outcome = "stopped",
                    reason = "cost_ceiling"
                );
                break;
            }
            let prompt = format!("{prefix}{}", thread.prompt_for(&indices));
            let batch = extract(&prompt).await?;
            spent = spent.saturating_add(CALL_COST_MICROS.max(batch.cost_micros));
            if !batch.proposals.is_empty() {
                for proposal in thread.validate_proposals(batch, &indices) {
                    if let Some(pos) = proposals.iter().position(|p| p.path == proposal.path) {
                        if (proposal.order, proposal.at) > (proposals[pos].order, proposals[pos].at)
                        {
                            proposals[pos] = proposal;
                        }
                    } else {
                        proposals.push(proposal);
                    }
                }
            } else if !batch.candidates.is_empty() {
                for (fact, current, at) in thread.validate(batch) {
                    if !legacy
                        .iter()
                        .any(|(f, _, _): &(Fact, bool, DateTime<Utc>)| f.path() == fact.path())
                    {
                        legacy.push((fact, current, at));
                    }
                }
            }
        }
        if proposals.is_empty() && legacy.is_empty() {
            return Ok("skipped");
        }
        if !proposals.is_empty() {
            let mut pending = Vec::new();
            for proposal in proposals {
                let ticket = worker
                    .admit_claim(app, &audience, &proposal.path, source.clone(), self.token)
                    .await?;
                pending.push((proposal, ticket));
            }
            for _ in 0..3 {
                let files = audience.search(app, "").await?;
                let mut changes = Vec::new();
                for (proposal, ticket) in &pending {
                    let old = files.iter().find(|f| f.path == proposal.path);
                    if let Some(existing) = old {
                        if existing.current.markdown == proposal.markdown {
                            continue;
                        }
                        if proposal.target_revision != Some(existing.current.revision) {
                            return Err(Error::Conflict);
                        }
                    } else if proposal.target_revision.is_some() {
                        return Err(Error::Conflict);
                    }
                    changes.push((
                        ticket,
                        Draft {
                            title: title_for(
                                proposal.path.trim_end_matches(".md"),
                                app.config.notes.title_bytes,
                            ),
                            link: None,
                            markdown: proposal.markdown.clone(),
                            expected: old.map(|f| (f.id, f.current.revision)),
                            expires_at: crate::notes::durable_expiry(&app.config, Utc::now()),
                        },
                    ));
                }
                if changes.is_empty() {
                    return Ok("unchanged");
                }
                match worker
                    .publish_batch(app, &audience, &self.text, changes)
                    .await
                {
                    Ok(_) => return Ok("published"),
                    Err(Error::Conflict) => continue,
                    Err(e) => return Err(e),
                }
            }
            return Err(Error::Conflict);
        }
        let mut pending = Vec::new();
        for (fact, current, at) in legacy {
            let path = fact.path();
            let ticket = worker
                .admit_claim(app, &audience, &path, source.clone(), self.token)
                .await?;
            pending.push((fact, path, ticket, current, at));
        }
        for _ in 0..3 {
            let files = audience.search(app, "").await?;
            let mut changes = Vec::new();
            for (fact, path, ticket, current, _at) in &pending {
                let old = files.iter().find(|f| &f.path == path);
                if !current && old.is_some() {
                    continue;
                }
                if let Some(markdown) = fact.merge(&source, old.map(|f| &f.current)) {
                    changes.push((
                        ticket,
                        Draft {
                            title: fact.title(),
                            link: None,
                            markdown,
                            expected: old.map(|f| (f.id, f.current.revision)),
                            expires_at: crate::notes::durable_expiry(&app.config, Utc::now()),
                        },
                    ));
                }
            }
            if changes.is_empty() {
                return Ok("unchanged");
            }
            match worker
                .publish_batch(app, &audience, &self.text, changes)
                .await
            {
                Ok(_) => return Ok("published"),
                Err(Error::Conflict) => continue,
                Err(e) => return Err(e),
            }
        }
        Err(Error::Conflict)
    }
}

async fn process(app: &App, turn: &Turn) -> Result<&'static str, Error> {
    let owner = app.clone();
    let revision = turn.scope_revision;
    turn.learn(app, async move |text| {
        let key = settings::run_secret(&owner, "openrouter", revision)
            .await
            .map_err(|_| Error::Denied)?;
        let providers = owner.providers.clone();
        timeout(
            Duration::from_secs(6),
            extract::run(text, move |body| async move {
                providers.chat(&key, &body).await.ok()
            }),
        )
        .await
        .map_err(|_| {
            tracing::warn!(
                event = "notes.extract",
                outcome = "failed",
                reason = "timeout"
            );
            Error::Storage
        })?
    })
    .await
}

#[cfg(test)]
pub(crate) async fn learn_one(app: &App) -> Option<&'static str> {
    let turn = claim(app).await.unwrap()?;
    let outcome = process(app, &turn).await.ok();
    let _ = sqlx::query(
        "UPDATE queue_runs SET learn_pending=false,token=NULL,lease_until=NULL
         WHERE id=$1 AND token=$2 AND stage='sent'",
    )
    .bind(turn.id)
    .bind(turn.token)
    .execute(&app.db)
    .await;
    outcome
}

pub async fn run_learning(app: App, mut drain: tokio::sync::watch::Receiver<()>) {
    loop {
        let result = tokio::select! {
            _=drain.changed()=>return,
            result=claim(&app)=>result,
        };
        let turn = match result {
            Ok(Some(turn)) => turn,
            Ok(None) => {
                sleep(Duration::from_secs(2)).await;
                continue;
            }
            Err(_) => {
                tracing::warn!(event = "notes.claim", outcome = "failed", error = "Storage");
                sleep(Duration::from_secs(10)).await;
                continue;
            }
        };
        match timeout(Duration::from_secs(20), process(&app, &turn)).await {
            Ok(Ok(outcome)) => tracing::info!(event="notes.learn",run_id=%turn.id,outcome),
            Ok(Err(error)) => {
                let (outcome, reason) = match error {
                    Error::Denied => ("denied", "access"),
                    Error::Conflict => ("failed", "conflict"),
                    Error::Invalid => ("failed", "invalid"),
                    Error::Storage => ("failed", "provider"),
                };
                tracing::warn!(event="notes.learn",run_id=%turn.id,outcome,reason);
            }
            Err(_) => {
                tracing::warn!(event="notes.learn",run_id=%turn.id,outcome="timeout",reason="deadline")
            }
        }
        let _ = sqlx::query(
            "UPDATE queue_runs SET learn_pending=false,token=NULL,lease_until=NULL
            WHERE id=$1 AND token=$2 AND stage='sent'",
        )
        .bind(turn.id)
        .bind(turn.token)
        .execute(&app.db)
        .await;
    }
}

#[cfg(test)]
pub(crate) mod tests;
