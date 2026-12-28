//! One rolling summary per authorized Slack root. No Notes or tool access.
use super::*;
use crate::{
    providers::openrouter::{self, history as rig_history},
    queue::history,
};
use rig_agent::completion::{CompletionRequest, Message};
use rig_core::{catalog::ModelSpec, providers::registry::ProviderId};

pub(super) const FORMAT: i32 = 1;

// A model never sees or authors an action handle. Keep the opaque binding
// beside its source timestamp inside the same authenticated checkpoint.
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Snapshot {
    pub summary: String,
    artifacts: Vec<(String, String)>,
}

impl Snapshot {
    async fn references(app: &App, job: &Job, through: i64) -> Result<Vec<(String, String)>> {
        Ok(sqlx::query_as("SELECT h.ts,v.handle FROM visual_artifacts v JOIN thread_turns h
            USING(run_id,team_id,generation,channel,root,scope_revision)
            WHERE v.team_id=$1 AND v.generation=$2 AND v.channel=$3 AND v.root=$4
              AND jsonb_array_length(h.access_scope)=2 AND v.scope_revision=$5 AND h.seq<=$6 AND v.file_id IS NOT NULL
              AND v.expires_at>clock_timestamp() AND (h.expires_at IS NULL OR h.expires_at>clock_timestamp())
            ORDER BY h.seq DESC LIMIT 12")
            .bind(&job.team_id).bind(job.generation).bind(&job.channel).bind(&job.root)
            .bind(job.scope_revision).bind(through).fetch_all(&app.db).await?)
    }

    pub(super) async fn recall(app: &App, job: &Job, c: &history::Checkpoint) -> Result<String> {
        let mut snapshot: Self = serde_json::from_slice(&c.bytes)?;
        ensure!(
            rig_history::valid_summary(&snapshot.summary),
            "invalid checkpoint"
        );
        if !snapshot.artifacts.is_empty() {
            let live = Self::references(app, job, c.through).await?;
            for binding in snapshot.artifacts {
                if live.contains(&binding) && crate::slack::timestamp(&binding.0) {
                    snapshot.summary.push_str(&format!(
                        "\nVisual requested at {}. Use original Slack controls.",
                        binding.0
                    ));
                }
            }
        }
        Ok(snapshot.summary)
    }
}

pub(super) const RECENT: usize = 4096;

async fn access(app: &App, job: &Job) -> Result<()> {
    authorized(app, job, &[Operation::History, Operation::ModelInput]).await
}

pub(crate) async fn process(app: &App, job: &Job) -> Result<bool> {
    let page = history::read(app, job, None, 50, Some(FORMAT)).await?;
    let count = app.config.threads.turns as usize;
    if page.turns.len() < 2 {
        return Ok(false);
    }
    let revision = page.version().to_string();
    let prior = page
        .checkpoint
        .as_ref()
        .map(|c| serde_json::from_slice::<Snapshot>(&c.bytes).map(|s| s.summary))
        .transpose()?;
    // Queue sequence numbers include admissions and excluded replies. Rig
    // uses dense ordinals. Translate back only through this authenticated page.
    let after = u64::from(prior.is_some());
    let turns: Vec<_> = page
        .turns
        .iter()
        .enumerate()
        .map(|(i, (_, t))| rig_history::Turn {
            sequence: after + i as u64 + 1,
            actor: format!("{} at {}", t.actor, t.ts),
            question: t.question.clone(),
            exchanges: vec![],
            answer: format!("Hoot at {}: {}", t.reply_ts, t.answer),
        })
        .collect();
    let prefix = rig_history::Prefix {
        revision: &revision,
        after,
        through: after + turns.len() as u64,
        turns: &turns,
        checkpoint: prior.map(|summary| rig_history::Checkpoint {
            revision: revision.clone(),
            through: after,
            summary,
        }),
    };
    if !prefix
        .needs_summary(count, RECENT)
        .map_err(|_| anyhow::anyhow!("invalid prefix"))?
    {
        return Ok(false);
    }
    ensure!(openrouter::valid_model(&job.model), "invalid model");
    access(app, job).await?;
    let key = settings::run_secret(app, "openrouter", job.scope_revision).await?;
    let (context, output) = app.providers.model_limits(&key, &job.model).await?;
    let limits = app.config.limits.run();
    let output = output.unwrap_or(1024).min(1024);
    let budget = rig_history::Budget {
        model: ModelSpec::new(
            ProviderId::catalog("openrouter").expect("static provider"),
            job.model.clone(),
        ),
        context: limits.context.min(context.unwrap_or(usize::MAX)),
        bytes: limits.bytes,
        tokens: limits.context,
        micros: crate::costs::remaining(app, job).await?.unwrap_or(u64::MAX),
        recent_turns: count,
        recent_tokens: RECENT,
        timeout: Duration::from_secs(12),
    };
    let base = CompletionRequest::new(Message::user("Continue this thread.")).max_tokens(output);
    let window = rig_history::compact_at(
        prefix,
        budget,
        base,
        |req| rig_history::body(&job.model, req).to_string().len(),
        async |n, request| {
            let failed = rig_history::Reply {
                text: None,
                usage: None,
            };
            let body = rig_history::body(&job.model, &request);
            if access(app, job).await.is_err()
                || !matches!(
                    history::reserve(app, job, &page, page.turns[n - 1].0).await,
                    Ok(true)
                )
            {
                return failed;
            }
            let Ok(data) = crate::costs::chat(app, job, &key, &body).await else {
                return failed;
            };
            rig_history::reply(&data, &body).unwrap_or(failed)
        },
    )
    .await
    .map_err(|_| anyhow::anyhow!("summary unavailable"))?;
    tracing::debug!(
        event = "thread.window",
        bytes = window.bytes,
        messages = window.request.chat_history.len(),
        recent = window.recent.len(),
        metered = window.usage.is_some()
    );
    if !window.attempted {
        return Ok(false);
    }
    let Some(next) = window.checkpoint.filter(|c| c.through > after) else {
        anyhow::bail!("summary failed")
    };
    let through = page.turns[(next.through - after - 1) as usize].0;
    let snapshot = Snapshot {
        summary: next.summary,
        artifacts: Snapshot::references(app, job, through).await?,
    };
    let bytes = serde_json::to_vec(&snapshot)?;
    access(app, job).await?;
    ensure!(
        history::publish(app, job, &page, through, FORMAT, &bytes).await?,
        "stale summary"
    );
    Ok(window.gap.is_some() || page.turns.len() == 64)
}

pub async fn run_summaries(app: App, mut drain: tokio::sync::watch::Receiver<()>) {
    loop {
        tokio::select! {_=drain.changed()=>return,_=sleep(Duration::from_secs(2))=>{}}
        let Ok(Some(job)) = history::claim(&app).await else {
            continue;
        };
        let result = timeout(Duration::from_secs(24), process(&app, &job)).await;
        if !matches!(result, Ok(Ok(_))) {
            tracing::warn!(event = "thread.summary", outcome = "unavailable");
        }
        let _ = history::release(&app, &job, matches!(result, Ok(Ok(true)))).await;
    }
}
