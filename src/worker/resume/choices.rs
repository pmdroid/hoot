//! An authenticated user chooses a read result, not an action or permission.
use super::{App, Failure, Job, Operation, Read, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;
use zeroize::Zeroizing;

const MAX_CHOICES: usize = 25;
const MAX_SELECTIONS: usize = 3;
pub(crate) const ACTION: &str = "hoot_choose";
pub(crate) const BLOCK_PREFIX: &str = "choice:";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    label: String,
    value: String,
}

#[derive(Deserialize, Serialize)]
struct Prompt {
    question: String,
    choices: Vec<Choice>,
}

fn plain(raw: &str, max: usize) -> bool {
    !raw.trim().is_empty() && raw.len() <= max && !raw.chars().any(char::is_control)
}

fn value_allowed(raw: &str) -> bool {
    raw.len() <= 128
        && raw.starts_with(|c: char| c.is_ascii_alphanumeric())
        && raw
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b':' | b'-'))
}

impl Prompt {
    fn parse(question: &str, rows: &[Value]) -> Option<Self> {
        if !plain(question, 512) || !(1..=MAX_CHOICES).contains(&rows.len()) {
            return None;
        }
        let choices = rows
            .iter()
            .map(Choice::deserialize)
            .collect::<std::result::Result<Vec<_>, _>>()
            .ok()?;
        let mut seen = std::collections::BTreeSet::new();
        if !choices.iter().all(|choice| {
            plain(&choice.label, 300)
                && choice.label.chars().count() <= 75
                && value_allowed(&choice.value)
                && seen.insert(&choice.value)
        }) {
            return None;
        }
        Some(Self {
            question: question.to_owned(),
            choices,
        })
    }

    fn blocks(&self, ticket: Uuid) -> Value {
        let items: Vec<_> = self
            .choices
            .iter()
            .enumerate()
            .map(|(index, choice)| {
                json!({
                    "text":{"type":"plain_text","text":choice.label,"emoji":false},
                    "value":index.to_string()
                })
            })
            .collect();
        json!([
            {"type":"section","text":{"type":"plain_text","text":self.question,"emoji":false}},
            {"type":"actions","block_id":format!("{BLOCK_PREFIX}{ticket}"),"elements":[{
                "type":"static_select", "action_id":ACTION, "options":items,
                "placeholder":{"type":"plain_text","text":"Choose an option","emoji":false}
            }]}
        ])
    }
}

fn safe_copy(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn fallback(question: &str, rows: &[Value]) -> String {
    let question = if plain(question, 512) {
        question
    } else {
        "Which option should I use?"
    };
    let mut text = safe_copy(question);
    for (count, label) in rows
        .iter()
        .filter_map(|row| row["label"].as_str().filter(|l| plain(l, 300)))
        .enumerate()
    {
        let label = safe_copy(label);
        if count == MAX_CHOICES || text.len() + label.len() > 2500 {
            text.push_str("\nMore options were available. Please narrow your request.");
            break;
        }
        text.push_str("\n• ");
        text.push_str(&label);
    }
    text.push_str("\nReply in this thread with the name you want, not an ID.");
    text
}

#[derive(Clone, Deserialize, Serialize)]
struct Selection {
    source: String,
    label: String,
    value: String,
}

#[derive(Deserialize, Serialize)]
struct Pending {
    call: crate::tools::Invocation,
    prompt: Prompt,
    #[serde(default)]
    past: Vec<Selection>,
}

pub(crate) struct ResumeState {
    ticket: Uuid,
    past: Vec<Selection>,
    taken: AtomicBool,
}

pub(crate) fn take_selection(job: &Job) -> Option<String> {
    let state = job.choice_resume.as_ref()?;
    if state.taken.swap(true, Ordering::AcqRel) {
        return None;
    }
    serde_json::to_string(&state.past).ok()
}

fn with_previous_context(mut text: String, past: &[Selection]) -> String {
    if !past.is_empty() {
        text.push_str("\nPreviously selected: ");
        text.push_str(
            &past
                .iter()
                .map(|pick| safe_copy(&pick.label))
                .collect::<Vec<_>>()
                .join(", "),
        );
        text.push_str(". Include these names if you restate the request.");
    }
    text
}

async fn private_fallback(app: &App, job: &Job, text: &str) -> Result<()> {
    super::super::authorized(app, job, &[Operation::Deliver]).await?;
    // Reuse the existing bot's private response method; never route text
    // through the model or a shared-thread reply.
    let mut rest = text;
    while !rest.is_empty() {
        let mut end = rest.len().min(2800);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        if end < rest.len()
            && let Some(newline) = rest[..end].rfind('\n').filter(|i| *i > 0)
        {
            end = newline + 1;
        }
        if app
            .slack
            .ephemeral(&job.channel, &job.actor, Some(&job.root), &rest[..end])
            .await
            .is_err()
        {
            break;
        }
        rest = &rest[end..];
    }
    finish_silent(app, job, !text.is_empty() && rest.is_empty()).await
}

async fn finish_silent(app: &App, job: &Job, requested_input: bool) -> Result<()> {
    // Record the outcome while this read still owns its lease. A complete
    // private notice is waiting for new input, not still running. Do not
    // show "waiting" for an unbound card or a failed/partial private notice.
    if requested_input {
        let _ = crate::plan::waiting(app, job).await;
    } else {
        let _ = crate::plan::failed(app, job).await;
    }
    crate::queue::cancel(app, job).await?;
    job.paused.store(true, Ordering::Release);
    Ok(())
}

/// A result can ask for clarification, or return ordinary tool data. A
/// similarly named field in an ordinary result must not suspend the run.
fn clarification(data: &Value) -> Option<(&str, Option<&[Value]>)> {
    let object = data.as_object()?;
    let question = object.get("clarification")?.as_str()?;
    match (object.len(), object.get("choices")) {
        (1, None) => Some((question, None)),
        (2, Some(rows)) => Some((question, Some(rows.as_array()?.as_slice()))),
        _ => None,
    }
}

pub(in crate::worker) async fn offer_choices(
    app: &App,
    job: &Job,
    call: &crate::tools::Invocation,
    data: &Value,
) -> std::result::Result<bool, Failure> {
    async {
        let input = if data["status"] == "executed" && data["result"].is_object() {
            &data["result"]
        } else {
            data
        };
        let Some((question, rows)) = clarification(input) else {
            return Ok(false);
        };
        if job.scheduled
            || job.watch_parent.is_some()
            || job.edit_of.is_some()
            || !super::super::choice_source(app, call)
        {
            // Clarifications must never be forwarded into a background or shared audience.
            return Err(anyhow::anyhow!("choice not available for this run"));
        }
        super::super::authorized(app, job, &[Operation::Deliver]).await?;
        super::super::plugin_scope(app, job, call).await?;
        let (previous, past) = job
            .choice_resume
            .as_ref()
            .map(|state| (Some(state.ticket), state.past.clone()))
            .unwrap_or_default();
        let Some(rows) = rows else {
            let end = question
                .char_indices()
                .map(|(i, ch)| i + ch.len_utf8())
                .take_while(|i| *i <= 8192)
                .last()
                .unwrap_or(0);
            private_fallback(
                app,
                job,
                &with_previous_context(safe_copy(&question[..end]), &past),
            )
            .await?;
            return Ok(true);
        };
        let backup = with_previous_context(fallback(question, rows), &past);
        let Some(prompt) = Prompt::parse(question, rows)
            .filter(|_| job.mcp_ticket.is_none() && past.len() < MAX_SELECTIONS)
        else {
            private_fallback(app, job, &backup).await?;
            return Ok(true);
        };
        let Some(dm) = app.slack.approval_dm(&job.actor).await else {
            private_fallback(app, job, &backup).await?;
            return Ok(true);
        };
        super::super::authorized(app, job, &[Operation::Deliver]).await?;
        super::super::plugin_scope(app, job, call).await?;
        let ticket = Uuid::new_v4();
        let pending = Pending {
            call: call.clone(),
            prompt,
            past,
        };
        let bytes = Zeroizing::new(serde_json::to_vec(&pending)?);
        let sealed = crate::visuals::seal(&app.config, job.id, &format!("mcp:{ticket}"), &bytes)?;
        let ready = sqlx::query(
            "UPDATE queue_runs SET mcp_ticket=$3,mcp_sealed=$4,mcp_options=$5,
                mcp_choice=NULL,mcp_selected=NULL,mcp_message_ts=NULL,mcp_delivery_channel=$7,
                mcp_until=least(expires_at,clock_timestamp()+interval '15 minutes')
            WHERE id=$1 AND token=$2 AND stage='read' AND edit_of IS NULL
              AND lease_until>clock_timestamp()
              AND ((mcp_ticket IS NULL AND $6::uuid IS NULL)
                OR (mcp_ticket=$6 AND mcp_options IS NOT NULL AND mcp_selected IS NOT NULL
                    AND mcp_choice='resume'))",
        )
        .bind(job.id)
        .bind(job.token)
        .bind(ticket)
        .bind(sealed)
        .bind(pending.prompt.choices.len() as i16)
        .bind(previous)
        .bind(&dm)
        .execute(&app.db)
        .await?
        .rows_affected();
        anyhow::ensure!(ready == 1, "choice lease lost");
        match app
            .slack
            .choice_prompt(job, &dm, &pending.prompt.blocks(ticket))
            .await
        {
            crate::Delivery::Sent(ts) => {
                let bound = sqlx::query(
                    "UPDATE queue_runs SET mcp_message_ts=$4
                     WHERE id=$1 AND token=$2 AND mcp_ticket=$3 AND lease_until>clock_timestamp()",
                )
                .bind(job.id)
                .bind(job.token)
                .bind(ticket)
                .bind(ts)
                .execute(&app.db)
                .await?
                .rows_affected();
                anyhow::ensure!(bound == 1, "choice lease lost");
                super::park(app, job, false).await?;
            }
            crate::Delivery::Rejected | crate::Delivery::Retry => {
                private_fallback(app, job, &backup).await?
            }
            crate::Delivery::Uncertain => finish_silent(app, job, false).await?,
        }
        Ok(true)
    }
    .await
    .map_err(|_: anyhow::Error| Failure::Revoked)
}

fn payload(p: &Value, action: &Value) -> Option<(Uuid, i16)> {
    if p["type"] != "block_actions"
        || p["container"]["type"] != "message"
        || p["container"]["is_ephemeral"] == true
        || !p["container"]["thread_ts"].is_null()
        || !p["container"]["channel_id"]
            .as_str()
            .is_some_and(|channel| crate::slack::valid_id(channel, "D"))
        || action["type"] != "static_select"
    {
        return None;
    }
    let ticket = Uuid::parse_str(action["block_id"].as_str()?.strip_prefix(BLOCK_PREFIX)?).ok()?;
    let raw = action["selected_option"]["value"].as_str()?;
    let index: i16 = raw.parse().ok()?;
    ((0..MAX_CHOICES as i16).contains(&index) && index.to_string() == raw)
        .then_some((ticket, index))
}

pub(super) async fn click(app: &App, p: &Value, action: &Value) -> Result<bool> {
    if action["action_id"] != ACTION {
        return Ok(false);
    }
    let Some((ticket, index)) = payload(p, action) else {
        return Ok(true);
    };
    if p["team"]["id"] != app.config.team_id
        || p["api_app_id"] != app.config.app_id
        || p["message"]
            .get("user")
            .is_some_and(|user| user != &app.config.bot_user_id)
    {
        return Ok(true);
    }
    let saved = sqlx::query("UPDATE queue_runs r SET mcp_choice='resume',mcp_selected=$1,ready_at=now()
        FROM channel_workspace w
        WHERE r.mcp_ticket=$2 AND r.team_id=$3 AND r.generation=$4 AND r.actor=$5
          AND r.mcp_delivery_channel=$6 AND r.mcp_message_ts=$7
          AND r.stage='read' AND r.mcp_choice IS NULL AND r.mcp_until>clock_timestamp()
          AND r.mcp_options>$1 AND w.active
          AND (w.team_id,w.generation,w.channel,w.scope_revision)=(r.team_id,r.generation,r.channel,r.scope_revision)")
        .bind(index).bind(ticket).bind(&app.config.team_id).bind(app.config.generation)
        .bind(p["user"]["id"].as_str()).bind(p["container"]["channel_id"].as_str())
        .bind(p["container"]["message_ts"].as_str())
        .execute(&app.db).await?;
    if saved.rows_affected() == 1
        && let (Some(dm), Some(ts)) = (
            p["container"]["channel_id"].as_str(),
            p["container"]["message_ts"].as_str(),
        )
    {
        let slack = app.slack.clone();
        let body = json!({"channel":dm,"ts":ts,"text":"Selection saved. Continuing…","blocks":[]});
        tokio::spawn(async move {
            let _ = slack.update(&body).await;
        });
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn continue_choice(
    app: &App,
    job: &Job,
    ticket: Uuid,
    deadline: tokio::time::Instant,
    limits: crate::limits::Limits,
    sealed: Option<Vec<u8>>,
    expired: bool,
    selected: Option<i16>,
) -> Result<Read> {
    if expired || sealed.is_none() {
        if selected.is_none()
            && super::super::authorized(app, job, &[Operation::Deliver])
                .await
                .is_ok()
        {
            let _ = app
                .slack
                .ephemeral(
                    &job.channel,
                    &job.actor,
                    Some(&job.root),
                    "The selection expired. Ask again or reply with the option’s name.",
                )
                .await;
        }
        return Ok(Read::Silent("choice_expired"));
    }
    let Some(index) = selected else {
        super::park(app, job, false).await?;
        return Ok(Read::Silent("choice_waiting"));
    };
    let bytes = Zeroizing::new(crate::visuals::open(
        &app.config,
        &app.config.key_id,
        job.id,
        &format!("mcp:{ticket}"),
        &sealed.unwrap(),
    )?);
    let mut pending: Pending = serde_json::from_slice(&bytes)?;
    anyhow::ensure!(
        super::super::choice_source(app, &pending.call)
            && job.edit_of.is_none()
            && pending.past.len() < MAX_SELECTIONS,
        "choice cannot approve a write"
    );
    let picked = pending
        .prompt
        .choices
        .get(index as usize)
        .ok_or_else(|| anyhow::anyhow!("unknown choice"))?;
    let live = super::super::plugin_scope(app, job, &pending.call).await?;
    if app.tools.registry.get(&pending.call.plugin).is_ok() {
        app.tools.verify_http(&pending.call, &live, None)?;
    }
    pending.past.push(Selection {
        source: pending.call.tool,
        label: picked.label.clone(),
        value: picked.value.clone(),
    });
    let mut resumed = job.clone();
    resumed.mcp_ticket = None;
    let context = super::super::initial(app, &resumed).await?;
    let _ = crate::plan::active(app, &resumed).await;
    super::super::session_status(app, &resumed, "processing").await;
    resumed.choice_resume = Some(std::sync::Arc::new(ResumeState {
        ticket,
        past: pending.past,
        taken: AtomicBool::new(false),
    }));
    Box::pin(super::super::investigate_with_context(
        app, &resumed, deadline, &context, limits,
    ))
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(n: usize) -> Vec<Value> {
        (0..n)
            .map(|i| json!({"label":format!("Team {i}"),"value":format!("team-{i}")}))
            .collect()
    }

    #[test]
    fn only_explicit_clarification_results_pause_the_run() {
        assert!(
            clarification(&json!({"repositories":[{"repo":"hoot","default_branch":"main"}]}))
                .is_none()
        );
        assert!(
            clarification(
                &json!({"data":"retained","clarification":"from the source","choices":[]})
            )
            .is_none()
        );
        assert!(clarification(&json!({"clarification":"Not a picker","choices":null})).is_none());
        assert!(clarification(&json!({"clarification":"Name a team"})).is_some());
        assert!(
            clarification(&json!({"clarification":"Pick a team","choices":options(2)})).is_some()
        );
    }

    #[test]
    fn options_are_bounded_unique_and_slack_only_gets_indices() {
        let mut rows = options(25);
        let prompt = Prompt::parse("Choose a project", &rows).unwrap();
        let rendered = prompt.blocks(Uuid::nil());
        assert_eq!(rendered[1]["elements"][0]["options"][24]["value"], "24");
        assert!(!rendered.to_string().contains("team-24"));
        assert!(Prompt::parse("Choose a project", &options(26)).is_none());
        rows[5]["value"] = rows[0]["value"].clone();
        assert!(Prompt::parse("Choose a project", &rows).is_none());
        rows[5]["value"] = json!("bad id");
        assert!(Prompt::parse("Choose a project", &rows).is_none());
        assert!(fallback("Pick <!here>", &rows).contains("&lt;!here&gt;"));
        assert!(fallback("Pick a team", &rows).contains("Team 5"));
    }

    #[test]
    fn untrusted_click_never_supplies_exact_plugin_value() {
        let ticket = Uuid::nil();
        let private = json!({"type":"block_actions","container":{"type":"message","is_ephemeral":false,"channel_id":"D1"}});
        let mut action = json!({"type":"static_select","block_id":format!("{BLOCK_PREFIX}{ticket}"),
            "selected_option":{"value":"0"}});
        assert_eq!(payload(&private, &action), Some((ticket, 0)));
        for wrong in ["00", "+0", "-1", "25", "team-1"] {
            action["selected_option"]["value"] = json!(wrong);
            assert_eq!(payload(&private, &action), None);
        }
        action["selected_option"]["value"] = json!("0");
        let mut shared = private;
        shared["container"]["is_ephemeral"] = json!(true);
        assert_eq!(payload(&shared, &action), None);
    }
}
