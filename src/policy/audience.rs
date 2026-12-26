//! Slack membership only. Grants, leases and connection revisions stay live.
//! A successful check is reused for 30 seconds within one lease, so a member
//! removed mid-request keeps that request's reads for up to that long. This is
//! deliberate; docs/slack.md tells admins under Removing someone from a channel.
use super::{App, Job};
use crate::{
    diag::{Class, Fault},
    providers::retry::Temporary,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{sync::Mutex, time::Instant};

#[derive(Default)]
pub(crate) struct Audience {
    // One entry per lease, shared by parallel tool calls. No cross-run cache.
    verified: Mutex<Option<Verified>>,
    limited: AtomicBool,
}

struct Verified {
    team: String,
    actor: String,
    channel: String,
    generation: i64,
    token: uuid::Uuid,
    stage: crate::Stage,
    until: Instant,
}

impl Audience {
    #[cfg(test)]
    pub(crate) async fn expire(&self) {
        *self.verified.lock().await = None;
    }

    pub(crate) fn limited(&self) -> bool {
        self.limited.load(Ordering::Acquire)
    }
}

tokio::task_local! {
    static CHECK: (Arc<Audience>, Instant);
}

pub(crate) fn deadline() -> Option<Instant> {
    CHECK.try_with(|(_, end)| *end).ok()
}

// Called only for a Slack read that returned a rate limit. Retry the same
// request, including its roster cursor. Never restart the entire roster.
pub(crate) async fn wait(attempt: usize, after: Duration) -> bool {
    let (state, end) = CHECK.with(Clone::clone);
    state.limited.store(true, Ordering::Release);
    let delay = after.max(Duration::from_secs(1));
    let retry = attempt < 3 && delay < end.saturating_duration_since(Instant::now());
    tracing::warn!(
        event = "provider.retry",
        provider = "slack",
        operation = "audience",
        reason = "rate_limited",
        attempt,
        retry,
        delay_secs = delay.as_secs(),
        "Slack audience verification throttled"
    );
    if retry {
        tokio::time::sleep(delay).await;
    }
    retry
}

fn limited_error() -> anyhow::Error {
    anyhow::Error::from(Temporary(Duration::ZERO)).context(Fault::new(
        Class::RateLimited,
        "Slack audience rate limited",
    ))
}

pub(crate) fn failure(error: anyhow::Error) -> crate::agent::Failure {
    if crate::diag::classify(&error).0 == Class::RateLimited {
        crate::agent::Failure::Read(crate::broker::ReadFailure::RateLimited)
    } else {
        crate::agent::Failure::Revoked
    }
}

pub(crate) async fn verify_audience(app: &App, job: &Job) -> anyhow::Result<()> {
    let mut cache = job.audience.verified.lock().await;
    if job.audience.limited() {
        return Err(limited_error());
    }
    if cache.as_ref().is_some_and(|v| {
        v.team == job.team_id
            && v.actor == job.actor
            && v.channel == job.channel
            && v.generation == job.generation
            && v.token == job.token
            && v.stage == job.stage
            && Instant::now() < v.until
    }) {
        return Ok(());
    }
    *cache = None;
    let remaining = (job.deadline - chrono::Utc::now())
        .to_std()
        .unwrap_or_default();
    let end = Instant::now() + remaining.saturating_sub(Duration::from_secs(2));
    let check = async {
        // An app has no membership to look up. What it posted is already in
        // the channel, and its run answers there and nowhere else.
        let person = (!job.automated()).then_some(job.actor.as_str());
        if let Some(id) = person {
            let actor = app.slack.member(id).await?;
            anyhow::ensure!(
                actor.eligible && actor.team_id == job.team_id && actor.id == id,
                "unverified audience"
            );
        }
        let channel = app.slack.channel(&job.channel, person).await?;
        anyhow::ensure!(channel.id == job.channel, "unverified audience");
        Ok::<_, anyhow::Error>(())
    };
    let result =
        tokio::time::timeout_at(end, CHECK.scope((job.audience.clone(), end), check)).await;
    let result = match result {
        Err(_) if job.audience.limited() => return Err(limited_error()),
        other => other?,
    };
    let limited = result
        .as_ref()
        .is_err_and(|e| crate::diag::classify(e).0 == Class::RateLimited);
    job.audience.limited.store(limited, Ordering::Release);
    result?;
    *cache = Some(Verified {
        team: job.team_id.clone(),
        actor: job.actor.clone(),
        channel: job.channel.clone(),
        generation: job.generation,
        token: job.token,
        stage: job.stage,
        until: Instant::now() + Duration::from_secs(30),
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn long_retry_after_is_honored_only_inside_an_audience_check() {
        use axum::{Router, response::IntoResponse, routing::get};
        use std::sync::atomic::AtomicUsize;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let count = Arc::new(AtomicUsize::new(0));
        let hits = count.clone();
        let server = tokio::spawn(async move {
            let router = Router::new().route(
                "/",
                get(move || {
                    let n = hits.fetch_add(1, Ordering::Relaxed);
                    async move {
                        if n == 1 {
                            return axum::Json(serde_json::json!({"ok":true})).into_response();
                        }
                        (
                            axum::http::StatusCode::TOO_MANY_REQUESTS,
                            [("retry-after", "6")],
                        )
                            .into_response()
                    }
                }),
            );
            axum::serve(listener, router).await.unwrap()
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let read = |seconds| {
            CHECK.scope(
                (
                    Arc::default(),
                    Instant::now() + Duration::from_secs(seconds),
                ),
                crate::providers::retry::read("slack", client.get(&url), 1024),
            )
        };
        let start = Instant::now();
        read(15).await.unwrap();
        assert!(start.elapsed() >= Duration::from_secs(6));
        assert!(matches!(
            failure(read(1).await.unwrap_err()),
            crate::agent::Failure::Read(crate::broker::ReadFailure::RateLimited)
        ));
        assert_eq!(count.load(Ordering::Relaxed), 3);
        server.abort();
    }
}
