//! A claimed job is a snapshot, never an authorization grant. Recheck the live
//! audience and scope at provider and delivery boundaries without holding locks.
mod http;
use anyhow::{Context as _, Result, ensure};
pub(crate) use http::current as current_connection;
use std::{sync::Arc, time::Duration};
use tokio::time::{sleep, timeout};
use tracing::Instrument;

use crate::{
    Access, App, Delivery, Evidence, Job, Operation, Source, Stage,
    agent::{self, Failure, Gap},
    policy,
    providers::sentry_url,
    queue, settings, telemetry,
};

mod learning;
#[cfg(test)]
pub(crate) use learning::learn_one;
pub use learning::run_learning;

/// Only the maintenance worker can construct the capability for note writes.
pub(crate) struct NoteMaintenance(());
#[cfg(test)]
pub(crate) const TEST_MAINTENANCE: NoteMaintenance = NoteMaintenance(());

pub(crate) async fn query(
    app: &App,
    job: &Job,
    action: &crate::tools::Action,
    commit: Option<&serde_json::Value>,
) -> Result<crate::providers::apps::Summary, Failure> {
    if let crate::tools::Action::Plugin(call) = action {
        if commit.is_some() {
            return Err(Failure::Revoked);
        }
        return plugin(app, job, call, None).await;
    }
    let provider = action.provider();
    // Each denial ends the run as revoked. Log which check refused it.
    let denied = |reason: &'static str, hint: &'static str| {
        tracing::warn!(
            event = "tool.denied",
            provider,
            reason,
            hint,
            "tool call denied"
        );
        Failure::Revoked
    };
    if !action.valid() || (commit.is_some() && !action.writes()) {
        return Err(denied("invalid_action", "report the run_id"));
    }
    queue::live_workspace(app, job)
        .await
        .map_err(|_| Failure::Revoked)?
        .approved()
        .find(|g| g.plugin == provider)
        .ok_or(Failure::Revoked)?;
    let key = settings::load_secret(app, provider, Some(job.scope_revision), action.writes())
        .await
        .map(zeroize::Zeroizing::new)
        .map_err(|_| {
            denied(
                "credential",
                "connect or reconnect the provider in Apps for this channel's scope",
            )
        })?;
    policy::verify_audience(app, job).await.map_err(|_| {
        denied(
            "audience",
            "the speaker or channel is no longer eligible, check channel approval",
        )
    })?;
    let w = queue::live_workspace(app, job)
        .await
        .map_err(|_| denied("scope_changed", "channel scope changed, ask again"))?;
    let access = if action.writes() {
        Access::Write
    } else {
        Access::Read
    };
    let request = policy::Request::plugin(job, provider, access);
    if !policy::allow(app, &w, &request, &app.db)
        .await
        .unwrap_or(false)
    {
        tracing::info!(
            event = "policy.deny",
            operation = ?request.operation,
            reason = "tool_scope",
            "tool access denied"
        );
        return Err(Failure::Revoked);
    }
    if matches!(
        action,
        crate::tools::Action::SentryProjects(_) | crate::tools::Action::SentryEnvironments(_)
    ) {
        return crate::providers::sentry::discovery(&*app.providers, &key, &w, action)
            .await
            .map_err(|e| Failure::provider_error("sentry", &e));
    }
    app.providers
        .query(&key, &w, action, commit)
        .await
        .map_err(|e| Failure::provider_error(provider, &e))
}
/// A manifest tool without a provider binding. The same checks run for a Rig
/// call, a replayed preview and a confirmed commit: the live audience and the
/// plugin's read or write grant here, then the invocation against this
/// build's manifest, its connection and capabilities on the live grants, and
/// the plugin's result.
pub(crate) async fn plugin(
    app: &App,
    job: &Job,
    call: &crate::tools::Invocation,
    commit: Option<(&serde_json::Value, uuid::Uuid)>,
) -> Result<crate::providers::apps::Summary, Failure> {
    let live = plugin_scope(app, job, call).await?;
    if app.tools.registry.get(&call.plugin).is_ok() {
        http::run(app, job, &live, call, commit).await
    } else {
        app.tools
            .execute(call, &live, commit.map(|(target, _)| target))
            .await
    }
}

async fn plugin_scope(
    app: &App,
    job: &Job,
    call: &crate::tools::Invocation,
) -> Result<crate::Workspace, Failure> {
    let access = if call.writes {
        Access::Write
    } else {
        Access::Read
    };
    policy::verify_audience(app, job)
        .await
        .map_err(|_| Failure::Revoked)?;
    let w = queue::live_workspace(app, job)
        .await
        .map_err(|_| Failure::Revoked)?;
    let request = policy::Request::plugin(job, &call.plugin, access);
    if !policy::allow(app, &w, &request, &app.db)
        .await
        .map_err(|_| Failure::Revoked)?
    {
        tracing::info!(event = "policy.deny", plugin = %call.plugin, reason = "policy", "plugin call denied");
        return Err(Failure::Revoked);
    }
    let grant = w.grant(&call.plugin, access).ok_or(Failure::Revoked)?;
    http::current(app, grant)
        .await
        .map_err(|_| Failure::Revoked)?;
    Ok(w)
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
    if let Err(e) = policy::verify_audience(app, job).await {
        let c = telemetry::cause(&e);
        tracing::info!(
            event = "policy.deny",
            reason = "audience_unverified",
            cause = c.detail,
            code = c.code.as_deref(),
            "requester or channel no longer verified"
        );
        return Err(e);
    }
    let live = queue::live_workspace(app, job).await?;
    if let Some(grants) = &job.grants {
        for grant in grants.iter() {
            http::current(app, grant).await?;
        }
    }
    let reading_thread = follow_up(job)
        && (ops.contains(&Operation::History) || ops.contains(&Operation::ModelInput));
    if reading_thread {
        queue::check_thread(app, job).await?;
    }
    for op in ops
        .iter()
        .copied()
        .chain(reading_thread.then_some(Operation::SlackRead))
    {
        if !policy::allow(app, &live, &policy::Request::job(job, op), &app.db).await? {
            tracing::info!(
                event = "policy.deny",
                operation = ?op,
                reason = "policy",
                "access denied"
            );
            anyhow::bail!("access denied")
        }
    }
    crate::recall::recheck(app, job).await
}

/// The fixed lookup reads through the same live grant as a plugin tool.
async fn authorized_plugin(app: &App, job: &Job, plugin: &str) -> Result<()> {
    policy::verify_audience(app, job).await?;
    let live = queue::live_workspace(app, job).await?;
    let request = policy::Request::plugin(job, plugin, Access::Read);
    ensure!(
        policy::allow(app, &live, &request, &app.db).await?,
        "access denied"
    );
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

fn response(
    registry: &crate::broker::Registry,
    text: &str,
    links: &std::collections::BTreeMap<String, String>,
    source: &Source,
) -> Result<String> {
    // Filter model tokens before expanding references. Never mine thread text for links.
    let clean = text
        .lines()
        .map(|line| {
            let unsafe_token = |part: &str| {
                let lower = part.to_ascii_lowercase();
                [
                    "://",
                    "www.",
                    "<@",
                    "<!",
                    "mailto:",
                    "javascript:",
                    "<data:",
                    "<slack:",
                ]
                .iter()
                .any(|needle| lower.contains(needle))
            };
            if !unsafe_token(line) {
                return line.to_owned();
            }
            line.split_whitespace()
                .filter(|part| !unsafe_token(part))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned();
    let mut answer = String::new();
    let mut rest = clean.as_str();
    while let Some((prefix, tail)) = rest.split_once("[[ref:") {
        answer.push_str(prefix);
        let Some((id, suffix)) = tail.split_once("]]") else {
            rest = tail;
            break;
        };
        if let Some(url) = links.get(id)
            && (registry.citation(url).is_some() || crate::slack::citation(url, source).is_some())
        {
            answer.push_str(&format!("<{url}>"));
        }
        rest = suffix;
    }
    answer.push_str(rest);
    let answer = answer.trim().to_owned();
    ensure!(
        !answer.is_empty() && answer.len() <= crate::limits::ANSWER_BYTES && !answer.contains('\0'),
        "invalid response"
    );
    Ok(answer)
}

async fn lookup(app: &App, job: &Job, minutes: u32) -> Result<Evidence> {
    ensure!((1..=60).contains(&minutes), "invalid window");
    let key = settings::run_secret(app, "sentry", job.scope_revision).await?;
    authorized_plugin(app, job, "sentry").await?;
    // Read only the project the run's grant names. The job's own copy must agree.
    let target = source(job);
    let pinned: Source = job
        .grants
        .as_ref()
        .and_then(|g| {
            g.iter()
                .find(|g| g.plugin == "sentry" && g.operation == Access::Read)
        })
        .and_then(|g| serde_json::from_value(g.resource.clone()).ok())
        .context("no Sentry grant")?;
    ensure!(
        (
            &pinned.org,
            &pinned.project,
            &pinned.project_id,
            &pinned.environment
        ) == (
            &target.org,
            &target.project,
            &target.project_id,
            &target.environment
        ),
        "access denied"
    );
    let evidence = app
        .providers
        .issues(&key, &target, minutes)
        .await
        .map_err(|error| match Failure::provider_error("sentry", &error) {
            Failure::App(_) => Failure::Unavailable,
            other => other,
        })?;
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
    Ok(evidence)
}

/// Failure replies carry a run reference, a prefix of the run ID, so an
/// operator can find the run in the journal from the Slack thread.
fn failure_reply(job: &Job, reason: &'static str, text: String) -> String {
    tracing::warn!(
        event = "run.investigate",
        outcome = "failed",
        reason,
        "investigation failed"
    );
    format!("{text}\nReference: {}", telemetry::reference(job.id))
}

const NO_DATA: &str = "I couldn't verify the Sentry results. Try this lookup again later.";

fn explain(job: &Job, gap: Gap, answer: Option<String>) -> Read {
    let (reason, message) = gap.description();
    let Some(text) = answer else {
        return Read::notice(failure_reply(job, reason, message.into()));
    };
    tracing::info!(
        event = "run.investigate",
        outcome = "partial",
        reason,
        "investigation result"
    );
    Read::notice(format!(
        "{text}\nReference: {}",
        telemetry::reference(job.id)
    ))
}

fn follow_up(job: &Job) -> bool {
    job.ts != job.root && job.watch_parent.is_none() && !job.ts.starts_with("button:")
}

struct Initial {
    history: Vec<crate::Turn>,
    thread: Option<serde_json::Value>,
}

async fn initial(app: &App, job: &Job) -> Result<Initial> {
    let mut history = queue::history(app, job).await?;
    crate::providers::openrouter::compact::history(&mut history);
    let mut thread = None;
    if follow_up(job) {
        if let Some(summary) = crate::slack::handoff::continuation(app, job).await? {
            history.push(summary);
        }
        let mut snapshot = timeout(Duration::from_secs(12), app.slack.thread(job))
            .await
            .ok()
            .flatten();
        authorized(app, job, &[Operation::History, Operation::ModelInput])
            .await
            .context("job authorization lost")?;
        if let Some(live) = &mut snapshot {
            live.filter(app, job, &history).await?;
        }
        thread = Some(
            snapshot
                .and_then(|t| t.context(job, &history))
                .unwrap_or(serde_json::Value::Null),
        );
    }
    Ok(Initial { history, thread })
}

#[cfg(test)]
pub(crate) async fn investigate(
    app: &App,
    job: &Job,
    deadline: tokio::time::Instant,
    limits: crate::limits::Limits,
) -> Result<Read> {
    let context = initial(app, job).await?;
    investigate_with_context(app, job, deadline, &context, limits).await
}

async fn investigate_with_context(
    app: &App,
    job: &Job,
    deadline: tokio::time::Instant,
    initial: &Initial,
    limits: crate::limits::Limits,
) -> Result<Read> {
    if let Some(reply) = crate::actions::handle(app, job).await? {
        return Ok(Read::notice(reply));
    }
    if job.text.trim().is_empty() {
        return Ok(explain(job, Gap::Context, None));
    }
    if job.text.len() > 6000 {
        return Ok(explain(job, Gap::Size, None));
    }
    let history = &initial.history;
    let question = match &initial.thread {
        Some(serde_json::Value::Null) => return Ok(Read::notice("I couldn't read the original Slack post. Could you paste the alert or share the incident time window?".into())),
        Some(thread) => serde_json::json!({"untrusted_slack_thread":thread,"current":job.text}).to_string(),
        None => job.text.clone(),
    };
    let key = settings::run_secret(app, "openrouter", job.scope_revision).await?;
    let mut limits = limits;
    authorized(app, job, &[Operation::ModelInput])
        .await
        .map_err(|_| anyhow::anyhow!("job authorization lost"))?;
    match app.providers.model_limits(&key, &job.model).await {
        Ok((window, output)) => {
            limits.context = limits.context.min(window.unwrap_or(usize::MAX));
            limits.model_output = output.unwrap_or(u64::MAX);
        }
        Err(_) => {
            return Ok(Read::notice(failure_reply(
                job,
                "model_temporary",
                "I couldn't verify the model's context window. Please try again in a moment."
                    .into(),
            )));
        }
    }
    // Rig owns the handlers for this run. Capture trusted scope here, never in tool arguments.
    let key = Arc::new(key);
    let scope = Arc::new((app.clone(), job.clone()));
    let model_scope = scope.clone();
    let result = Box::pin(agent::run(
        agent::Input {
            limits,
            deadline: deadline - Duration::from_secs(2),
            model: &job.model,
            tools: job.tools,
            history: if initial.thread.is_some() {
                &[]
            } else {
                history
            },
            question: &question,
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
                    .map_err(|e| e.downcast::<Failure>().unwrap_or(Failure::Revoked))
            }
        },
    ))
    .await;
    let failed = |reason, text| Ok(Read::notice(failure_reply(job, reason, text)));
    match result {
        Ok(answer) => {
            let notes = answer.notes;
            if notes.render_failed {
                return Ok(explain(
                    job,
                    Gap::Renderer,
                    Some(crate::visuals::fallback(
                        notes.html.as_deref().unwrap_or_default(),
                        &answer.text,
                        crate::visuals::RENDER_FAILED,
                    )),
                ));
            }
            if let Some(question) = notes.clarification {
                return Ok(explain(job, Gap::Context, Some(question)));
            }
            if let Some((action, target)) = notes.draft {
                return crate::actions::stage(app, job, action, target)
                    .await
                    .map(Read::notice);
            }
            if let Some(visual) = notes.visual {
                return crate::visuals::save(app, job, visual, &answer.text)
                    .await
                    .map(Read::notice);
            }
            // Generated markup never reaches Slack, even if the model pasted it.
            if (notes.html.is_some() || crate::visuals::requested(&job.text))
                && crate::artifacts::has_markup(&answer.text)
            {
                return Ok(Read::notice(crate::visuals::NO_MARKUP.into()));
            }
            let Ok(mut text) = response(
                &app.tools.registry,
                &answer.text,
                &notes.links,
                &source(job),
            ) else {
                return Ok(explain(job, Gap::Incomplete, None));
            };
            if notes.setup {
                text.push_str(&format!(
                    " Open <{}> to manage connections.",
                    app.config.public_url
                ));
            }
            Ok(match notes.gap {
                Some(Gap::Empty) => {
                    tracing::info!(
                        event = "run.investigate",
                        outcome = "answered",
                        reason = Gap::Empty.description().0,
                        "investigation result"
                    );
                    Read::Answer {
                        text,
                        eligible: !notes.setup,
                    }
                }
                Some(gap) => explain(job, gap, Some(text)),
                None => Read::Answer {
                    text,
                    eligible: !notes.setup,
                },
            })
        }
        Err(Failure::Stopped(gap)) => Ok(explain(job, gap, None)),
        Err(Failure::Missing(provider)) => failed(
            "connection_missing",
            format!(
                "The {provider} connection is missing. Ask a Hoot admin to connect it in Apps."
            ),
        ),
        Err(Failure::App(provider)) => failed(
            "provider_failed",
            format!("I couldn't verify the {provider} result in this channel's approved scope."),
        ),
        Err(Failure::Temporary(_)) => Ok(explain(job, Gap::Upstream, None)),
        Err(Failure::Model) => Ok(explain(job, Gap::Unknown, None)),
        Err(Failure::Unavailable) => failed("provider_failed", NO_DATA.into()),
        Err(Failure::Revoked) => anyhow::bail!("job authorization lost"),
    }
}

pub(crate) enum Read {
    Answer { text: String, eligible: bool },
    Silent(&'static str),
}

impl Read {
    fn notice(text: String) -> Self {
        Self::Answer {
            text,
            eligible: false,
        }
    }
}

// Keep the status inside the read lease. A detached update could arrive
// after delivery or clear another participant's next turn.
async fn read_turn(app: &App, job: &Job) -> Result<Read> {
    let mut limits = app.config.limits.resolve(&job.text);
    let remaining = (job.deadline - chrono::Utc::now())
        .to_std()
        .unwrap_or_default();
    let deadline = tokio::time::Instant::now()
        + limits
            .duration
            .min(remaining.saturating_sub(Duration::from_secs(2)));
    tokio::time::timeout_at(deadline, read_with_limits(app, job, deadline, &mut limits)).await?
}

async fn read_with_limits(
    app: &App,
    job: &Job,
    deadline: tokio::time::Instant,
    limits: &mut crate::limits::Limits,
) -> Result<Read> {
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
    let initial = tokio::time::timeout_at(deadline, initial(app, job)).await??;
    if !job.mention
        && job.watch_parent.is_none()
        && !crate::actions::stop_reading(&job.text)
        && queue::live_workspace(app, job).await?.reply_mode == "smart"
    {
        let started = std::time::Instant::now();
        let decision = timeout(
            Duration::from_secs(12),
            crate::providers::openrouter::should_engage(
                app,
                job,
                &initial.history,
                initial.thread.as_ref(),
                limits,
            ),
        )
        .await;
        let elapsed_ms = telemetry::ms(started.elapsed());
        match decision {
            Ok(Ok(true)) => {
                tracing::info!(
                    event = "run.smart",
                    outcome = "engage",
                    elapsed_ms,
                    "Smart mode will answer"
                );
                authorized(app, job, &[Operation::Deliver]).await?
            }
            Ok(Ok(false)) => {
                tracing::info!(
                    event = "run.smart",
                    outcome = "silent",
                    reason = "smart_declined",
                    elapsed_ms,
                    "Smart mode stays silent"
                );
                return Ok(Read::Silent("smart_declined"));
            }
            Ok(Err(e)) => {
                let c = telemetry::cause(&e);
                tracing::warn!(
                    event = "run.smart",
                    outcome = "silent",
                    reason = "smart_unavailable",
                    cause = c.detail,
                    code = c.code.as_deref(),
                    elapsed_ms,
                    "Smart decision unavailable, staying silent"
                );
                return Ok(Read::Silent("smart_unavailable"));
            }
            Err(_) => {
                tracing::warn!(
                    event = "run.smart",
                    outcome = "silent",
                    reason = "smart_timeout",
                    elapsed_ms,
                    "Smart decision timed out, staying silent"
                );
                return Ok(Read::Silent("smart_timeout"));
            }
        }
    }
    // Visual buttons: a private download finishes here without a thread post.
    // Regenerate continues as the original request with the same checks.
    let original;
    let job = match crate::visuals::prepare(app, job).await? {
        None => job,
        Some(crate::visuals::Prepared::Done) => return Ok(Read::Silent("visual_private_reply")),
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
            tracing::warn!(
                event = "slack.reaction",
                outcome = "failed",
                reason = "reaction_unavailable",
                cause = "Check the reactions:write scope",
                "Slack owl reaction unavailable"
            );
        }
    };
    if job.watch_parent.is_none() {
        progress("is working…");
    }
    let (_, answer) = tokio::join!(
        acknowledge,
        investigate_with_context(app, job, deadline, &initial, *limits)
    );
    answer
}

tokio::task_local! {
    static PROGRESS: tokio::sync::watch::Sender<&'static str>;
}

pub(crate) fn progress(label: &'static str) {
    let _ = PROGRESS.try_with(|tx| tx.send_replace(label));
}

async fn guarded_read(app: &App, job: &Job) -> Result<Result<Read>> {
    let (tx, mut rx) = tokio::sync::watch::channel("");
    let work = PROGRESS.scope(tx, queue::guard(app, job, Box::pin(read_turn(app, job))));
    tokio::pin!(work);
    if job.watch_parent.is_some() {
        return work.await;
    }
    tokio::select! {
        biased;
        answer = &mut work => return answer,
        _ = rx.changed() => ()
    }
    let ready = async {
        sleep(Duration::from_millis(500)).await;
        authorized(app, job, &[Operation::Deliver]).await
    };
    tokio::select! {
        biased;
        answer = &mut work => return answer,
        access = ready => if access.is_err() { return work.await; }
    }
    // Cosmetic calls have a short independent deadline. Even on a network
    // timeout the first request may have reached Slack, so always clear it.
    let status = |label| timeout(Duration::from_secs(1), app.slack.working(job, label));
    let (done, mut stop) = tokio::sync::oneshot::channel();
    let run = async {
        let answer = work.await;
        let _ = done.send(());
        answer
    };
    let updates = async {
        let mut last = "is working…";
        let shown = status(last).await;
        if !matches!(shown, Ok(Ok(()))) {
            return shown;
        }
        loop {
            tokio::select! {
                _ = &mut stop => return shown,
                _ = sleep(Duration::from_secs(5)) => ()
            }
            let label = *rx.borrow();
            if label != last {
                let access = tokio::select! {
                    _ = &mut stop => return shown,
                    access = authorized(app, job, &[Operation::Deliver]) => access
                };
                if access.is_err() {
                    return shown;
                }
                last = *rx.borrow();
                let result = status(last).await;
                if !matches!(result, Ok(Ok(()))) {
                    return result;
                }
            }
        }
    };
    let (shown, answer) = tokio::join!(updates, run);
    if !matches!(shown, Ok(Ok(()))) {
        tracing::debug!(
            event = "slack.status",
            outcome = "failed",
            "thread status unavailable"
        );
    }
    let _ = status("").await;
    answer
}

fn finish(outcome: &'static str, reason: &'static str, started: std::time::Instant) {
    let elapsed_ms = telemetry::ms(started.elapsed());
    match outcome {
        "sent" | "silent" => {
            tracing::info!(
                event = "run.finish",
                outcome,
                reason,
                elapsed_ms,
                "run finished"
            )
        }
        _ => tracing::warn!(
            event = "run.finish",
            outcome,
            reason,
            elapsed_ms,
            "run finished"
        ),
    }
}

/// Report a released delivery: another attempt, or the final outcome when
/// claims have stopped. A late Socket Mode echo can still confirm the reply.
fn retried(job: &Job, reason: &'static str, last: &'static str, started: std::time::Instant) {
    if job.attempts >= queue::MAX_ATTEMPTS {
        finish(last, reason, started);
    } else {
        tracing::info!(
            event = "queue.retry",
            outcome = "scheduled",
            reason,
            delay_ms = 1000u64 << job.attempts.clamp(0, 20),
            elapsed_ms = telemetry::ms(started.elapsed()),
            "run scheduled for another attempt"
        );
    }
}

async fn job_catalog(app: &App, job: &Job) -> Result<Arc<agent::Catalog>> {
    #[cfg(test)]
    if app.tools.revision() != agent::Catalog::bundled()?.revision() {
        return Ok(app.tools.clone());
    }
    Ok(crate::registry::load(app, Some(job)).await?.tools.clone())
}

pub async fn process(app: &App, job: &Job) -> Result<()> {
    let mut scoped = app.clone();
    scoped.tools = job_catalog(app, job).await?;
    let app = &scoped;
    let started = std::time::Instant::now();
    match job.stage {
        Stage::Read => {
            if crate::slack::handoff::requested(job) {
                return queue::guard(app, job, Box::pin(crate::slack::handoff::handle(app, job)))
                    .await?;
            }
            let Ok(read) = guarded_read(app, job).await else {
                // A failed heartbeat already logged the reason. Leave the row
                // for its current owner or for recovery after expiry.
                return Ok(());
            };
            match read {
                Ok(Read::Answer {
                    text: answer,
                    eligible,
                }) => {
                    // Host setup links and partial-answer references are appended
                    // after model validation. Keep them inside the persisted envelope.
                    let (answer, eligible) = if answer.len() > crate::limits::ANSWER_BYTES {
                        (
                            failure_reply(job, "context_limit", Gap::Size.description().1.into()),
                            false,
                        )
                    } else {
                        (answer, eligible)
                    };
                    queue::complete_turn(app, job, &answer, eligible).await?;
                    tracing::info!(
                        event = "run.read",
                        outcome = "answered",
                        chars = answer.chars().count(),
                        elapsed_ms = telemetry::ms(started.elapsed()),
                        "answer ready for delivery"
                    );
                    Ok(())
                }
                Ok(Read::Silent(reason)) => {
                    queue::cancel(app, job).await?;
                    finish("silent", reason, started);
                    Ok(())
                }
                // A new lease is needed after a worker crash. A denied or unverifiable
                // actor must never receive a fallback message or enter shared history.
                Err(e) => {
                    let c = telemetry::cause(&e);
                    queue::cancel(app, job).await?;
                    let reason = if e.is::<tokio::time::error::Elapsed>() {
                        "read_timeout"
                    } else if c.detail == Some("access denied") {
                        "policy_denied"
                    } else if c.detail == Some("job authorization lost") {
                        "authorization_lost"
                    } else {
                        c.reason
                    };
                    tracing::warn!(
                        event = "run.read",
                        outcome = "cancelled",
                        reason,
                        cause = c.detail,
                        code = c.code.as_deref(),
                        "run cancelled without a reply"
                    );
                    finish("cancelled", reason, started);
                    Ok(())
                }
            }
        }
        Stage::Send => {
            let Some(answer) = job.answer.as_deref() else {
                queue::cancel(app, job).await?;
                finish("cancelled", "answer_missing", started);
                return Ok(());
            };
            if queue::guard(app, job, authorized(app, job, &[Operation::Deliver]))
                .await?
                .is_err()
            {
                queue::cancel(app, job).await?;
                finish("cancelled", "delivery_denied", started);
                return Ok(());
            }
            if let Some(visual) = crate::visuals::stored(app, job).await? {
                return crate::visuals::deliver(app, job, visual, started).await;
            }
            let delivery = queue::dispatch(app, job, app.slack.post(job, answer)).await?;
            settle(app, job, delivery, started).await
        }
        Stage::Reconcile => {
            // Never re-post after an ambiguous write. A verified Socket Mode
            // receipt also closes the run, even if the worker has restarted.
            if let Ok(Some(ts)) = queue::guard(app, job, app.slack.reconcile(job)).await? {
                queue::confirm(app, job, &ts).await?;
                if !more_parts(job) {
                    finish("sent", "reconciled", started);
                }
            } else {
                queue::uncertain(app, job).await?;
                if job.attempts >= queue::MAX_ATTEMPTS {
                    finish("unconfirmed", "no_slack_receipt", started);
                } else {
                    tracing::info!(
                        event = "queue.retry",
                        outcome = "waiting",
                        reason = "awaiting_receipt",
                        "waiting for the Slack echo; never re-posting"
                    );
                }
            }
            Ok(())
        }
    }
}

fn more_parts(job: &Job) -> bool {
    job.slack_parts
        .as_ref()
        .is_some_and(|parts| parts.len() > 1)
}

/// Record the outcome of one marked Slack post.
pub(crate) async fn settle(
    app: &App,
    job: &Job,
    delivery: Delivery,
    started: std::time::Instant,
) -> Result<()> {
    match delivery {
        Delivery::Sent(ts) => {
            queue::confirm(app, job, &ts).await?;
            if !more_parts(job) {
                finish("sent", "delivered", started);
            }
        }
        Delivery::Rejected => {
            queue::cancel(app, job).await?;
            finish("failed", "slack_rejected", started);
        }
        Delivery::Retry => {
            queue::retry(app, job).await?;
            retried(job, "slack_rate_limited", "exhausted", started);
        }
        Delivery::Uncertain => {
            queue::uncertain(app, job).await?;
            retried(job, "delivery_uncertain", "unconfirmed", started);
        }
    }
    Ok(())
}

pub async fn run(app: App, mut drain: tokio::sync::watch::Receiver<()>) {
    loop {
        let claim = tokio::select! {
            biased;
            _ = drain.changed() => return,
            result = queue::claim(&app) => result,
        };
        match claim {
            Ok(Some(job)) => {
                let span = telemetry::run_span(&job);
                async {
                    tracing::info!(event = "queue.claim", outcome = "claimed", "run claimed");
                    if let Err(e) = process(&app, &job).await {
                        let c = telemetry::cause(&e);
                        tracing::warn!(
                            event = "run.interrupted",
                            outcome = "lease_lost",
                            reason = c.reason,
                            cause = c.detail,
                            code = c.code.as_deref(),
                            "work interrupted or lease invalidated, the run will be retried or expire"
                        );
                    }
                }
                .instrument(span)
                .await;
                telemetry::NOISE.reset("queue.claim");
            }
            Ok(None) => sleep(Duration::from_millis(400)).await,
            Err(e) => {
                if let Some(suppressed) = telemetry::NOISE.allow("queue.claim") {
                    let c = telemetry::cause(&e);
                    tracing::error!(
                        event = "queue.claim",
                        outcome = "failed",
                        reason = c.reason,
                        cause = c.detail,
                        code = c.code.as_deref(),
                        suppressed,
                        "queue unavailable"
                    );
                }
                sleep(Duration::from_secs(3)).await;
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::telemetry::capture::Capture;

    // Failure, retry and terminal events name the run through its span and
    // never carry the question or answer.
    #[tokio::test]
    async fn failure_retry_and_finish_events_correlate_without_content() {
        let (log, _guard) = Capture::start();
        let mut job = crate::fixtures::job("100.000001");
        let Read::Answer {
            text: reply,
            eligible: false,
        } = (async { explain(&job, Gap::Incomplete, None) })
            .instrument(telemetry::run_span(&job))
            .await
        else {
            panic!("expected a failure notice")
        };
        let reference = telemetry::reference(job.id);
        assert_eq!(
            reply,
            format!(
                "{}\nReference: {reference}",
                Gap::Incomplete.description().1
            )
        );
        let started = std::time::Instant::now();
        async {
            retried(&job, "slack_rate_limited", "exhausted", started);
            finish("silent", "smart_declined", started);
        }
        .instrument(telemetry::run_span(&job))
        .await;
        job.attempts = queue::MAX_ATTEMPTS;
        async { retried(&job, "delivery_uncertain", "unconfirmed", started) }
            .instrument(telemetry::run_span(&job))
            .await;
        log.assert_safe(&["private-", "OpenRouter"]);
        let events = log.events();
        assert_eq!(events.len(), 4);
        for e in &events {
            assert_eq!(e["span.run_id"], job.id.to_string());
            assert!(e["span.run_id"].starts_with(&reference));
        }
        assert_eq!(events[0]["event"], "run.investigate");
        assert_eq!(events[0]["reason"], "incomplete_reply");
        assert_eq!(events[1]["event"], "queue.retry");
        assert_eq!(events[1]["delay_ms"], "2000");
        assert_eq!(events[1]["span.attempt"], "1");
        assert_eq!(
            (events[2]["event"].as_str(), events[2]["outcome"].as_str()),
            ("run.finish", "silent")
        );
        assert_eq!(events[2]["level"], "INFO");
        assert_eq!(events[3]["outcome"], "unconfirmed");
        assert_eq!(events[3]["level"], "WARN");
        assert_eq!(events[3]["span.attempt"], "5");
    }

    // Admission records why a message was skipped, with a Slack reference
    // and no message text, before it touches the database.
    #[tokio::test]
    async fn ignored_admission_names_reason_and_event_reference() {
        let (log, _guard) = Capture::start();
        let app = crate::fixtures::offline_app();
        let event = crate::Event {
            event_id: "Ev01ABC".into(),
            team_id: "T2".into(),
            channel: "C1".into(),
            root: "100.000001".into(),
            actor: "U2".into(),
            ts: "100.000001".into(),
            text: "private-question".into(),
            mention: true,
        };
        assert!(!queue::admit(&app, &event).await.unwrap());
        let foreign = crate::Event {
            team_id: "T1".into(),
            ..event
        };
        // The pool never connects, so this admission fails and Slack redelivers.
        assert!(queue::admit(&app, &foreign).await.is_err());
        log.assert_safe(&["private-", "U2", "127.0.0.1", "postgres"]);
        let admissions = log.named("slack.admission");
        assert_eq!(admissions.len(), 2);
        assert_eq!(admissions[0]["outcome"], "ignored");
        assert_eq!(admissions[0]["reason"], "other_workspace");
        assert_eq!(admissions[0]["event_ref"], "Ev01ABC");
        assert_eq!(admissions[0]["ts"], "100.000001");
        assert_eq!(admissions[1]["outcome"], "failed");
        assert!(admissions[1]["reason"].starts_with("database"));
        assert_eq!(admissions[1]["level"], "WARN");
    }
    #[test]
    fn preserves_paragraphs_and_final_line_while_filtering_mentions() {
        let body = format!(
            "{}\n\n1. Title <@U1>\n2. Team\n3. Description\nReply when ready.",
            "Intro ".repeat(100).trim()
        );
        assert_eq!(
            response(
                &crate::broker::Registry::bundled(),
                &body,
                &Default::default(),
                &Source::all_projects()
            )
            .unwrap(),
            body.replace(" <@U1>", "")
        );
    }
    #[test]
    fn only_selected_current_evidence_is_linked() {
        let source = Source {
            org: "example".into(),
            project: "app".into(),
            project_id: "5".into(),
            environment: "prod".into(),
        };
        let url = sentry_url(&source, "17").unwrap();
        let links = std::collections::BTreeMap::from([
            ("issue".into(), url.clone()),
            ("repo".into(), "https://github.com/acme/unrelated".into()),
            ("wrong".into(), url.replace("project=5", "project=6")),
            ("bad".into(), "https://example.invalid".into()),
        ]);
        let plain = "42 timeouts between 10:00 and 10:30 UTC.";
        assert_eq!(
            response(&crate::broker::Registry::bundled(), plain, &links, &source).unwrap(),
            plain
        );
        assert_eq!(
            response(
                &crate::broker::Registry::bundled(),
                "See [[ref:issue]].",
                &links,
                &source
            )
            .unwrap(),
            format!("See <{url}>.")
        );
        for token in [
            "[[ref:wrong]]",
            "[[ref:bad]]",
            "[[ref:unknown]]",
            "<https://github.com/acme/unknown|PR>",
            "[label](https://bad.test)",
            "WWW.bad.test",
        ] {
            assert_eq!(
                response(
                    &crate::broker::Registry::bundled(),
                    &format!("Result. {token}"),
                    &links,
                    &source
                )
                .unwrap(),
                "Result."
            );
        }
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
