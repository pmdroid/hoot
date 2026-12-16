//! The receipt transaction queues a bit, never a copy of a conversation.
//! The sent stage has no delivery owner, so its lease belongs to maintenance.
mod content;
mod extract;
mod facts;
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
    notes::{Audience, Error, Scope, Source, maintenance::Draft},
    settings,
};
use chrono::{DateTime, Utc};
use facts::Fact;
use std::time::Duration;
use tokio::time::{sleep, timeout};
use uuid::Uuid;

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
        extract: impl AsyncFnOnce(&str) -> Result<extract::Batch, Error>,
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
        let batch = extract(&prompt).await?;
        let facts = thread.validate(batch);
        if facts.is_empty() {
            return Ok("skipped");
        }
        let mut pending = Vec::new();
        for (fact, current, at) in facts {
            let path = fact.path();
            let ticket = worker
                .admit_claim(app, &audience, &path, source.clone(), self.token)
                .await?;
            pending.push((fact, path, ticket, current, at));
        }
        for _ in 0..3 {
            let files = audience.search(app, "").await?;
            let mut changes = Vec::new();
            for (fact, path, ticket, current, at) in &pending {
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
                            expires_at: *at + chrono::Duration::days(30),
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
    turn.learn(app, async |text| {
        let key = settings::run_secret(app, "openrouter", turn.scope_revision)
            .await
            .map_err(|_| Error::Denied)?;
        let providers = app.providers.clone();
        timeout(
            Duration::from_secs(6),
            extract::run(text, move |body| async move {
                providers.chat(&key, &body).await.ok()
            }),
        )
        .await
        .map_err(|_| Error::Storage)?
    })
    .await
}

#[cfg(test)]
pub(crate) async fn learn_one(app: &App) -> Option<&'static str> {
    let turn = claim(app).await.unwrap()?;
    Some(process(app, &turn).await.unwrap())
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
                let outcome = if error == Error::Denied {
                    "denied"
                } else {
                    "failed"
                };
                tracing::warn!(event="notes.learn",run_id=%turn.id,?error,outcome);
            }
            Err(_) => tracing::warn!(event="notes.learn",run_id=%turn.id,outcome="timeout"),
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
