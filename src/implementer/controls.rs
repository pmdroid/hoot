//! The Implementer's Slack controls: one progress message per job in its
//! thread, with a Stop button bound to that exact job, and the result post.
//!
//! The button's value is the job id and its block is `implementer:<job>`. A
//! click is honoured only when it comes from this installation's Slack app,
//! on Hoot's own progress message for that job (the message ts recorded with
//! the job), in the job's channel and thread, and from the person who started
//! the job. It calls [`jobs::implementation_stop`] directly: it never goes
//! through the chat queue, so it works while the queue is full and while a
//! chat turn runs in the same thread. A click on a finished job, on another
//! message or by someone else changes nothing and only that person is told.
//!
//! Every text here is the host's own, and results are posted as plain text,
//! so nothing a model or a guest wrote becomes a mention or a link.
use anyhow::Result;
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

use super::jobs::{self, Control, Refusal, State, Status};
use crate::slack::{timestamp, valid_id};
use crate::{App, Delivery, EditDelivery};

/// The Stop button's action.
pub(crate) const STOP_ACTION: &str = "hoot_implementer_stop";

/// Slack control characters as entities, so a fallback text cannot mention
/// or link anything.
fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn block_id(job: Uuid) -> String {
    format!("implementer:{job}")
}

fn headline(state: State) -> &'static str {
    match state {
        State::Queued => "Background Implementer is queued.",
        State::Working => "Background Implementer is working in its sandbox.",
        State::Blocked => "Background Implementer is waiting.",
        State::Succeeded => "Background Implementer finished.",
        State::Failed => "Background Implementer stopped without finishing.",
        State::Stopped => "Background Implementer was stopped by the person who started it.",
        State::Expired => "Background Implementer ran out of time.",
        State::Interrupted => {
            "Background Implementer was interrupted by a restart and will not run again."
        }
    }
}

/// The progress message for `status`, without its channel or ts. The Stop
/// button shows only while the job can still be stopped.
pub(crate) fn progress(status: &Status) -> Value {
    let headline = headline(status.state);
    if status.state.is_final() {
        return json!({"text":headline,"blocks":[{
            "type":"section","block_id":block_id(status.id),
            "text":{"type":"plain_text","text":headline}
        }]});
    }
    let plan = crate::plan::PlanSnapshot {
        title: format!(
            "Background Implementer · {} of {} tool calls",
            status.tool_calls, status.max_tool_calls
        ),
        tasks: super::progress::tasks(status),
    };
    let mut body = crate::plan::body(
        &status.channel,
        &status.root,
        &plan,
        "active",
        status.progress_ts.as_deref(),
    );
    let mut details = "Only the person who started it can steer or stop it.".to_owned();
    if status.pending > 0 {
        details.push_str(&format!(" Directions waiting: {}.", status.pending));
    }
    body["text"] = json!(format!(
        "{} {}",
        plan.title,
        plan.tasks.last().map_or(headline, |t| &t.title)
    ));
    body["blocks"].as_array_mut().unwrap().extend([
        json!({
            "type": "actions",
            "block_id": format!("{}:actions", block_id(status.id)),
            "elements": [{
                "type": "button",
                "action_id": STOP_ACTION,
                "value": status.id.to_string(),
                "style": "danger",
                "text": {"type": "plain_text", "text": "Stop"},
            }],
        }),
        json!({"type":"context","elements":[{"type":"plain_text","text":details}]}),
    ]);
    body
}

/// Post the progress message of a newly admitted job and record it, so a
/// Stop click can be matched to it. Returns its ts.
pub(crate) async fn post_progress(app: &App, status: &Status) -> Option<String> {
    let body = progress(status);
    let Delivery::Sent(ts) = app.slack.plan_post(&body).await else {
        tracing::warn!(event = "implementer.progress", outcome = "not_posted", job = %status.id);
        return None;
    };
    match jobs::record_progress_message(app, status.id, &ts).await {
        Ok(true) => Some(ts),
        _ => None,
    }
}

/// Bring the job's progress message up to date with its stored status.
/// Cosmetic: a failure changes nothing else.
pub(crate) async fn refresh(app: &App, job: Uuid) -> Duration {
    let Ok(Some(status)) = jobs::stored(app, job).await else {
        return Duration::ZERO;
    };
    let Some(ts) = &status.progress_ts else {
        return Duration::ZERO;
    };
    let mut body = progress(&status);
    let result = if status.state.is_final() {
        body["channel"] = json!(status.channel);
        body["ts"] = json!(ts);
        app.slack.update(&body).await
    } else {
        app.slack.plan_update(&body).await
    };
    match result {
        EditDelivery::Applied(_) => Duration::ZERO,
        EditDelivery::RetryAfter(seconds) => Duration::from_secs(seconds.into()),
        _ => {
            tracing::info!(event = "implementer.progress", outcome = "not_updated", job = %job);
            Duration::ZERO
        }
    }
}

/// Post a job's result in its thread as plain text. True once Slack took it.
pub(crate) async fn post_result(
    app: &App,
    channel: &str,
    root: &str,
    job: Uuid,
    text: &str,
) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let blocks: Vec<Value> = chars
        .chunks(2_900)
        .take(10)
        .map(|part| {
            json!({"type": "section", "text": {"type": "plain_text", "text": part.iter().collect::<String>()}})
        })
        .collect();
    let fallback: String = chars.iter().take(300).collect();
    let body = json!({
        "channel": channel,
        "thread_ts": root,
        "text": escaped(&fallback),
        "blocks": blocks,
        "metadata": {"event_type": "hoot_implementer_result", "event_payload": {"job": job.to_string()}},
        "unfurl_links": false,
        "unfurl_media": false,
    });
    matches!(app.slack.plan_post(&body).await, Delivery::Sent(_))
}

/// What a click on a Stop button came to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Click {
    /// Not an Implementer button. Other handlers may take it.
    NotOurs,
    /// Malformed, or not on the job's own progress message. Ignored.
    Ignored,
    Stopped,
    Refused(Refusal),
}

/// Handle a block action if it is an Implementer Stop button. The payload
/// is already authenticated by the transport.
pub(crate) async fn click(app: &App, p: &Value) -> Result<Click> {
    let Some([action]) = p["actions"].as_array().map(Vec::as_slice) else {
        return Ok(Click::NotOurs);
    };
    if action["action_id"] != STOP_ACTION {
        return Ok(Click::NotOurs);
    }
    let cfg = &app.config;
    let Some(job) = action["value"]
        .as_str()
        .and_then(|v| Uuid::parse_str(v).ok())
    else {
        return Ok(Click::Ignored);
    };
    let (Some(actor), Some(channel), Some(message)) = (
        p["user"]["id"].as_str(),
        p["container"]["channel_id"].as_str(),
        p["container"]["message_ts"].as_str(),
    ) else {
        return Ok(Click::Ignored);
    };
    if p["team"]["id"] != cfg.team_id
        || p["api_app_id"] != cfg.app_id
        || action["type"] != "button"
        || action["block_id"] != format!("{}:actions", block_id(job))
        || p["container"]["type"] != "message"
        || p["container"]["is_ephemeral"] == true
        || p["message"]
            .get("user")
            .is_some_and(|u| u != &cfg.bot_user_id)
        || !valid_id(actor, "UW")
        || !valid_id(channel, "C")
        || !timestamp(message)
    {
        return Ok(Click::Ignored);
    }
    // The click must be on this job's own progress message, in its thread.
    let Some(stored) = jobs::stored(app, job).await? else {
        return Ok(Click::Ignored);
    };
    let thread_matches = |ts: Option<&Value>| ts.is_none_or(|ts| ts == stored.root.as_str());
    if stored.channel != channel
        || stored.progress_ts.as_deref() != Some(message)
        || !thread_matches(p["message"].get("thread_ts"))
        || !thread_matches(p["container"].get("thread_ts"))
    {
        tracing::info!(
            event = "implementer.stop",
            outcome = "ignored",
            reason = "not_the_progress_message",
            job = %job
        );
        return Ok(Click::Ignored);
    }
    let control = Control {
        job,
        channel,
        root: &stored.root,
        actor,
    };
    match jobs::implementation_stop(app, &control).await {
        Ok(_) => {
            tracing::info!(event = "implementer.stop", outcome = "stopped", job = %job);
            refresh(app, job).await;
            Ok(Click::Stopped)
        }
        Err(jobs::Error::Refused(refusal)) => {
            tracing::info!(
                event = "implementer.stop",
                outcome = "refused",
                reason = refusal.reason(),
                job = %job
            );
            let text = match refusal {
                Refusal::NotRequester => "Only the person who started this job can stop it.",
                Refusal::Finished => "This job already ended.",
                _ => "This Stop button no longer applies.",
            };
            let _ = app
                .slack
                .ephemeral(channel, actor, Some(&stored.root), text)
                .await;
            if refusal == Refusal::Finished {
                refresh(app, job).await;
            }
            Ok(Click::Refused(refusal))
        }
        Err(jobs::Error::Db(error)) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(state: State) -> Status {
        Status {
            id: Uuid::from_u128(9),
            state,
            channel: "C1".into(),
            root: "100.000001".into(),
            actor: "U2".into(),
            model: "m/x".into(),
            note: String::new(),
            progress_ts: None,
            deadline: chrono::Utc::now(),
            tool_calls: 2,
            max_tool_calls: 10,
            spend_micros: 0,
            max_spend_micros: 1,
            attempts: 1,
            pending: 1,
            created_at: chrono::Utc::now(),
            finished_at: None,
        }
    }

    #[test]
    fn a_running_job_shows_a_stop_button_bound_to_it() {
        let body = progress(&status(State::Working));
        let button = &body["blocks"][1]["elements"][0];
        assert_eq!(button["action_id"], STOP_ACTION);
        assert_eq!(button["value"], Uuid::from_u128(9).to_string());
        assert_eq!(
            body["blocks"][1]["block_id"],
            format!("implementer:{}:actions", Uuid::from_u128(9))
        );
        assert!(
            body["blocks"][2]["elements"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Directions waiting: 1.")
        );
    }

    #[test]
    fn a_finished_job_has_no_button() {
        for state in [State::Succeeded, State::Stopped, State::Interrupted] {
            let body = progress(&status(state));
            assert_eq!(body["blocks"].as_array().unwrap().len(), 1, "{state:?}");
        }
    }
}
