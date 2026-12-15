//! Explicit notes use the same encrypted publication, expiry and recall path
//! as background learning. Only a verified speaker can supply the text.
use super::*;
use crate::Job;

#[cfg(test)]
fn requested_note(text: &str) -> Option<&str> {
    extract(text, false).ok()
}
pub(crate) fn note_request(text: &str) -> bool {
    !matches!(extract(text, false), Err("not_a_request"))
}
pub(crate) fn guidance(reason: &str) -> &'static str {
    match reason {
        "action_word" => {
            "Notes can’t contain actions such as sending or changing permissions. Try a preference like “Remember that I use Gmail for email.”"
        }
        "unsupported_characters" => {
            "Use plain words without brackets, symbols or special formatting."
        }
        "digits" => "Use words without numbers or identifiers.",
        "too_long" => "Shorten the note to 300 UTF-8 bytes or fewer.",
        "too_short" => "Use a short sentence describing your preference.",
        "private_content" => "Leave out private details, addresses and credentials.",
        "not_a_request" => "I won’t store a note without a clear request.",
        "access_denied" => "I couldn’t verify permission to save in this channel.",
        _ => "Storage is unavailable or full. Try again later.",
    }
}
// Rig may recognize a request in any language. Only explicit phrases trigger
// the fallback when the model missed the tool.
fn extract(text: &str, model_proposed: bool) -> Result<&str, &'static str> {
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
        return Err("not_a_request");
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
    .or_else(|| model_proposed.then_some(text))
    .ok_or("not_a_request")?
    .trim();
    let compact: String = note
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect();
    if note.len() > 300 {
        return Err("too_long");
    }
    if compact.len() < 4 {
        return Err("too_short");
    }
    if note.contains('@') {
        return Err("private_content");
    }
    if note.chars().any(|c| c.is_ascii_digit()) {
        return Err("digits");
    }
    if [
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
        return Err("action_word");
    }
    if note
        .chars()
        .any(|c| !c.is_alphabetic() && !" ,.-/’。、，".contains(c))
    {
        return Err("unsupported_characters");
    }
    if !privacy::safe_note(note) {
        return Err("private_content");
    }
    Ok(note)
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

pub(crate) async fn save_requested_note(app: &App, j: &Job) -> Result<(), &'static str> {
    let result = save(app, j).await;
    match result {
        Ok(()) => tracing::info!(event = "notes.save", outcome = "saved"),
        Err(reason) => tracing::warn!(event = "notes.save", outcome = "rejected", reason),
    }
    result
}

async fn save(app: &App, j: &Job) -> Result<(), &'static str> {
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
    .fetch_optional(&app.db)
    .await
    .map_err(|_| "storage_failed")?
    .ok_or("access_denied")?;
    let note = extract(&text, true)?;
    if !j
        .pinned_grants()
        .iter()
        .all(|g| g.approved && g.connection == broker::SHARED)
    {
        return Err("access_denied");
    }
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
        .map_err(|_| "access_denied")?;
    let draft = Draft {
        title: note[..note.floor_char_boundary(80)].replace(['’', '。', '、', '，'], " "),
        markdown: note.into(),
        expected: None,
        expires_at,
    };
    worker
        .publish(app, &audience, &ticket, draft)
        .await
        .map_err(|e| {
            if matches!(e, Error::Denied) {
                "access_denied"
            } else {
                "storage_failed"
            }
        })?;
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

#[test]
fn fixed_note_rejection_reasons() {
    for (text, reason) in [
        (
            "remember that I send email with Gmail.SendEmail (recipient, subject, body)",
            "action_word",
        ),
        (
            "remember that I use Gmail (email)",
            "unsupported_characters",
        ),
        ("remember the number 123", "digits"),
        ("remember aa", "too_short"),
        ("remember a@example.org", "private_content"),
        ("do not save this", "not_a_request"),
    ] {
        assert_eq!(extract(text, true), Err(reason));
    }
    assert_eq!(extract(&"a".repeat(301), true), Err("too_long"));
    assert!(extract("Remember that I use Gmail for email.", false).is_ok());
}
