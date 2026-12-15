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

async fn admin(db: &mut sqlx::PgConnection, j: &Job) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT FROM dashboard_owner WHERE team_id=$1 AND actor=$2 UNION ALL SELECT FROM dashboard_admin WHERE team_id=$1 AND actor=$2)").bind(&j.team_id).bind(&j.actor).fetch_one(db).await?)
}
pub(crate) async fn local(
    app: &App,
    j: &Job,
    a: &Action,
    notes: &Mutex<Notes>,
) -> Result<Summary, Failure> {
    use Action::*;
    let op = match a {
        SlackThread(_) => {
            return current_thread(app, j, notes)
                .await
                .map(|data| Summary {
                    data,
                    link: String::new(),
                })
                .map_err(|_| Failure::Revoked);
        }
        SlackSearch(_) | SlackHistory(_) => Operation::SlackRead,
        Mockup(_) | Render(_) => Operation::Upload,
        _ => Operation::Configure,
    };
    worker::authorized(app, j, &[op])
        .await
        .map_err(|_| Failure::Revoked)?;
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
        Connections(_) => {
            // Each approved plugin connection and the operations granted here.
            let mut apps = serde_json::Map::new();
            for g in w.approved() {
                let ops = apps.entry(g.plugin.clone()).or_insert_with(|| json!([]));
                if let Some(ops) = ops.as_array_mut() {
                    ops.push(json!(g.operation));
                }
            }
            json!({"model":w.model,"reply_mode":w.reply_mode,"apps":apps})
        }
        Behavior(m) if matches!(m.mode.as_str(), "quiet" | "resume") => json!({}),
        Behavior(m) if m.mode == w.reply_mode => {
            json!({"clarification":format!("This channel is already using {} mode.",w.reply_mode)})
        }
        Behavior(m) if m.mode == "mentions" => json!({"revision":w.revision}),
        Manage(_) | Behavior(_) => {
            let allowed = admin(
                &mut *app.db.acquire().await.map_err(|_| Failure::Revoked)?,
                j,
            )
            .await
            .map_err(|_| Failure::Revoked)?;
            if !allowed && matches!(a, Behavior(_)) {
                return Ok(Summary {
                    data: json!({"clarification":"A Hoot admin needs to request and confirm this change in the channel."}),
                    link,
                });
            }
            if !allowed {
                return Err(Failure::App("Hoot admin operation"));
            }
            match a {
                Manage(m) if m.operation == "test" => {
                    json!({"provider":m.provider,"verified":settings::test_saved(app,&w,&m.provider).await})
                }
                Manage(m) if m.operation == "setup" => {
                    notes.lock().unwrap().setup = true;
                    json!({"provider":m.provider,"instructions":"Open Apps in the linked admin dashboard to add or rotate encrypted credentials. Never paste secrets here."})
                }
                _ => json!({"revision":w.revision}),
            }
        }
        Mockup(h) => visuals::stage_html(notes, &h.html),
        // Only the current human message can ask for a visual. Tool output,
        // quotes and ambient channel posts never trigger rendering or delivery.
        Render(_) => {
            let allowed = visuals::directed(j, &w.reply_mode);
            visuals::render_once(&*app.renderer, notes, allowed).await?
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
    let live = tokio::time::timeout(
        std::time::Duration::from_secs(12),
        app.slack.expanded_thread(job),
    )
    .await
    .ok()
    .flatten();
    let unavailable = live.is_none();
    let mut snapshot = live.unwrap_or_default();
    let history = queue::retained(app, job, 49).await?;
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
    ensure!(a.valid() && a.preview(), "invalid proposal");
    // A model prediction is never enough to change settings. Only preserve
    // immediate controls when the current speaker independently requested them.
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
            return apply(app, j, &a, &target, None).await;
        }
    }
    let detail = match &a {
        Action::Manage(m) => format!(
            "Disconnect {}, delete the stored credentials and pause Hoot. Reactivate in the dashboard. This stops Slack replies immediately.",
            m.provider
        ),
        Action::Behavior(m) if matches!(m.mode.as_str(), "smart" | "all") => format!(
            "Set this channel to {}. Eligible human posts and replies will go to OpenRouter even without a mention, which can increase costs. {} Anyone can say “stop reading this channel” to return to mentions only.",
            m.mode,
            if m.mode == "smart" {
                "Hoot reads new messages and replies only when useful."
            } else {
                "Hoot answers every message."
            }
        ),
        Action::Behavior(m) => format!(
            "Set response mode to {} for this {}.",
            m.mode,
            if matches!(m.mode.as_str(), "quiet" | "resume") {
                "thread"
            } else {
                "channel"
            }
        ),
        Action::Plugin(_) => target["summary"]
            .as_str()
            .context("plugin proposal summary")?
            .to_owned(),
        _ => presentation(&a, &target, None).await?.text,
    };
    let result=sqlx::query("UPDATE queue_runs SET proposal=$3,proposal_until=now()+interval '10 minutes' WHERE id=$1 AND token=$2 AND stage='read' AND lease_until>now()")
 .bind(j.id).bind(j.token).bind(json!({"action":a,"target":target})).execute(&app.db).await?;
    ensure!(result.rows_affected() == 1, "expired");
    Ok(format!(
        "Proposed action\n{detail}\nOnly you can approve or cancel this request within 10 minutes."
    ))
}

async fn mute(app: &App, j: &Job, quiet: bool) -> Result<String> {
    worker::authorized(app, j, &[Operation::Configure]).await?;
    sqlx::query("UPDATE queue_threads SET muted=$1 WHERE team_id=$2 AND generation=$3 AND channel=$4 AND root=$5 AND scope_revision=$6")
 .bind(quiet).bind(&j.team_id).bind(j.generation).bind(&j.channel).bind(&j.root).bind(j.scope_revision).execute(&app.db).await?;
    Ok(if quiet {
        "I’ll stay quiet in this thread unless mentioned."
    } else {
        "This thread follows the channel response mode again."
    }
    .into())
}

// Fixed discovery commands also work with text-only models. Return one page
// verbatim so the model cannot silently skip or invent project names.
async fn directory(app: &App, j: &Job, field: &str, filter: Option<String>) -> Result<String> {
    use crate::tools::Directory;
    let live = queue::live_workspace(app, j).await?;
    if live.grant("linear", crate::Access::Read).is_none() {
        return Ok("Ask an admin to connect Linear in Apps.".into());
    }
    let d = Directory {
        query: filter,
        after: None,
    };
    let a = if field == "teams" {
        Action::Teams(d)
    } else {
        Action::Projects(d)
    };
    if !a.valid() {
        return Ok("Use a name filter of up to 100 characters.".into());
    }
    let data = match worker::query(app, j, &a, None).await {
        Ok(row) => row.data,
        Err(Failure::App(_)) => {
            return Ok(
                "I couldn’t verify Linear access. Ask an admin to check the connection.".into(),
            );
        }
        Err(e) => return Err(e.into()),
    };
    let mut lines = vec![];
    for item in data[field].as_array().context("missing directory")? {
        let name = item["name"].as_str().context("missing name")?;
        let detail = if field == "teams" {
            item["key"].as_str().context("key")?
        } else {
            item["status"].as_str().context("status")?
        };
        lines.push(format!(
            "• {} · {}",
            name.chars().take(220).collect::<String>(),
            detail.chars().take(80).collect::<String>()
        ));
    }
    if lines.is_empty() {
        return Ok(format!("No matching Linear {field} visible to Hoot."));
    }
    let mut reply = format!("Linear {field} visible to Hoot\n{}", lines.join("\n"));
    if !data["next_cursor"].is_null() {
        reply.push_str(&format!(
            "\nShowing the first {} matches. Narrow the list with linear {field} <name>.",
            lines.len()
        ));
    }
    Ok(reply)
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
        if !admin(&mut *app.db.acquire().await?, j).await? {
            return Ok(Some(
                "A Hoot admin can ask me to follow this channel and confirm Smart mode.".into(),
            ));
        }
        let action = Action::Behavior(crate::tools::Mode {
            mode: "smart".into(),
        });
        return stage(app, j, action, json!({"revision":w.revision}))
            .await
            .map(Some);
    }
    if !j.tools && stop_reading(text) {
        let action = Action::Behavior(crate::tools::Mode {
            mode: "mentions".into(),
        });
        let w = queue::live_workspace(app, j).await?;
        return apply(app, j, &action, &json!({"revision":w.revision}), None)
            .await
            .map(Some);
    }
    if !j.tools
        && matches!(
            text.to_ascii_lowercase().as_str(),
            "be quiet" | "quiet" | "resume"
        )
    {
        return mute(app, j, !text.eq_ignore_ascii_case("resume"))
            .await
            .map(Some);
    }
    let words: Vec<_> = text.split_whitespace().collect();
    if !j.tools
        && let [cmd, kind, rest @ ..] = words.as_slice()
        && cmd.eq_ignore_ascii_case("linear")
        && matches!(kind.to_ascii_lowercase().as_str(), "teams" | "projects")
    {
        return directory(
            app,
            j,
            &kind.to_ascii_lowercase(),
            (!rest.is_empty()).then(|| rest.join(" ")),
        )
        .await
        .map(Some);
    }
    let [verb, arg] = words.as_slice() else {
        return Ok(None);
    };
    if *verb == "unfollow" && crate::providers::linear::issue_key(arg).is_ok() {
        let stopped=sqlx::query("UPDATE queue_runs SET watch=NULL,next_poll=NULL WHERE actor=$1 AND team_id=$2 AND generation=$3 AND channel=$4 AND root=$5 AND scope_revision=$6 AND watch->'action'->'Follow'->>'identifier'=$7")
 .bind(&j.actor).bind(&j.team_id).bind(j.generation).bind(&j.channel).bind(&j.root).bind(j.scope_revision).bind(arg).execute(&app.db).await?;
        return Ok(Some(format!(
            "Stopped {} follow-ups for {arg}.",
            stopped.rows_affected()
        )));
    }
    if !matches!(*verb, "confirm" | "cancel") {
        return Ok(None);
    }
    let Ok(id) = Uuid::parse_str(arg) else {
        return Ok(None);
    };
    // Consume before external I/O. An ambiguous response must never cause a second write.
    let proposal = queue::consume_proposal(app, j, id).await?;
    let Some(p) = proposal else {
        tracing::info!(event = "run.confirm", outcome = "ignored", reason = "no_pending_proposal", run_id = %id, "confirmation does not match a pending proposal");
        return Ok(Some("No pending proposal for you in this thread. Check for an earlier confirmation before trying again.".into()));
    };
    if *verb == "cancel" {
        tracing::info!(event = "run.confirm", outcome = "cancelled", run_id = %id, "proposal cancelled");
        return Ok(Some("Proposal cancelled.".into()));
    }
    tracing::info!(event = "run.confirm", outcome = "confirmed", run_id = %id, "proposal confirmed, applying");
    let a: Action = serde_json::from_value(p["action"].clone())?;
    ensure!(a.preview() && a.valid(), "invalid proposal");
    apply(app, j, &a, &p["target"], Some(id)).await.map(Some)
}
fn action_link(url: &str) -> String {
    if url.is_empty() {
        String::new()
    } else {
        format!(" <{url}>")
    }
}

async fn apply(
    app: &App,
    j: &Job,
    a: &Action,
    target: &Value,
    receipt: Option<Uuid>,
) -> Result<String> {
    use Action::*;
    match a {
        Behavior(m) if matches!(m.mode.as_str(), "quiet" | "resume") => {
            mute(app, j, m.mode == "quiet").await
        }
        Behavior(_) | Manage(_) => {
            worker::authorized(app, j, &[Operation::Configure]).await?;
            let mut tx = app.db.begin().await?;
            let restrict = matches!(a, Behavior(m) if m.mode == "mentions");
            ensure!(restrict || admin(&mut tx, j).await?, "admin required");
            let revision = target["revision"].as_i64().context("revision")?;
            if let Manage(m) = a {
                settings::remove_connection(app, &mut tx, &j.actor, revision, &m.provider)
                    .await
                    .map_err(|_| anyhow::anyhow!("stale settings"))?;
                tx.commit().await?;
                // Scope invalidation prevents any further delivery, including this job.
                anyhow::bail!("workspace paused")
            }
            let Behavior(m) = a else { unreachable!() };
            let changed=sqlx::query("WITH bumped AS (
                UPDATE workspace SET reply_mode=CASE WHEN channel=$4 THEN $1 ELSE reply_mode END,revision=revision+1
                WHERE team_id=$2 AND generation=$3 AND active AND revision=$5 RETURNING team_id)
                UPDATE channel_settings SET reply_mode=$1 WHERE team_id IN (SELECT team_id FROM bumped)
                AND generation=$3 AND channel=$4 AND scope_revision=$6 AND active")
                .bind(&m.mode).bind(&j.team_id).bind(j.generation).bind(&j.channel).bind(revision).bind(j.scope_revision).execute(&mut *tx).await?;
            ensure!(changed.rows_affected() == 1, "stale settings");
            if restrict {
                // Fence ambient jobs already queued or in flight, even after a
                // later re-enable. Leave explicit mentions and watches alone.
                sqlx::query("UPDATE queue_runs SET stage='cancelled', token=NULL, lease_until=NULL,
                     text='', answer=NULL, proposal=NULL, proposal_until=NULL
                     WHERE team_id=$1 AND generation=$2 AND channel=$3 AND scope_revision=$4
                     AND id<>$5 AND NOT mention AND watch_parent IS NULL AND stage IN ('read','send')")
                    .bind(&j.team_id).bind(j.generation).bind(&j.channel).bind(j.scope_revision)
                    .bind(j.id).execute(&mut *tx).await?;
            }
            crate::audit(
                &mut tx,
                &j.team_id,
                &j.actor,
                &format!("settings.reply_mode.{}", m.mode),
            )
            .await?;
            tx.commit().await?;
            if restrict {
                return Ok("I’ll only respond to @Hoot mentions in this channel. An admin can mention me to turn Smart mode back on.".into());
            }
            Ok(format!("Channel response mode is now {}.", m.mode))
        }
        // A generic plugin write: repeat the preview under the current
        // manifest and scope, refuse if anything changed, then commit once.
        Plugin(call) => {
            let Ok(fresh) = worker::query(app, j, a, None).await else {
                return Ok(
                    "Could not verify this proposal under the current access. No change made."
                        .into(),
                );
            };
            if fresh.data != *target {
                return Ok("The proposal changed. Request a fresh proposal.".into());
            }
            Ok(
                match worker::plugin(
                    app,
                    j,
                    call,
                    Some((target, receipt.context("missing proposal")?)),
                )
                .await
                {
                    Ok(_) => "Change confirmed.".into(),
                    Err(_) => "Could not confirm the outcome. I won’t retry this change.".into(),
                },
            )
        }
        _ => {
            let Ok(fresh) = worker::query(app, j, a, None).await else {
                return Ok("Could not verify the Linear target. No change made.".into());
            };
            if fresh.data != *target {
                return Ok("Linear changed. Request a fresh proposal.".into());
            }
            if let Follow(f) = a {
                sqlx::query("UPDATE queue_runs SET watch=$3,next_poll=now()+interval '5 minutes' WHERE id=$1 AND token=$2").bind(j.id).bind(j.token).bind(json!({"action":a,"last":target})).execute(&app.db).await?;
                return Ok(format!(
                    "Following {}. Use unfollow {} to stop.\n{}{}",
                    f.identifier,
                    f.identifier,
                    target,
                    action_link(&fresh.link)
                ));
            }
            Ok(match worker::query(app,j,a,Some(target)).await{
 Ok(summary)=>format!("Linear change confirmed. {}",action_link(&summary.link)),
 Err(_)=>"Could not confirm the outcome. Check Linear before trying again. I won’t retry this write.".into()
 })
        }
    }
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Presentation {
    text: String,
    stop: Option<bool>,
}

async fn presentation(
    action: &Action,
    current: &Value,
    previous: Option<&Value>,
) -> Result<Presentation> {
    let source = crate::broker::bundled_source(action.provider()).context("missing planner")?;
    let input = json!({"operation":"presentation","args":{"action":action,"current":current,"previous":previous},"results":[]});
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
    let a: Action = serde_json::from_value(watch["action"].clone())?;
    let Action::Follow(_) = &a else {
        anyhow::bail!("not a follow")
    };
    let row = worker::query(app, j, &a, None).await?;
    ensure!(row.data != watch["last"], "no change");
    let update = presentation(&a, &row.data, Some(&watch["last"])).await?;
    let done = update.stop.context("missing watch disposition")?;
    let changed=sqlx::query("UPDATE queue_runs SET watch=jsonb_set(watch,'{last}',$3),next_poll=CASE WHEN $4 THEN NULL ELSE next_poll END WHERE id=$1 AND watch=$2 AND expires_at>now()")
 .bind(parent).bind(watch).bind(&row.data).bind(done).execute(&app.db).await?;
    ensure!(changed.rows_affected() == 1, "stale watch");
    Ok(format!("{}{}", update.text, action_link(&row.link)))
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
