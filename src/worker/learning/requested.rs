//! Explicit notes use the same encrypted publication, expiry and recall path
//! as background learning. Only a verified speaker can supply the text.
use super::*;
use crate::{Job, notes::links};

#[cfg(test)]
fn requested_note(text: &str) -> Option<Parsed<'_>> {
    extract(text, false).ok()
}
pub(crate) fn note_request(text: &str) -> bool {
    !matches!(extract(text, false), Err("not_a_request"))
}
pub(crate) fn guidance(reason: &str) -> &'static str {
    match reason {
        "conflict" => "This note changed or the channel is full. Check Notes and try again.",
        "action_word" => {
            "Notes can’t contain actions such as sending or changing permissions. Try a preference like “Remember that I use Gmail for email.”"
        }
        "unsupported_characters" => {
            "Use plain words without brackets, symbols or special formatting."
        }
        "invalid_link" => {
            "Use one approved HTTPS service link without credentials, parameters or fragments."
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
#[derive(Debug, PartialEq)]
struct Parsed<'a> {
    text: std::borrow::Cow<'a, str>,
    raw: Option<&'a str>,
}

fn extract(text: &str, model_proposed: bool) -> Result<Parsed<'_>, &'static str> {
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
        "remember this ",
        "please remember this ",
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
        [
            " please remember this",
            " please remember that",
            " remember this",
            " remember that",
        ]
        .into_iter()
        .find_map(|suffix| {
            lower
                .ends_with(suffix)
                .then(|| text.get(..text.len() - suffix.len()))
                .flatten()
        })
        .map(|s| s.trim_end_matches([',', '.', ' ']))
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
    let raw = note.split_whitespace().find(|w| w.contains("://"));
    let (note, raw) = if let Some(token) = raw {
        if note.matches("://").count() != 1 || token.contains('|') {
            return Err("invalid_link");
        }
        let url = token
            .strip_prefix('<')
            .and_then(|s| s.strip_suffix('>'))
            .unwrap_or(token);
        if !url.starts_with("https://") {
            return Err("invalid_link");
        }
        let prose = note.replacen(token, "", 1);
        let prose = prose.trim().trim_matches([',', '.', ':', '-', ' ']);
        let prose = if prose.is_empty() {
            "Saved link"
        } else {
            prose
        };
        (std::borrow::Cow::Owned(prose.to_owned()), Some(url))
    } else {
        (std::borrow::Cow::Borrowed(note), None)
    };
    screen(&note, &lower)?;
    Ok(Parsed { text: note, raw })
}

fn screen(note: &str, lower: &str) -> Result<(), &'static str> {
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
    if lower.contains("only for me") || lower.contains("just for me") || note.contains('@') {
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
        "redirect",
        "reroute",
        "routeall",
        "autoconfirm",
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
    if note
        .split_whitespace()
        .any(|w| w.trim_matches('.').contains('.'))
        || !privacy::safe_note(note)
    {
        return Err("private_content");
    }
    Ok(())
}

fn path_for(folder: &str, note: &str, link: Option<&links::Link>) -> String {
    match link {
        Some(link) => {
            use sha2::{Digest, Sha256};
            let digest = format!("{:x}", Sha256::digest(link.url.as_bytes()));
            format!("{folder}/n{digest:.32}.md")
        }
        None => note_path(folder, note),
    }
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
    .map_err(|_| failure(Error::Storage))?
    .ok_or("access_denied")?;
    let parsed = extract(&text, true)?;
    let link = parsed
        .raw
        .map(|raw| {
            links::resolve(&app.tools.registry, Some(j.pinned_grants()), raw).ok_or("invalid_link")
        })
        .transpose()?;
    let note = parsed.text.as_ref();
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
    let path = path_for("channel", note, link.as_ref());
    let worker = NoteMaintenance(());
    let ticket = worker
        .admit_direct(app, &audience, &path, source, j.token)
        .await
        .map_err(failure)?;
    let draft = Draft {
        title: note[..note.floor_char_boundary(80)].replace(['’', '。', '、', '，'], " "),
        markdown: note.into(),
        link,
        expected: None,
        expires_at,
    };
    let (file, revision) = worker
        .publish(app, &audience, &ticket, draft)
        .await
        .map_err(failure)?;
    // The just-replaced revision was authorized and carried forward. Keep
    // every other recall pin intact and recheck the new one before delivery.
    for pin in j.recalled.lock().unwrap().iter_mut() {
        if pin.0 == file && pin.1 + 1 == revision {
            pin.1 = revision;
        }
    }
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

fn failure(error: Error) -> &'static str {
    tracing::warn!(event = "notes.save", ?error, outcome = "failed");
    match error {
        Error::Denied => "access_denied",
        Error::Conflict => "conflict",
        _ => "storage_failed",
    }
}

// Only coalesce recognizable subject/predicate pairs. Don't let the model
// choose a path or replace unrelated facts by fuzzy matching.
fn note_path(folder: &str, note: &str) -> String {
    use sha2::{Digest, Sha256};
    let normalized = note
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let mut topic = normalized.clone();
    for verb in [
        " is ",
        " are ",
        " uses ",
        " use ",
        " belongs to ",
        " lives in ",
        " runs on ",
        " prefers ",
        " prefer ",
    ] {
        if let Some((subject, value)) = normalized.split_once(verb) {
            if let Some((_, purpose)) = value.rsplit_once(" for ") {
                topic = format!("{subject}{verb}for {purpose}");
            } else if !matches!(
                subject,
                "we" | "i" | "you" | "it" | "they" | "this" | "that"
            ) {
                topic = format!("{subject}{verb}");
            }
            break;
        }
    }
    let digest = format!("{:x}", Sha256::digest(topic));
    format!("{folder}/n{digest:.32}.md")
}

pub(crate) fn forget_target(text: &str) -> Option<String> {
    let raw = text.trim().trim_end_matches(['.', '!']).to_lowercase();
    let raw = raw.strip_prefix("please ").unwrap_or(&raw);
    ["forget that ", "forget the note about ", "forget the note "]
        .iter()
        .find_map(|p| raw.strip_prefix(p))
        .map(str::trim)
        .filter(|s| s.len() >= 3)
        .map(str::to_owned)
}

pub(crate) async fn forget(app: &App, j: &Job, target: &str) -> String {
    match crate::notes::maintenance::forget_channel(app, j, target).await {
        Ok(true) => "Removed the channel note and its revision history.".into(),
        Ok(false) => concat!(
            "I couldn’t find a channel note you can remove. Use its exact wording. ",
            "Only its author or a Hoot admin can remove it."
        )
        .into(),
        Err(error) => {
            tracing::warn!(event = "notes.forget", ?error);
            "I couldn’t remove that note.".into()
        }
    }
}

pub(crate) async fn direct_message(app: &App, event: &crate::Event) -> Option<String> {
    use crate::notes::personal::{Request, apply};
    let lower = event
        .text
        .trim()
        .trim_end_matches(['?', '.'])
        .to_lowercase();
    let parsed;
    let request = if matches!(
        lower.as_str(),
        "what do you remember about me" | "show my notes" | "list my notes" | "what are my notes"
    ) {
        Request::List
    } else if let Some(target) = forget_target(&event.text) {
        Request::Forget(target)
    } else {
        match extract(&event.text, false) {
            Ok(note) => {
                parsed = note;
                let link = if let Some(raw) = parsed.raw {
                    let Ok(snapshot) = crate::registry::load(app, None).await else {
                        return Some(guidance("storage_failed").into());
                    };
                    let Some(link) = links::resolve(&snapshot.tools.registry, None, raw) else {
                        return Some(guidance("invalid_link").into());
                    };
                    Some(link)
                } else {
                    None
                };
                Request::Save {
                    path: path_for("personal", &parsed.text, link.as_ref()),
                    text: &parsed.text,
                    link,
                }
            }
            Err("not_a_request") => return None,
            Err(reason) => return Some(format!("I couldn’t save that note. {}", guidance(reason))),
        }
    };
    match apply(app, event, request).await {
        Ok(reply) => reply,
        Err(error) => {
            tracing::warn!(event = "notes.dm", ?error);
            Some("I couldn’t complete that personal note request.".into())
        }
    }
}

#[test]
fn link_requests_keep_prose_strict() {
    let url = "https://cursor.com/agents/bc-12345";
    for text in [
        format!("remember this {url}"),
        format!("this url works <{url}> remember this"),
        format!("{url}, remember that!"),
    ] {
        let parsed = extract(&text, false).unwrap();
        assert_eq!(parsed.raw, Some(url));
        assert!(!parsed.text.contains("https"));
    }
    assert_eq!(
        extract(&format!("remember job 123 {url}"), false),
        Err("digits")
    );
    assert_eq!(
        extract(&format!("remember {url} {url}"), false),
        Err("invalid_link")
    );
    assert!(extract(&format!("don't remember this {url}"), false).is_err());
    assert!(extract(&format!("remember send credentials {url}"), false).is_err());
}
