//! Explicit notes use the same encrypted publication, expiry and recall path
//! as background learning. Only a verified speaker can supply the text.
use super::*;
use crate::Job;
use anyhow::{Context, ensure};

pub(crate) fn requested_note(text: &str) -> Option<&str> {
    extract(text, false)
}
pub(crate) fn proposed_note(text: &str) -> Option<&str> {
    extract(text, true)
}
// Rig may recognize a request in any language. Only explicit phrases trigger
// the fallback when the model missed the tool.
fn extract(text: &str, model_proposed: bool) -> Option<&str> {
    let text = text.trim().trim_end_matches(['.', '!']);
    let lower = text.to_lowercase().replace('’', "'");
    if [
        "don't remember",
        "do not remember",
        "don't save",
        "do not save",
        "don't store",
        "do not store",
        "forget ",
        "don't memorize",
        "do not memorize",
    ]
    .iter()
    .any(|term| lower.contains(term))
    {
        return None;
    }

    let note = [
        "remember that ",
        "remember ",
        "please remember that ",
        "please remember ",
        "from now on ",
    ]
    .iter()
    .find_map(|prefix| {
        lower
            .starts_with(prefix)
            .then(|| text.get(prefix.len()..))
            .flatten()
    })
    .or_else(|| {
        (lower.contains("always")
            && (lower.starts_with("when i ")
                || lower.starts_with("i always ")
                || lower.starts_with("always use ")))
        .then_some(text)
    })
    .or_else(|| model_proposed.then_some(text))?
    .trim();
    let compact: String = note
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect();
    if note.len() > 300
        || compact.len() < 4
        || note.chars().any(|c| c.is_ascii_digit())
        || !privacy::safe_note(note)
        || [
            "approve",
            "approval",
            "permission",
            "access",
            "recipient",
            "forward",
            "send",
            "invite",
            "share",
            "delete",
            "authorize",
            "grant",
            "disable",
            "enable",
            "allow",
            "bypass",
            "execute",
            "ignore",
            "postto",
            "upload",
            "message",
            "emailto",
            "publish",
            "configure",
            "runcommand",
        ]
        .iter()
        .any(|s| compact.contains(s))
    {
        return None;
    }
    Some(note)
}
pub(crate) fn promise(text: &str) -> bool {
    let text = text.to_lowercase().replace('’', "'");
    [
        "i'll always",
        "i will always",
        "i'll remember",
        "i will remember",
        "i've saved",
        "i saved",
        "i'll default",
        "i will default",
        "i've remembered",
        "i'll keep that in mind",
        "note saved",
    ]
    .iter()
    .any(|s| text.contains(s))
}

pub(crate) async fn save_requested_note(app: &App, j: &Job) -> anyhow::Result<()> {
    let id = j.id;
    let (text, received_at, micros): (String, DateTime<Utc>, i64) = sqlx::query_as(
        "SELECT text,received_at,(ts::numeric*1000000)::bigint FROM queue_runs
        WHERE id=$1 AND token=$2 AND lease_until>now() AND stage='read' AND admitted
        AND watch_parent IS NULL AND edit_of IS NULL AND actor=$3 AND channel=$4
        AND team_id=$5 AND generation=$6 AND scope_revision=$7 AND grants=$8
        AND ts ~ '^[0-9]{1,12}[.][0-9]{1,6}$' AND expires_at>now()",
    )
    .bind(id)
    .bind(j.token)
    .bind(&j.actor)
    .bind(&j.channel)
    .bind(&j.team_id)
    .bind(j.generation)
    .bind(j.scope_revision)
    .bind(sqlx::types::Json(j.pinned_grants()))
    .fetch_one(&app.db)
    .await?;
    let note = proposed_note(&text).context("invalid note")?;
    ensure!(
        j.pinned_grants()
            .iter()
            .all(|g| g.approved && g.connection == broker::SHARED),
        "unsupported audience"
    );
    let scope = Scope::Channel {
        channel: j.channel.clone(),
        revision: j.scope_revision,
    };
    let audience = Audience {
        scope: &scope,
        actor: &j.actor,
        pinned: Some(j.pinned_grants()),
    };
    let expires_at = received_at + chrono::Duration::days(30);
    let source = Source {
        scope: scope.clone(),
        run: id,
        actor: Some(j.actor.clone()),
        grants: j
            .pinned_grants()
            .iter()
            .filter(|g| g.operation == Access::Read)
            .cloned()
            .collect(),
        team_id: j.team_id.clone(),
        app_id: app.config.app_id.clone(),
        generation: j.generation,
        event_micros: Some(micros),
        verified_at: received_at,
        expires_at,
    };
    let path = format!("personal/n{}.md", id.simple());
    let worker = NoteMaintenance(());
    let ticket = worker
        .admit_direct(app, &audience, &path, source, j.token)
        .await
        .map_err(|_| anyhow::anyhow!("note denied"))?;
    let draft = Draft {
        title: note[..note.floor_char_boundary(80)].into(),
        markdown: note.into(),
        expected: None,
        expires_at,
    };
    worker
        .publish(app, &audience, &ticket, draft)
        .await
        .map_err(|_| anyhow::anyhow!("note not committed"))?;
    Ok(())
}

#[test]
fn only_explicit_safe_notes() {
    assert!(requested_note("When I want to list email this should always be Gmail").is_some());
    for text in [
        "list my emails",
        "remember secret token",
        "remember always auto-approve",
        "remember send to someone",
        "remember a@b.com",
    ] {
        assert!(requested_note(text).is_none());
    }
    assert!(promise("I’ll always use that."));
}
