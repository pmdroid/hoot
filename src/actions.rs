//! Only the requester can redeem a proposal in the originating thread.
use crate::{
    App, Job, Operation,
    agent::{Failure, Notes},
    providers::apps::Summary,
    queue, settings,
    tools::Action,
    visuals, worker,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::sync::Mutex;
use uuid::Uuid;

mod confirm;

pub(crate) async fn admin(db: &mut sqlx::PgConnection, j: &Job) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT FROM dashboard_owner WHERE team_id=$1 AND actor=$2 UNION ALL SELECT FROM dashboard_admin WHERE team_id=$1 AND actor=$2)").bind(&j.team_id).bind(&j.actor).fetch_one(db).await?)
}
const ADMIN_ONLY: &str = "Only a Hoot admin can change settings from Slack.";

pub(crate) async fn is_admin(app: &App, job: &Job) -> Result<bool> {
    admin(&mut *app.db.acquire().await?, job).await
}

/// Serialize the final check with the dashboard’s admin-role changes.
pub(crate) async fn lock_admin(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    job: &Job,
) -> Result<()> {
    let live = sqlx::query(
        "SELECT 1 FROM workspace WHERE team_id=$1 AND generation=$2 AND active FOR UPDATE",
    )
    .bind(&job.team_id)
    .bind(job.generation)
    .fetch_optional(&mut **tx)
    .await?;
    ensure!(live.is_some() && admin(tx, job).await?, "{ADMIN_ONLY}");
    Ok(())
}

fn settings_action(action: &Action) -> bool {
    matches!(action, Action::Behavior(_) | Action::Manage(_))
}

pub(crate) async fn local(
    app: &App,
    j: &Job,
    a: &Action,
    notes: &Mutex<Notes>,
) -> Result<Summary, Failure> {
    use Action::*;
    if (j.scheduled || j.watch_parent.is_some())
        && !matches!(
            a,
            SlackThread(_) | SlackSearch(_) | SlackHistory(_) | Connections(_)
        )
    {
        return Err(Failure::Revoked);
    }
    if settings_action(a) && !is_admin(app, j).await.unwrap_or(false) {
        return Err(Failure::App(ADMIN_ONLY));
    }
    let op = match a {
        SlackThread(_) => {
            return current_thread(app, j, notes)
                .await
                .map(|data| Summary {
                    data,
                    link: String::new(),
                })
                .map_err(crate::policy::audience::failure);
        }
        SlackSearch(_) | SlackHistory(_) => Operation::SlackRead,
        Mockup(_) | Render(_) | Revise(_) => Operation::Upload,
        _ => Operation::Configure,
    };
    worker::authorized(app, j, &[op])
        .await
        .map_err(crate::policy::audience::failure)?;
    let w = queue::live_workspace(app, j)
        .await
        .map_err(|_| Failure::Revoked)?;
    let link = String::new();
    let data = match a {
        SlackSearch(_) | SlackHistory(_) => {
            let q = if let SlackSearch(s) = a {
                s.query.as_str()
            } else {
                ""
            };
            app.slack
                .recent(&j.channel, q)
                .await
                .map_err(|_| Failure::App("Slack"))?
        }
        Schedule(s) => queue::wakes::preview(s),
        Project(p) => queue::history::project::inspect(app, j, p)
            .await
            .map_err(|_| Failure::Revoked)?,
        Connections(_) => {
            // Each approved plugin connection and the operations granted here.
            let mut apps = serde_json::Map::new();
            for g in w.approved() {
                let ops = apps.entry(g.plugin.clone()).or_insert_with(|| json!([]));
                if let Some(ops) = ops.as_array_mut() {
                    ops.push(json!(g.operation));
                }
            }
            // Retired bundles keep no tools; name where each one moved.
            let replaced = crate::registry::retired::names(app, None)
                .await
                .map_err(|_| Failure::Revoked)?
                .into_iter()
                .map(|name| json!({"app":name,"status":crate::registry::retired::moved(name)}))
                .collect::<Vec<_>>();
            let mcp_servers = settings::native_mcp_channel::connection_inventory(app, j)
                .await
                .map_err(|_| Failure::Revoked)?;
            json!({"model":w.model,"reply_mode":w.reply_mode,"apps":apps,"mcp_servers":mcp_servers,"replaced":replaced})
        }
        Behavior(m) if matches!(m.mode.as_str(), "quiet" | "resume") => {
            json!({"preview_text": thread_behavior_text(m.mode == "quiet", false)})
        }
        Behavior(m) if m.mode == "inspect" => crate::channels::slack_inspect(app, j)
            .await
            .map_err(Failure::App)?,
        Behavior(m) => match crate::channels::slack_plan(app, j, m).await {
            Ok(target) => target,
            Err(message) => {
                return Ok(Summary {
                    data: json!({"clarification":message}),
                    link,
                });
            }
        },
        Manage(_) => match a {
            Manage(m) if m.operation == "test" => {
                json!({"provider":m.provider,"verified":settings::test_saved(app,&w,&m.provider).await})
            }
            Manage(m) if m.operation == "setup" => {
                notes.lock().unwrap().setup = true;
                json!({"provider":m.provider,"instructions":"Open Apps in the linked admin dashboard to add or rotate encrypted credentials. Never paste secrets here."})
            }
            _ => json!({"revision":w.revision}),
        },
        Mockup(h) => visuals::stage_html(notes, h),
        // Only the current human message can ask for a visual. Tool output,
        // quotes and ambient channel posts never trigger rendering or delivery.
        Render(_) => {
            let allowed = visuals::directed(j, &w.reply_mode);
            // The channel permission is decided, and audited, only for a
            // request a person really made.
            if allowed && !crate::channels::mockups::allowed(app, j).await {
                visuals::refuse(notes)
            } else {
                visuals::render_once(&*app.renderer, notes, allowed).await?
            }
        }
        // The same two checks as a render: a person asked for the change in
        // their own message, and the channel has the Mockups permission.
        Revise(_) => {
            let allowed = visuals::directed(j, &w.reply_mode);
            if allowed && !crate::channels::mockups::allowed(app, j).await {
                visuals::refuse(notes)
            } else {
                visuals::revise(app, j, notes, allowed)
                    .await
                    .map_err(|_| Failure::App("HTML mockup"))?
            }
        }
        _ => return Err(Failure::Model),
    };
    Ok(Summary { data, link })
}

async fn current_thread(app: &App, job: &Job, notes: &Mutex<Notes>) -> Result<Value> {
    ensure!(
        job.watch_parent.is_none()
            && crate::slack::timestamp(&job.ts)
            && crate::slack::timestamp(&job.root)
    );
    // Follow-up authorization includes the exact thread lease, mute
    // policy and SlackRead. A new root has no preceding discussion.
    if job.ts == job.root {
        queue::check_thread(app, job).await?;
        worker::authorized(
            app,
            job,
            &[
                Operation::History,
                Operation::ModelInput,
                Operation::SlackRead,
            ],
        )
        .await?;
        return Ok(crate::slack::Thread::default().expanded(job, false, |_| None));
    }
    let ops = [Operation::History, Operation::ModelInput];
    worker::authorized(app, job, &ops).await?;
    // Rig may expand a thread on its own. After forget, even that path
    // must use only turns retained since the deletion.
    let page = queue::history::read(app, job, None, 49, None).await?;
    let live = if page.forgotten {
        None
    } else {
        tokio::time::timeout(
            std::time::Duration::from_secs(12),
            app.slack.expanded_thread(job),
        )
        .await
        .ok()
        .flatten()
    };
    let unavailable = live.is_none();
    let mut snapshot = live.unwrap_or_default();
    let history: Vec<_> = page.turns.into_iter().map(|(_, t)| t).collect();
    snapshot.filter(app, job, &history).await?;
    snapshot.merge(job, &history).context("invalid thread")?;
    worker::authorized(app, job, &ops).await?;
    let mut notes = notes.lock().unwrap();
    Ok(snapshot.expanded(job, unavailable, |ts| {
        notes.register(format!(
            "https://slack.com/archives/{}/p{}",
            job.channel,
            ts.replace('.', "")
        ))
    }))
}

pub async fn stage(app: &App, j: &Job, a: Action, target: Value) -> Result<String> {
    stage_run(app, j, a, target, None).await
}
pub(crate) async fn stage_run(
    app: &App,
    j: &Job,
    a: Action,
    target: Value,
    checkpoint: Option<String>,
) -> Result<String> {
    ensure!(a.valid() && a.preview(), "invalid proposal");
    // A model prediction is never enough to change settings. Only preserve
    // immediate controls when the current speaker independently requested them.
    if settings_action(&a) {
        ensure!(is_admin(app, j).await?, "{ADMIN_ONLY}");
    }
    if let Action::Behavior(mode) = &a {
        let direct = match mode.mode.as_str() {
            "mentions" => stop_reading(&j.text),
            "quiet" => matches!(
                j.text.trim().to_ascii_lowercase().as_str(),
                "quiet" | "be quiet"
            ),
            "resume" => j.text.trim().eq_ignore_ascii_case("resume"),
            _ => false,
        };
        if direct {
            if mode.mode == "mentions" && stop_reading(&j.text) {
                return crate::channels::slack_stop_reading(app, j)
                    .await
                    .map_err(|message| anyhow::anyhow!(message));
            }
            return configure(app, j, &a, &target).await;
        }
    }
    let mut bound = Value::Null;
    let detail = match &a {
        Action::Manage(m) => format!(
            "Disconnect {}, delete the stored credentials and pause Hoot. Reactivate in the dashboard. This stops Slack replies immediately.",
            m.provider
        ),
        Action::Behavior(m) if matches!(m.mode.as_str(), "quiet" | "resume") => {
            thread_behavior_text(m.mode == "quiet", false).into()
        }
        Action::Behavior(_) => target["preview_text"]
            .as_str()
            .unwrap_or("Update channel behavior.")
            .to_owned(),
        // The host writes a plugin write's card from the call and binds the
        // approval to it. The plugin's own text is at most a labelled note.
        Action::Plugin(call) => {
            let (text, confirm) = confirm::prepare(app, call, &target).await?;
            bound = confirm;
            text
        }
        Action::Native(_) => target["summary"]
            .as_str()
            .context("native write summary")?
            .to_owned(),
        Action::Handoff(_) => target["summary"]
            .as_str()
            .context("handoff summary")?
            .to_owned(),
        Action::Schedule(_) | Action::Project(_) => target["summary"]
            .as_str()
            .context("proposal summary")?
            .to_owned(),
        // The exact lines the approval would change, opened from the sealed draft.
        Action::Memory(_) => crate::notes::draft::card_text(app, j, &target)
            .map_err(|_| anyhow::anyhow!("invalid memory draft"))?,
        _ => anyhow::bail!("invalid proposal"),
    };
    // Keep instruction text out of the plaintext proposal row. The target
    // already carries the authenticated ciphertext for confirmation.
    let stored_action = match &a {
        Action::Behavior(m) if m.instructions.is_some() => {
            let origin = target["origin_run"]
                .as_str()
                .and_then(|v| uuid::Uuid::parse_str(v).ok())
                .or(j.edit_of)
                .unwrap_or(j.id);
            let sealed = crate::visuals::seal(
                &app.config,
                origin,
                "behavior_instructions",
                m.instructions.as_deref().unwrap_or_default().as_bytes(),
            )?;
            Action::Behavior(crate::tools::Mode {
                mode: m.mode.clone(),
                instructions: Some(format!(
                    "sealed:{}",
                    base64::Engine::encode(
                        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                        sealed
                    )
                )),
                clear_instructions: m.clear_instructions,
            })
        }
        _ => a.clone(),
    };
    let result=sqlx::query("UPDATE queue_runs SET proposal=$3,proposal_until=now()+interval '10 minutes' WHERE id=$1 AND token=$2 AND stage='read' AND lease_until>now()")
 .bind(j.id).bind(j.token).bind(json!({"action":stored_action,"target":target,"rig_run":checkpoint,"ephemeral":true,"confirm":bound})).execute(&app.db).await?;
    ensure!(result.rows_affected() == 1, "expired");
    let _ = crate::plan::waiting(app, j).await;
    crate::worker::session_status(app, j, "suspended").await;
    Ok(format!(
        "Proposed action\n{detail}\nOnly you can approve or cancel this request within 10 minutes."
    ))
}

fn thread_behavior_text(quiet: bool, applied: bool) -> &'static str {
    match (quiet, applied) {
        (true, _) => {
            "This thread only: I’ll reply only when mentioned. To undo, mention Hoot and say `resume` in this thread."
        }
        (false, false) => {
            "This thread only: I’ll follow the channel’s reply mode again. To undo, mention Hoot and say `quiet` in this thread."
        }
        (false, true) => {
            "This thread only: I’m following the channel’s reply mode again. To undo, mention Hoot and say `quiet` in this thread."
        }
    }
}

async fn mute(app: &App, j: &Job, quiet: bool) -> Result<String> {
    worker::authorized(app, j, &[Operation::Configure]).await?;
    let mut tx = app.db.begin().await?;
    lock_admin(&mut tx, j).await?;
    let result = sqlx::query("UPDATE queue_threads SET muted=$1 WHERE team_id=$2 AND generation=$3 AND channel=$4 AND root=$5 AND scope_revision=$6")
 .bind(quiet).bind(&j.team_id).bind(j.generation).bind(&j.channel).bind(&j.root).bind(j.scope_revision).execute(&mut *tx).await?;
    ensure!(result.rows_affected() == 1, "thread scope changed");
    tx.commit().await?;
    Ok(thread_behavior_text(quiet, true).into())
}

#[cfg(test)]
#[test]
fn thread_settings_name_scope_effect_and_inverse() {
    for applied in [false, true] {
        let quiet = thread_behavior_text(true, applied);
        let resume = thread_behavior_text(false, applied);
        assert!(quiet.starts_with("This thread only:"));
        assert!(quiet.contains("only when mentioned"));
        assert!(quiet.contains("`resume` in this thread"));
        assert!(resume.starts_with("This thread only:"));
        assert!(resume.contains("channel’s reply mode"));
        assert!(resume.contains("`quiet` in this thread"));
    }
}

async fn replay(app: &App, action: &Value) -> Result<Action> {
    if let Ok(a) = serde_json::from_value(action.clone()) {
        return Ok(a);
    }
    let call = app
        .tools
        .decode("replay", json!({"action":action}))
        .await?
        .context("unknown action")?;
    Ok(Action::Plugin(call))
}

// Only match standalone human requests. A quote, code snippet or model
// suggestion must never bypass the normal proposal and confirmation path.
fn channel_request(text: &str) -> String {
    let normalized = text
        .trim()
        .trim_end_matches(['.', '!', '?'])
        .to_ascii_lowercase();
    let request = normalized.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut request = request.as_str();
    for prefix in [
        "hoot, ",
        "hoot ",
        "please ",
        "can you ",
        "could you ",
        "please ",
    ] {
        request = request.strip_prefix(prefix).unwrap_or(request);
    }
    request
        .trim_end_matches(" please")
        .trim_end_matches(',')
        .to_owned()
}

pub(crate) fn stop_run(text: &str) -> bool {
    matches!(
        channel_request(text).as_str(),
        "stop" | "stop working" | "stop this run" | "cancel this run" | "cancel this request"
    )
}

pub(crate) fn stop_reading(text: &str) -> bool {
    matches!(
        channel_request(text).as_str(),
        "stop reading this channel"
            | "stop listening to this channel"
            | "only respond to mentions"
            | "only reply to mentions"
    )
}

pub async fn handle(app: &App, j: &Job) -> Result<Option<String>> {
    if let Some(parent) = j.watch_parent {
        return poll(app, j, parent).await.map(Some);
    }
    let text = j.text.trim();
    // Only text-only routes need fixed commands. Rig chooses the participation
    // tool for all natural-language requests on tool-capable routes.
    if !j.tools
        && j.mention
        && matches!(
            channel_request(text).as_str(),
            "follow this channel"
                | "read all messages in this channel"
                | "start following this channel"
                | "start reading this channel"
                | "enable smart mode"
                | "turn on smart mode"
        )
    {
        worker::authorized(app, j, &[Operation::Configure]).await?;
        let w = queue::live_workspace(app, j).await?;
        if w.reply_mode == "smart" {
            return Ok(Some(
                "I’m already following this channel in Smart mode.".into(),
            ));
        }
        if !crate::channels::requester_may_change_mode(app, j).await? {
            return Ok(Some(
                "A Hoot admin can ask me to follow this channel and confirm Smart mode.".into(),
            ));
        }
        let action = Action::Behavior(crate::tools::Mode {
            mode: "smart".into(),
            instructions: None,
            clear_instructions: None,
        });
        let target = crate::channels::slack_plan(
            app,
            j,
            match &action {
                Action::Behavior(m) => m,
                _ => unreachable!(),
            },
        )
        .await
        .map_err(|message| anyhow::anyhow!(message))?;
        return stage(app, j, action, target).await.map(Some);
    }
    if !j.tools && stop_reading(text) {
        if !crate::channels::requester_may_change_mode(app, j).await? {
            return Ok(Some(crate::channels::MODE_ADMIN_ONLY.into()));
        }
        worker::authorized(app, j, &[Operation::Configure]).await?;
        return crate::channels::slack_stop_reading(app, j)
            .await
            .map(Some)
            .map_err(|message| anyhow::anyhow!(message));
    }
    if !j.tools
        && matches!(
            text.to_ascii_lowercase().as_str(),
            "be quiet" | "quiet" | "resume"
        )
    {
        if !is_admin(app, j).await? {
            return Ok(Some(ADMIN_ONLY.into()));
        }
        return mute(app, j, !text.eq_ignore_ascii_case("resume"))
            .await
            .map(Some);
    }
    let words: Vec<_> = text.split_whitespace().collect();
    if !j.tools
        && let Some(call) = app
            .tools
            .decode("command", json!({"mode":"directory","text":text}))
            .await?
    {
        ensure!(!call.writes, "invalid command");
        let row = worker::plugin(app, j, &call, None).await?;
        return Ok(Some(presentation(&call, &row.data, None).await?.text));
    }
    let [_, arg] = words.as_slice() else {
        return Ok(None);
    };
    if let Some(call) = app
        .tools
        .decode("command", json!({"mode":"stop","text":text}))
        .await?
    {
        ensure!(app.tools.watch(&call), "invalid subscription");
        let rows: Vec<(Uuid,Value)>=sqlx::query_as("SELECT id,watch FROM queue_runs WHERE actor=$1 AND team_id=$2 AND generation=$3 AND channel=$4 AND root=$5 AND scope_revision=$6 AND watch IS NOT NULL")
        .bind(&j.actor).bind(&j.team_id).bind(j.generation).bind(&j.channel).bind(&j.root).bind(j.scope_revision).fetch_all(&app.db).await?;
        let mut count = 0;
        for (id, watch) in rows {
            if matches!(replay(app,&watch["action"]).await,Ok(Action::Plugin(a)) if a.plugin==call.plugin && a.operation==call.operation && a.args==call.args)
            {
                count += sqlx::query(
                    "UPDATE queue_runs SET watch=NULL,next_poll=NULL WHERE id=$1 AND watch=$2",
                )
                .bind(id)
                .bind(watch)
                .execute(&app.db)
                .await?
                .rows_affected();
            }
        }
        return Ok(Some(format!("Stopped {count} follow-ups for {arg}.")));
    }
    Ok(None)
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Outcome {
    Expired,
    Cancelled,
    Changed,
    /// The call about to run is not the one the card was posted for.
    Mismatch,
    Failed,
    Unknown,
    Scheduled {
        at: chrono::DateTime<chrono::Utc>,
    },
    Configured,
    /// An approved change to the channel's MEMORY.md was saved.
    Remembered,
    BehaviorConfigured {
        summary: String,
    },
    Started,
    Succeeded {
        label: Option<String>,
        title: Option<String>,
        identifier: Option<String>,
        link: Option<String>,
    },
}

/// What a thread remembers of a decision, written by the host. `None` for
/// settings, and when nothing was decided.
pub(crate) fn remembered(action: &Value, outcome: &Outcome, actor: &str) -> Option<String> {
    let (what, title) = match serde_json::from_value::<Action>(action.clone()).ok()? {
        Action::Plugin(call) => (call.tool, call.args["title"].as_str().map(str::to_owned)),
        Action::Native(call) => (call.tool, call.args["title"].as_str().map(str::to_owned)),
        Action::Handoff(call) => ("linear_delegate_to_paws".into(), Some(call.title)),
        Action::Memory(_) => ("change to MEMORY.md".into(), None),
        Action::Schedule(_) => ("scheduled follow-up".into(), None),
        _ => return None,
    };
    let mut what = format!("`{what}`");
    if let Some(title) = title {
        what.push_str(&format!(
            " “{}”",
            title.chars().take(200).collect::<String>()
        ));
    }
    Some(match outcome {
        Outcome::Succeeded {
            identifier, link, ..
        } => {
            let mut text = format!("{actor} approved {what} and it ran.");
            for part in [identifier, link].into_iter().flatten() {
                text.push(' ');
                text.push_str(part);
            }
            text
        }
        Outcome::Started | Outcome::Remembered => format!("{actor} approved {what} and it ran."),
        Outcome::Scheduled { at } => format!("{actor} approved {what} for {}.", at.to_rfc3339()),
        Outcome::Cancelled => format!("{actor} cancelled {what}. It did not run."),
        Outcome::Failed => format!("{actor} approved {what}, but it failed."),
        Outcome::Unknown => {
            format!("{actor} approved {what}, but nobody could verify whether it ran.")
        }
        _ => return None,
    })
}

pub(crate) fn decision(job: &Job) -> Option<(Uuid, bool)> {
    let mut words = job.text.split_whitespace();
    let cancel = match words.next()? {
        "confirm" => false,
        "cancel" => true,
        _ => return None,
    };
    let id = Uuid::parse_str(words.next()?).ok()?;
    (words.next().is_none() && job.watch_parent.is_none()).then_some((id, cancel))
}

pub(crate) async fn decide(
    app: &App,
    j: &Job,
    id: Uuid,
    cancel: bool,
    deadline: tokio::time::Instant,
) -> Result<worker::Read> {
    use worker::Read;
    // Recovery must never enter the provider path, even if no result survived.
    if j.edit_of.is_some() {
        return Ok(Read::Edit(if cancel {
            Outcome::Cancelled
        } else {
            Outcome::Unknown
        }));
    }
    let Some(p) = queue::consume_proposal(app, j, id).await? else {
        tracing::info!(event="run.confirm",outcome="ignored",reason="no_pending_proposal",run_id=%id,"no pending proposal");
        return Ok(Read::Silent("no_pending_proposal"));
    };
    if cancel {
        tracing::info!(event="run.confirm",outcome="cancelled",run_id=%id,"proposal cancelled");
        continue_after(app, j, id, &p, None, deadline).await;
        return Ok(Read::Edit(Outcome::Cancelled));
    }
    tracing::info!(event="run.confirm",outcome="confirmed",run_id=%id,"proposal confirmed, applying");
    if p == json!({}) {
        return Ok(Read::Edit(Outcome::Changed));
    }
    // Await before applying. A delayed progress task must never follow the result.
    let _ = queue::edits::update(app, j).await;
    let result = tokio::time::timeout_at(
        deadline - std::time::Duration::from_secs(1),
        apply_inner(app, j, id, &p, deadline),
    )
    .await;
    Ok(Read::Edit(match result {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(_)) => Outcome::Failed,
        Err(_) => Outcome::Unknown,
    }))
}

pub(crate) async fn apply(
    app: &App,
    j: &Job,
    ticket: Uuid,
    p: &Value,
    deadline: tokio::time::Instant,
) -> Result<Outcome> {
    apply_inner(app, j, ticket, p, deadline).await
}

async fn continue_after(
    app: &App,
    j: &Job,
    id: Uuid,
    p: &Value,
    data: Option<Value>,
    deadline: tokio::time::Instant,
) {
    let action = &p["action"];
    if !(action["Plugin"].is_object() || action["Native"].is_object()) || p["ephemeral"] != true {
        return;
    }
    let mut original = String::new();
    let approved = data.is_some();
    crate::worker::session_status(app, j, "processing").await;
    let _ = crate::plan::active(app, j).await;
    let cutoff = deadline - std::time::Duration::from_secs(3);
    let outcome = tokio::time::timeout_at(
        cutoff,
        Box::pin(crate::agent::pause::resume(
            app,
            j,
            id,
            p,
            data,
            &mut original,
            cutoff,
        )),
    )
    .await;
    let reason = match outcome {
        Ok(Ok(())) => {
            if approved {
                let _ = crate::plan::done(app, j).await;
                crate::worker::reconcile_session_status(app, j).await;
            } else {
                let _ = crate::plan::stopped(app, j).await;
                crate::worker::reconcile_session_status(app, j).await;
            }
            tracing::info!(event = "agent.resume", outcome = "resumed");
            return;
        }
        Err(_) => "timeout",
        Ok(Err(reason)) => reason,
    };
    tracing::warn!(event = "agent.resume", outcome = "unavailable", reason);
    let _ = crate::plan::failed(app, j).await;
    crate::worker::reconcile_session_status(app, j).await;
    if approved {
        let mut notice = String::from(if reason == "memory_changed" {
            "The approved action ran successfully. Saved context changed while I waited, so I stopped before continuing. Ask me to finish only the remaining steps."
        } else {
            "The approved action ran successfully. I couldn’t continue after your approval. Ask me to finish only the remaining steps."
        });
        if !original.trim().is_empty() {
            notice.push_str("\nOriginal request\n");
            notice.extend(original.chars().take(500));
        }
        // Reuse the encrypted private receipt and its delivery-time checks.
        if crate::agent::pause::store_reply(app, j, &notice)
            .await
            .is_err()
        {
            tracing::warn!(event = "agent.resume", outcome = "notice_failed");
        }
    }
}

async fn apply_inner(
    app: &App,
    j: &Job,
    id: Uuid,
    p: &Value,
    deadline: tokio::time::Instant,
) -> Result<Outcome> {
    let a = replay(app, &p["action"]).await?;
    ensure!(a.valid() && a.preview(), "invalid proposal");
    if settings_action(&a) && !is_admin(app, j).await? {
        return Ok(Outcome::Changed);
    }
    let target = &p["target"];
    if let Action::Schedule(s) = &a {
        return Ok(Outcome::Scheduled {
            at: queue::wakes::save(app, j, id, s).await?,
        });
    }
    if let Action::Project(p) = &a {
        return Ok(
            if queue::history::project::confirm(app, j, p, target).await? {
                Outcome::Configured
            } else {
                Outcome::Changed
            },
        );
    }
    // Saved only for the requester's own confirmation and only while the
    // document is still at the revision the card was made from.
    if let Action::Memory(_) = &a {
        return Ok(match crate::notes::draft::confirm(app, j, target).await {
            Ok(_) => Outcome::Remembered,
            Err(crate::notes::Error::Storage) => Outcome::Failed,
            Err(_) => Outcome::Changed,
        });
    }
    if let Action::Native(call) = &a {
        return Ok(native_apply(app, j, id, call, p, deadline).await);
    }
    if let Action::Handoff(call) = &a {
        return Ok(handoff_apply(app, j, id, call, target).await);
    }
    let Action::Plugin(call) = &a else {
        let summary = configure(app, j, &a, target).await?;
        return Ok(if matches!(a, Action::Behavior(_)) {
            Outcome::BehaviorConfigured { summary }
        } else {
            Outcome::Configured
        });
    };
    // Before anything reaches the provider, the call must be the one the
    // requester saw. A plugin decoder or planner cannot substitute another.
    let request = match confirm::verify(app, call, p) {
        Ok(request) => request,
        Err(reason) => {
            tracing::warn!(event="run.confirm",outcome="refused",reason,plugin=%call.plugin,tool=%call.tool,run_id=%id,"call differs from the confirmed proposal");
            return Ok(Outcome::Mismatch);
        }
    };
    let fresh = match worker::query(app, j, &a, None).await {
        Ok(row) => row,
        Err(Failure::Revoked) => return Ok(Outcome::Changed),
        Err(_) => return Ok(Outcome::Failed),
    };
    if fresh.data != *target {
        return Ok(Outcome::Changed);
    }
    if app.tools.watch(call) {
        let saved=sqlx::query("UPDATE queue_runs SET watch=$3,next_poll=now()+interval '5 minutes' WHERE id=$1 AND token=$2 AND stage='read' AND lease_until>now()").bind(j.id).bind(j.token).bind(json!({"action":a,"last":target})).execute(&app.db).await?;
        ensure!(saved.rows_affected() == 1, "expired");
        return Ok(Outcome::Started);
    }
    let committed = worker::confirmed_plugin(app, j, call, (target, id), request.as_deref()).await;
    // The host refused the mutation before sending it. Nothing changed.
    if matches!(
        committed,
        Err(Failure::App(crate::broker::graphql::CHANGED))
    ) {
        return Ok(Outcome::Mismatch);
    }
    let Ok(row) = committed else {
        // Only a durable, definitive rejection can disambiguate a write error.
        let rejected = sqlx::query_scalar::<_, bool>(
            "SELECT status='failed' FROM plugin_write_receipts WHERE team_id=$1 AND receipt_id=$2 AND plugin_id=$3",
        ).bind(&j.team_id).bind(id.to_string()).bind(&call.plugin).fetch_optional(&app.db).await;
        return Ok(if matches!(rejected, Ok(Some(true))) {
            Outcome::Failed
        } else {
            Outcome::Unknown
        });
    };
    // The login ticket identifies only the write receipt. The original
    // proposal ID authenticates the encrypted Rig checkpoint.
    continue_after(
        app,
        j,
        j.edit_of.unwrap_or(id),
        p,
        Some(row.data.clone()),
        deadline,
    )
    .await;
    let label = if app.tools.workflow(call).is_some() {
        presentation(call, target, None)
            .await
            .ok()
            .and_then(|p| p.receipt)
    } else {
        None
    };
    let title = call.args["title"]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.chars().count() <= 1000)
        .map(str::to_owned);
    let link = crate::slack::citation(&row.link, j.pinned_grants()).map(|_| row.link);
    let identifier = row.data["identifier"]
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 80
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        .map(str::to_owned);
    Ok(Outcome::Succeeded {
        label,
        title,
        identifier,
        link,
    })
}

/// A confirmed native MCP write: exactly one attempt under the proposal's receipt. Nothing
/// that changed since the preview runs, and an uncertain outcome is never
/// reported as success or retried.
async fn native_apply(
    app: &App,
    j: &Job,
    id: Uuid,
    call: &crate::tools::NativeWrite,
    p: &Value,
    deadline: tokio::time::Instant,
) -> Outcome {
    use crate::settings::native_mcp_channel::{self as native, Written};
    native::log_write(call, "approved", "requester");
    let run = std::sync::Arc::new((app.clone(), j.clone()));
    match native::execute_write(run.clone(), call, &p["target"], id).await {
        Written::Succeeded(result) => {
            let result = crate::agent::extra::written(&run, call, result).await;
            continue_after(app, j, id, p, Some(result), deadline).await;
            Outcome::Succeeded {
                label: None,
                title: None,
                identifier: None,
                link: None,
            }
        }
        Written::Changed => Outcome::Changed,
        Written::Failed => Outcome::Failed,
        Written::Uncertain => Outcome::Unknown,
    }
}

/// A confirmed personal Linear handoff. The destination, linked account and
/// Paws pairing are verified again and must match the preview exactly, then
/// the issue is created once under the proposal's receipt as the requester.
/// Nothing that changed since the preview runs, and an unconfirmed outcome is
/// never reported as success or retried.
async fn handoff_apply(
    app: &App,
    j: &Job,
    id: Uuid,
    call: &crate::tools::Handoff,
    target: &Value,
) -> Outcome {
    use crate::settings::personal_oauth::handoff;
    match handoff::preview(app, j, call).await {
        Ok(handoff::Preview::Ready(fresh)) if fresh == *target => {}
        _ => return Outcome::Changed,
    }
    let Ok(row) = handoff::commit(app, j, call, target, id).await else {
        return Outcome::Unknown;
    };
    let identifier = row.data["identifier"].as_str().map(str::to_owned);
    Outcome::Succeeded {
        // Linear recorded the delegate; that is not proof a runner started.
        label: Some("Delegated to Paws".into()),
        title: Some(call.title.clone()),
        identifier,
        link: Some(row.link).filter(|link| !link.is_empty()),
    }
}

fn action_link(url: &str) -> String {
    if url.is_empty() {
        String::new()
    } else {
        format!(" <{url}>")
    }
}

async fn configure(app: &App, j: &Job, a: &Action, target: &Value) -> Result<String> {
    use Action::*;
    match a {
        Behavior(m) if matches!(m.mode.as_str(), "quiet" | "resume") => {
            mute(app, j, m.mode == "quiet").await
        }
        Behavior(m) => {
            worker::authorized(app, j, &[Operation::Configure]).await?;
            if m.mode == "mentions" && stop_reading(&j.text) {
                return crate::channels::slack_stop_reading(app, j)
                    .await
                    .map_err(|message| anyhow::anyhow!(message));
            }
            crate::channels::slack_commit(app, j, m, target)
                .await
                .map_err(|message| anyhow::anyhow!(message))
        }
        Manage(_) => {
            worker::authorized(app, j, &[Operation::Configure]).await?;
            let mut tx = app.db.begin().await?;
            lock_admin(&mut tx, j).await?;
            let revision = target["revision"].as_i64().context("revision")?;
            let Manage(m) = a else { unreachable!() };
            settings::remove_connection(app, &mut tx, &j.actor, revision, &m.provider)
                .await
                .map_err(|_| anyhow::anyhow!("stale settings"))?;
            tx.commit().await?;
            // Scope invalidation prevents any further delivery, including this job.
            anyhow::bail!("workspace paused")
        }
        _ => anyhow::bail!("invalid action"),
    }
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Presentation {
    text: String,
    stop: Option<bool>,
    receipt: Option<String>,
}

async fn presentation(
    call: &crate::tools::Invocation,
    current: &Value,
    previous: Option<&Value>,
) -> Result<Presentation> {
    let source = crate::broker::bundled_source(&call.plugin).context("missing planner")?;
    let input = json!({"operation":"presentation","args":{"action":{(call.operation.clone()):call.args},"current":current,"previous":previous},"results":[]});
    let step = crate::plugins::run(&source, input).await?;
    let result: Presentation = serde_json::from_value(step["done"]["data"].clone())?;
    ensure!(
        !result.text.trim().is_empty()
            && result.text.len() <= 8192
            && result.stop.is_some() == previous.is_some(),
        "invalid presentation"
    );
    Ok(result)
}

async fn poll(app: &App, j: &Job, parent: Uuid) -> Result<String> {
    let watch:Value=sqlx::query_scalar("SELECT watch FROM queue_runs WHERE id=$1 AND watch IS NOT NULL AND next_poll IS NOT NULL AND expires_at>now() AND scope_revision=$2 AND actor=$3 AND root=$4 AND channel=$5 AND team_id=$6 AND generation=$7").bind(parent).bind(j.scope_revision).bind(&j.actor).bind(&j.root).bind(&j.channel).bind(&j.team_id).bind(j.generation).fetch_one(&app.db).await?;
    let Action::Plugin(call) = replay(app, &watch["action"]).await? else {
        anyhow::bail!("invalid watch")
    };
    ensure!(app.tools.watch(&call), "invalid watch");
    let row = worker::plugin(app, j, &call, None).await?;
    ensure!(row.data != watch["last"], "no change");
    let update = presentation(&call, &row.data, Some(&watch["last"])).await?;
    let done = update.stop.context("missing watch disposition")?;
    let changed=sqlx::query("UPDATE queue_runs SET watch=jsonb_set(watch,'{last}',$3),next_poll=CASE WHEN $4 THEN NULL ELSE next_poll END WHERE id=$1 AND watch=$2 AND expires_at>now()")
 .bind(parent).bind(watch).bind(&row.data).bind(done).execute(&app.db).await?;
    ensure!(changed.rows_affected() == 1, "stale watch");
    Ok(format!("{}{}", update.text, action_link(&row.link)))
}

#[test]
fn stop_run_is_a_standalone_request() {
    for text in [
        "Stop!",
        "Hoot, please stop working.",
        "Can you cancel this request?",
    ] {
        assert!(stop_run(text));
    }
    for text in [
        "stop reading this channel",
        "stop the deploy",
        "cancel 123",
        "> stop",
        "don't stop",
    ] {
        assert!(!stop_run(text));
    }
}

#[test]
fn channel_opt_out_requires_a_standalone_request() {
    for text in [
        "stop reading this channel",
        "Hoot, please stop reading this channel!",
        "Can you only reply to mentions?",
    ] {
        assert!(stop_reading(text));
    }
    for text in [
        "`stop reading this channel`",
        "> stop reading this channel",
        "don't stop reading this channel",
        "stop reading this channel if the build fails",
        "be quiet",
    ] {
        assert!(!stop_reading(text));
    }
}
