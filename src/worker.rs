//! A claimed job is a snapshot, never an authorization grant. Recheck the live
//! audience and scope at provider and delivery boundaries without holding locks.
use anyhow::{Result, ensure};
use std::{fmt::Write, sync::Arc, time::Duration};
use tokio::time::{sleep, timeout};

use crate::{
    App, Delivery, Evidence, Job, Operation, Source, Stage, Turn,
    agent::{self, Failure},
    policy,
    providers::sentry_url,
    queue, settings,
};

pub(crate) async fn query(
    app: &App,
    job: &Job,
    action: &crate::tools::Action,
    commit: Option<&serde_json::Value>,
) -> Result<crate::providers::apps::Summary, Failure> {
    let provider = action.provider();
    if !action.valid() || (commit.is_some() && !action.writes()) {
        return Err(Failure::Revoked);
    }
    let key = settings::run_secret(app, provider, job.scope_revision)
        .await
        .map_err(|_| Failure::Revoked)?;
    policy::verify_audience(app, job)
        .await
        .map_err(|_| Failure::Revoked)?;
    let w = queue::live_workspace(app, job)
        .await
        .map_err(|_| Failure::Revoked)?;
    let request = match provider {
        "sentry" => policy::Request::job(job, Operation::SentryRead),
        "datadog" | "linear" | "github" => {
            let (id, op) = if provider == "github" {
                (&w.github_owner, Operation::GithubRead)
            } else if provider == "datadog" {
                (&w.datadog_site, Operation::DatadogRead)
            } else {
                (
                    &w.linear_scope,
                    if action.writes() {
                        Operation::LinearWrite
                    } else {
                        Operation::LinearRead
                    },
                )
            };
            policy::Request {
                connection: provider,
                project_id: id,
                org: "",
                project: "",
                environment: "",
                ..policy::Request::job(job, op)
            }
        }
        _ => return Err(Failure::Revoked),
    };
    if !policy::allow(app, &w, &request, &app.db)
        .await
        .unwrap_or(false)
    {
        return Err(Failure::Revoked);
    }
    if matches!(
        action,
        crate::tools::Action::SentryProjects(_) | crate::tools::Action::SentryEnvironments(_)
    ) {
        return crate::providers::sentry::discovery(&*app.providers, &key, &w, action)
            .await
            .map_err(|_| Failure::App("sentry"));
    }
    app.providers
        .query(&key, &w, action, commit)
        .await
        .map_err(|_| Failure::App(provider))
}
fn source(job: &Job) -> Source {
    Source {
        org: job.org.clone(),
        project: job.project.clone(),
        project_id: job.project_id.clone(),
        environment: job.environment.clone(),
    }
}

pub(crate) async fn authorized(app: &App, job: &Job, ops: &[Operation]) -> Result<()> {
    policy::verify_audience(app, job).await?;
    let live = queue::live_workspace(app, job).await?;
    for &op in ops {
        if !policy::allow(app, &live, &policy::Request::job(job, op), &app.db).await? {
            tracing::info!(run=%job.id,operation=?op,"access denied");
            anyhow::bail!("access denied")
        }
    }
    Ok(())
}

/// A person can request a deterministic lookup even on a text-only route.
/// This parser is called only on the current human's message.
fn explicit(text: &str) -> Option<u32> {
    let mut words = text.split_whitespace();
    if !words.next()?.eq_ignore_ascii_case("sentry") {
        return None;
    }
    let minutes = words.next()?.strip_suffix('m')?.parse().ok()?;
    ((1..=60).contains(&minutes) && words.next().is_none()).then_some(minutes)
}

// Keep bounded complete turns, newest first for selection, then chronological.
fn trim_history(history: &mut Vec<crate::Turn>) {
    let mut budget = 12_000usize;
    let count = history
        .iter()
        .rev()
        .take_while(|t| {
            let Some(left) = budget.checked_sub(t.question.len() + t.answer.len()) else {
                return false;
            };
            budget = left;
            true
        })
        .count();
    history.drain(..history.len() - count);
}

fn response(
    text: &str,
    history: &[Turn],
    evidence: Option<&Evidence>,
    target: &Source,
) -> Result<String> {
    // Model text is never interpreted as a link, command or upload. Citations
    // come from this run or confirmed, same-scope turns at the immutable cutoff.
    let mut answer = text
        .lines()
        .map(|line| {
            if !["://", "www.", "<@", "<!"]
                .iter()
                .any(|needle| line.contains(needle))
            {
                return line.to_owned();
            }
            line.split_whitespace()
                .filter(|part| {
                    !part.contains("://")
                        && !part.contains("www.")
                        && !part.contains("<@")
                        && !part.contains("<!")
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned();
    ensure!(
        !answer.is_empty() && answer.len() <= 8192 && !answer.contains('\0'),
        "invalid response"
    );
    let mut references = Vec::new();
    if let Some(evidence) = evidence {
        write!(answer, "\nSentry · {} – {}", evidence.from, evidence.to)?;
        for issue in &evidence.issues {
            let url = sentry_url(target, &issue.id)?;
            references.push(format!("Sentry #{} · {url}", issue.id));
        }
    } else {
        for turn in history.iter().rev() {
            for line in turn.answer.lines() {
                let Some((id, url)) = line
                    .strip_prefix("Sentry #")
                    .and_then(|s| s.split_once(" · "))
                else {
                    continue;
                };
                if sentry_url(target, id).is_ok_and(|canonical| canonical == url)
                    && references.len() < 5
                    && !references.iter().any(|s| s == line)
                {
                    references.push(line.to_owned());
                }
            }
        }
    }
    for link in references {
        write!(answer, "\n{link}")?;
    }
    Ok(answer)
}

async fn lookup(app: &App, job: &Job, minutes: u32) -> Result<Option<Evidence>> {
    ensure!((1..=60).contains(&minutes), "invalid window");
    let key = settings::run_secret(app, "sentry", job.scope_revision).await?;
    authorized(app, job, &[Operation::SentryRead]).await?;
    let target = source(job);
    let Ok(evidence) = app.providers.issues(&key, &target, minutes).await else {
        return Ok(None);
    };
    ensure!(
        evidence.minutes == minutes && evidence.issues.len() <= 5,
        "invalid evidence"
    );
    for issue in &evidence.issues {
        ensure!(
            sentry_url(&target, &issue.id)? == issue.url,
            "invalid evidence link"
        );
    }
    Ok(Some(evidence))
}

const NO_DATA: &str =
    "I couldn't verify the Sentry results. Try again or ask an admin to check the connection.";
const NO_MODEL: &str =
    "The selected OpenRouter model couldn't answer. Ask an admin to test it in Apps.";

async fn investigate(app: &App, job: &Job) -> Result<String> {
    if let Some(reply) = crate::actions::handle(app, job).await? {
        return Ok(reply);
    }
    if job.text.len() > 6000 {
        return Ok("Please shorten the question and try again.".into());
    }
    let mut history = queue::history(app, job).await?;
    trim_history(&mut history);
    let key = settings::run_secret(app, "openrouter", job.scope_revision).await?;
    // Rig owns the handlers for this run. Capture trusted scope here, never in tool arguments.
    let key = Arc::new(key);
    let scope = Arc::new((app.clone(), job.clone()));
    let model_scope = scope.clone();
    let result = agent::run(
        agent::Input {
            model: &job.model,
            tools: job.tools,
            history: &history,
            question: &job.text,
            explicit: if job.project_id == Source::ALL {
                None
            } else {
                explicit(&job.text)
            },
        },
        Some(scope.clone()),
        move |request| {
            let scope = model_scope.clone();
            let key = key.clone();
            async move {
                let (app, job) = &*scope;
                authorized(app, job, &[Operation::ModelInput])
                    .await
                    .map_err(|_| Failure::Revoked)?;
                app.providers
                    .chat(&key, &request)
                    .await
                    .map_err(Failure::model_error)
            }
        },
        move |minutes| {
            let scope = scope.clone();
            async move {
                let (app, job) = &*scope;
                lookup(app, job, minutes)
                    .await
                    .map_err(|_| Failure::Revoked)?
                    .ok_or(Failure::Unavailable)
            }
        },
    )
    .await;
    match result {
        Ok(answer) => {
            let notes = answer.notes;
            if notes.render_failed {
                return Ok(crate::visuals::RENDER_FAILED.into());
            }
            if let Some(question) = notes.clarification {
                return Ok(question);
            }
            if let Some((action, target)) = notes.draft {
                return crate::actions::stage(app, job, action, target).await;
            }
            if let Some(visual) = notes.visual {
                return crate::visuals::save(app, job, visual, &answer.text).await;
            }
            // Generated markup never reaches Slack, even if the model pasted it.
            if (notes.html.is_some() || crate::visuals::requested(&job.text))
                && crate::artifacts::has_markup(&answer.text)
            {
                return Ok(crate::visuals::NO_MARKUP.into());
            }
            let mut text = response(
                &answer.text,
                if notes.links.is_empty() {
                    &history
                } else {
                    &[]
                },
                answer.evidence.as_ref(),
                &source(job),
            )?;
            for evidence in notes.evidence.iter().skip(1) {
                write!(text, "\nSentry · {} – {}", evidence.from, evidence.to)?;
                for issue in &evidence.issues {
                    if !text.contains(&issue.url) {
                        write!(text, "\nSentry #{} · {}", issue.id, issue.url)?;
                    }
                }
            }
            for link in notes.links {
                if !link.is_empty() && !text.contains(&link) {
                    write!(text, "\n{link}")?;
                }
            }
            for provider in notes.unavailable {
                write!(text, "\n{provider} unavailable.")?;
            }
            Ok(text)
        }
        Err(Failure::Missing(provider)) => Ok(format!(
            "The {provider} connection is missing. Ask a Hoot admin to connect it in Apps."
        )),
        Err(Failure::App(provider)) => Ok(format!(
            "I couldn't verify the {provider} result in this channel's approved scope."
        )),
        Err(Failure::Temporary(_)) => {
            Ok("The model is temporarily unavailable. Please try again in a moment.".into())
        }
        Err(Failure::Model) => Ok(NO_MODEL.into()),
        Err(Failure::Unavailable) => Ok(NO_DATA.into()),
        Err(Failure::Revoked) => anyhow::bail!("job authorization lost"),
    }
}

// Keep the status inside the read lease. A detached update could arrive
// after delivery or clear another participant's next turn.
async fn read_turn(app: &App, job: &Job) -> Result<Option<String>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    tokio::time::timeout_at(
        deadline,
        authorized(
            app,
            job,
            if job.watch_parent.is_some() {
                &[Operation::History, Operation::Discover]
            } else {
                &[Operation::History, Operation::Discover, Operation::Deliver]
            },
        ),
    )
    .await??;
    if !job.mention
        && job.watch_parent.is_none()
        && !crate::actions::stop_reading(&job.text)
        && queue::live_workspace(app, job).await?.reply_mode == "smart"
    {
        match timeout(
            Duration::from_secs(12),
            crate::providers::openrouter::should_engage(app, job),
        )
        .await
        {
            Ok(Ok(true)) => authorized(app, job, &[Operation::Deliver]).await?,
            Ok(Ok(false)) => return Ok(None),
            _ => {
                tracing::warn!(run=%job.id, "Smart decision unavailable, staying silent");
                return Ok(None);
            }
        }
    }
    // Visual buttons: a private download finishes here without a thread post.
    // Regenerate continues as the original request with the same checks.
    let original;
    let job = match crate::visuals::prepare(app, job).await? {
        None => job,
        Some(crate::visuals::Prepared::Done) => return Ok(None),
        Some(crate::visuals::Prepared::Investigate(j)) => {
            original = j;
            &*original
        }
    };
    // Acknowledge the individual human message in parallel with the investigation.
    // The thread status delay must not include time spent waiting for reactions.add.
    let acknowledge = async {
        if job.watch_parent.is_none()
            && !job.ts.starts_with("button:")
            && !matches!(
                timeout(Duration::from_secs(2), app.slack.acknowledge(job)).await,
                Ok(Ok(()))
            )
        {
            tracing::warn!(run=%job.id,"Slack owl reaction unavailable. Check reactions:write");
        }
    };
    let (_, answer) = tokio::join!(acknowledge, investigate_with_status(app, job, deadline));
    answer.map(Some)
}

async fn investigate_with_status(
    app: &App,
    job: &Job,
    deadline: tokio::time::Instant,
) -> Result<String> {
    let work = tokio::time::timeout_at(deadline, investigate(app, job));
    tokio::pin!(work);
    if job.watch_parent.is_some() {
        return work.await?;
    }
    let ready = async {
        sleep(Duration::from_millis(500)).await;
        authorized(app, job, &[Operation::Deliver]).await
    };
    tokio::select! {
        biased;
        answer = &mut work => return answer?,
        access = ready => if access.is_err() { return work.await?; }
    }
    // Cosmetic calls have a short independent deadline. Even on a network
    // timeout the first request may have reached Slack, so always clear it.
    let status = |busy| timeout(Duration::from_secs(1), app.slack.working(job, busy));
    let (_, answer) = tokio::join!(status(true), work);
    let _ = status(false).await;
    answer?
}

pub async fn process(app: &App, job: &Job) -> Result<()> {
    match job.stage {
        Stage::Read => {
            match read_turn(app, job).await {
                Ok(Some(answer)) => queue::complete(app, job, &answer).await,
                // A new lease is needed after a worker crash. A denied or unverifiable
                // actor must never receive a fallback message or enter shared history.
                _ => queue::cancel(app, job).await,
            }
        }
        Stage::Send => {
            let Some(answer) = job.answer.as_deref() else {
                return queue::cancel(app, job).await;
            };
            if authorized(app, job, &[Operation::Deliver]).await.is_err() {
                return queue::cancel(app, job).await;
            }
            if let Some(visual) = crate::visuals::stored(app, job).await? {
                return crate::visuals::deliver(app, job, visual).await;
            }
            if !queue::mark_sending(app, job).await? {
                return Ok(());
            }
            let delivery = app.slack.post(job, answer).await;
            settle(app, job, delivery).await
        }
        Stage::Reconcile => {
            // Never re-post after an ambiguous write. A verified Socket Mode
            // receipt also closes the run, even if the worker has restarted.
            if let Ok(Some(ts)) = app.slack.reconcile(job).await {
                queue::confirm(app, job, &ts).await
            } else {
                queue::uncertain(app, job).await
            }
        }
    }
}

/// Record the outcome of one marked Slack post.
pub(crate) async fn settle(app: &App, job: &Job, delivery: Delivery) -> Result<()> {
    match delivery {
        Delivery::Sent(ts) => queue::confirm(app, job, &ts).await,
        Delivery::Rejected => queue::cancel(app, job).await,
        Delivery::Retry => queue::retry(app, job).await,
        Delivery::Uncertain => queue::uncertain(app, job).await,
    }
}

pub async fn run(app: App) {
    loop {
        match queue::claim(&app).await {
            Ok(Some(job)) => {
                if process(&app, &job).await.is_err() {
                    tracing::warn!(run=%job.id,stage=?job.stage,"work interrupted or lease invalidated");
                }
            }
            Ok(None) => sleep(Duration::from_millis(400)).await,
            Err(_) => {
                tracing::error!("queue unavailable");
                sleep(Duration::from_secs(3)).await;
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_paragraphs_and_final_line_while_filtering_mentions() {
        let source = Source {
            org: "example".into(),
            project: "app".into(),
            project_id: "5".into(),
            environment: "prod".into(),
        };
        let body = format!(
            "{}\n\n1. Title <@U1>\n2. Team\n3. Description\nReply when ready.",
            "Intro ".repeat(100).trim()
        );
        assert_eq!(
            response(&body, &[], None, &source).unwrap(),
            body.replace(" <@U1>", "")
        );
    }
    #[test]
    fn fixed_command_only() {
        assert_eq!(explicit("Sentry 30m"), Some(30));
        for input in [
            "sentry 0m",
            "sentry 61m",
            "sentry 2m other",
            "quote: sentry 30m",
            "sentry 24h",
        ] {
            assert_eq!(explicit(input), None)
        }
    }
}
