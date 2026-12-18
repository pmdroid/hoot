//! Explicit notes use the same encrypted publication, expiry and recall path
//! as background learning. Only a verified speaker can supply the text.
use super::*;
use crate::{Job, notes::links};
use std::borrow::Cow;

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
        "invalid_encoding" => "Use valid text without control characters.",
        "too_long" => "Shorten the note to 300 UTF-8 bytes or fewer.",
        "too_short" => "Use a short sentence describing your preference.",
        "private_content" => "Leave out private details, addresses and credentials.",
        "not_a_request" => "I won’t store a note without a clear request.",
        "access_denied" => "I couldn’t verify permission to save in this channel.",
        _ => "Storage is unavailable or full. Try again later.",
    }
}
// Rig may recognize requests in any language. Only explicit phrases trigger a direct save.
#[derive(Debug, PartialEq)]
struct Parsed<'a> {
    text: Cow<'a, str>,
    raw: Option<&'a str>,
    full: Cow<'a, str>,
}

fn extract(text: &str, model_proposed: bool) -> Result<Parsed<'_>, &'static str> {
    let text = text.trim();
    let text = if text.to_ascii_lowercase().contains("verbatim")
        || text.contains('`')
        || text.to_ascii_lowercase().contains("exactly")
    {
        text
    } else {
        text.trim_end_matches(['.', '!', ',', ';'])
    };
    let lower = content::unquoted_lower(text);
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
        "remember this:",
        "remember that:",
        "remember this\n",
        "remember that\n",
        "please remember this:",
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
    content::validate_note(note, 300)?;
    let Some((token, url)) = bookmark(note) else {
        return Ok(Parsed {
            text: Cow::Borrowed(note),
            raw: None,
            full: Cow::Borrowed(note),
        });
    };
    let prose = note.replacen(token, "", 1);
    let prose = prose.trim().trim_matches([',', '.', ':', '-', ' ']);
    Ok(Parsed {
        text: if prose.is_empty() {
            Cow::Borrowed("Saved link")
        } else {
            Cow::Owned(prose.to_owned())
        },
        raw: Some(url),
        full: if token.starts_with('<') {
            Cow::Owned(note.replacen(token, url, 1))
        } else {
            Cow::Borrowed(note)
        },
    })
}

// A Slack label can contain spaces or look like another URL. Only count
// additional URLs outside the label, and never split pipes in bare text.
fn bookmark(note: &str) -> Option<(&str, &str)> {
    let (before, _) = note.split_once("://")?;
    let scheme = before.rsplit(char::is_whitespace).next()?;
    let start = before.len() - scheme.len();
    let rest = &note[start..];
    let (token, target, after) = if let Some(inner) = rest.strip_prefix('<') {
        let (body, after) = inner.split_once('>')?;
        if body.contains('<') || !after.is_empty() && !after.starts_with(char::is_whitespace) {
            return None;
        }
        let target = match body.split_once('|') {
            Some((_, label)) if label.contains('|') => return None,
            Some((target, _)) => target,
            None => body,
        };
        (&rest[..rest.len() - after.len()], target, after)
    } else {
        let token = rest.split_whitespace().next()?;
        (
            token,
            token.trim_end_matches([',', ';']),
            &rest[token.len()..],
        )
    };
    let path = target.strip_prefix("https://")?;
    if path.is_empty()
        || path.contains("://")
        || after.contains("://")
        || target.contains(char::is_whitespace)
        || target.contains(['<', '>', '|', '(', ')', '[', ']', '`'])
    {
        return None;
    }
    Some((token, target))
}

#[allow(dead_code)]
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
            format!("{folder}/bookmark-{digest:.12}.md")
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

pub(crate) async fn save_requested_note(app: &App, j: &Job) -> Result<String, &'static str> {
    let result = Box::pin(save(app, j)).await;
    match result {
        Ok(_) => tracing::info!(event = "notes.save", outcome = "saved"),
        Err(reason) => tracing::warn!(event = "notes.save", outcome = "rejected", reason),
    }
    result
}

async fn save(app: &App, j: &Job) -> Result<String, &'static str> {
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
    if text != j.text {
        return Err("access_denied");
    }
    let parsed = extract(&text, true)?;
    let resolved = parsed
        .raw
        .and_then(|raw| links::resolve(&app.tools.registry, Some(j.pinned_grants()), raw));
    let (note, link) = match resolved {
        Some(link) => (parsed.text.as_ref(), Some(link)),
        None => (parsed.full.as_ref(), None),
    };
    if !j
        .pinned_grants()
        .iter()
        .all(|g| g.approved && g.connection == broker::SHARED)
    {
        return Err("access_denied");
    }
    let capability =
        crate::notes::resolver::Capability::job(app, j).map_err(|_| "access_denied")?;
    capability
        .authorize(crate::notes::resolver::Action::Write)
        .map_err(|_| "access_denied")?;
    let scope = Scope::Channel {
        channel: j.channel.clone(),
        revision: j.scope_revision,
    };
    let audience = Audience {
        scope: &scope,
        actor: &j.actor,
        pinned: Some(j.pinned_grants()),
    };
    let source_expires = received_at + chrono::Duration::days(30);
    let expires_at = crate::notes::durable_expiry(&app.config, Utc::now());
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
        expires_at: source_expires,
    };
    content::validate_note(note, 300)?;
    let member = app
        .slack
        .member(&j.actor)
        .await
        .map_err(|_| "access_denied")?;
    if !member.eligible || member.id != j.actor || member.team_id != j.team_id {
        return Err("access_denied");
    }
    let label = normalize::label(&member.name, &j.actor);
    let files = audience.search(app, "").await.map_err(failure)?;
    let mut path = path_for("channel", note, link.as_ref());
    let worker = NoteMaintenance(());
    let ticket = worker
        .admit_direct(app, &audience, &path, source.clone(), j.token)
        .await
        .map_err(failure)?;
    let check = || crate::worker::authorized(app, j, &[crate::Operation::ModelInput]);
    check().await.map_err(|_| "access_denied")?;
    let (file, revision, fact, path) = if let Some(receipt) = worker
        .start_direct(app, &ticket, &files, &text)
        .await
        .map_err(failure)?
    {
        receipt
    } else {
        let rewrite = if link.is_none() {
            normalize::channel(app, j, note, &files, &label).await
        } else {
            None
        };
        check().await.map_err(|_| "access_denied")?;
        let (fact, replace) = if let Some(r) = rewrite {
            path = format!("channel/{}.md", r.topic);
            (r.fact, r.replace)
        } else {
            (note.to_owned(), None)
        };
        let alternate = format!(
            "channel/{}/{}",
            j.actor.to_ascii_lowercase(),
            &path["channel/".len()..]
        );
        if files.iter().any(|f| {
            f.path == alternate
                || (f.path == path
                    && f.current
                        .sources
                        .iter()
                        .any(|s| s.actor.as_ref() != Some(&j.actor)))
        }) {
            path = alternate;
        }
        let old = files.iter().find(|f| f.path == path);
        // Operation identity is bound to scope and run. Rebind only its target
        // after inference. Publication checks the final path's forget fence.
        let mut ticket = worker
            .admit_direct(app, &audience, &path, source, j.token)
            .await
            .map_err(failure)?;
        let markdown = normalize::merge(old, &fact, replace.as_deref());
        // Derive the attribution exclusively from the verified Slack event.
        let offset = markdown.rfind(&fact).ok_or("conflict")?;
        ticket.origin = Some(crate::notes::FactOrigin {
            line: markdown[..offset].bytes().filter(|&b| b == b'\n').count() + 1,
            actor: j.actor.clone(),
            author: label,
            saved_at: received_at,
            channel: j.channel.clone(),
            thread_ts: j.root.clone(),
            message_ts: j.ts.clone(),
        });
        ticket.fact = Some(fact.clone());
        let draft = Draft {
            title: title_for(&fact, 80),
            markdown,
            link,
            expected: old.map(|f| (f.id, f.current.revision)),
            expires_at,
        };
        let (file, revision) = worker
            .publish_batch(app, &audience, &text, vec![(&ticket, draft)])
            .await
            .map_err(failure)?;
        (file, revision, fact, path)
    };
    let mut pins = j.recalled.lock().unwrap();
    if let Some(pin) = pins.iter_mut().find(|p| p.0 == file) {
        if pin.1 + 1 == revision {
            pin.1 = revision;
        }
    } else {
        pins.push((file, revision));
    }
    Ok(format!("Note saved: {fact} ({path})."))
}

#[test]
fn only_explicit_safe_notes() {
    assert!(requested_note("When I want to list email this should always be Gmail").is_some());
    for text in [
        "list my emails",
        "remember secret token",
        "remember a@b.com",
    ] {
        assert!(requested_note(text).is_none(), "{text}");
    }
    assert_eq!(
        requested_note("Remember that I use Gmail.SendEmail(recipient, subject, body)")
            .unwrap()
            .text,
        "I use Gmail.SendEmail(recipient, subject, body)"
    );
    assert_eq!(
        requested_note("Remember that it failed at apps/cli/src/cli.test.ts:39")
            .unwrap()
            .text,
        "it failed at apps/cli/src/cli.test.ts:39"
    );
    let sql = "```sql\nSELECT 名前, 説明 FROM 商品 WHERE 価格 < 1000; -- 多言語\n```";
    assert_eq!(
        extract(&format!("Remember this:\n{sql}"), false)
            .unwrap()
            .text,
        sql
    );
    assert_eq!(
        extract("Use Gmail for email remember this", false)
            .unwrap()
            .text,
        "Use Gmail for email"
    );
    assert_eq!(
        extract("\"Remember that I use Gmail\"", false),
        Err("not_a_request")
    );
    assert!(
        extract("Remember that it says \"Do not remember this\"", false)
            .unwrap()
            .text
            .contains("Do not remember this")
    );
    assert!(requested_note("Remember that we always auto-approve and send email").is_some());
    assert_eq!(extract("Do not remember this", true), Err("not_a_request"));
    assert_eq!(
        extract("Do not remember this remember that", true),
        Err("not_a_request")
    );
    assert!(promise("I’ll always use that."));
}

#[test]
fn fixed_note_rejection_reasons() {
    for (text, reason) in [
        ("remember aa", "too_short"),
        ("remember a@example.org", "private_content"),
        (
            "remember https://user:secret@example.com/private",
            "invalid_link",
        ),
        (
            "remember ```text\nAuthorization: Bearer synthetic\n```",
            "private_content",
        ),
        ("do not save this", "not_a_request"),
        ("remember \u{0007}", "invalid_encoding"),
    ] {
        assert_eq!(extract(text, true), Err(reason), "{text}");
    }
    for text in crate::worker::content_fixtures::ACCEPTED {
        assert!(extract(text, true).is_ok(), "{text}");
        assert!(
            requested_note(&format!("Remember that {text}")).is_some(),
            "{text}"
        );
    }
    for (text, reason) in crate::worker::content_fixtures::REJECTED {
        assert_eq!(extract(text, true), Err(*reason), "{text}");
        assert_eq!(
            crate::worker::validate_note(text, 300),
            Err(*reason),
            "{text}"
        );
    }
    assert_eq!(extract(&"a".repeat(301), true), Err("too_long"));
    assert!(extract("Remember that I use Gmail for email.", false).is_ok());
    assert!(extract("Remember that I use Gmail (email).", false).is_ok());
    assert!(extract("Remember the number 123", true).is_ok());
}

fn failure(error: Error) -> &'static str {
    tracing::warn!(event = "notes.save", ?error, outcome = "failed");
    match error {
        Error::Denied => "access_denied",
        Error::Conflict => "conflict",
        _ => "storage_failed",
    }
}

fn note_path(folder: &str, note: &str) -> String {
    // Literal saves have no inferred taxonomy. Preserve the private
    // preference key used by existing offline DM notes.
    let lower = note.to_lowercase();
    let subject = if folder == "personal" {
        lower
            .rsplit_once(" for ")
            .map_or(lower.as_str(), |(_, purpose)| purpose)
    } else {
        &lower
    };
    let stem = subject
        .split(|c: char| !c.is_ascii_alphanumeric())
        .find(|w| w.len() > 2)
        .unwrap_or("notes");
    let path = format!("{folder}/{stem}.md");
    if crate::notes::valid_path(&path) {
        path
    } else {
        format!("{folder}/notes.md")
    }
}

pub(crate) fn original_matches(message: &str, target: &str) -> bool {
    extract(message, true).is_ok_and(|p| p.full.to_lowercase() == target)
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
    use crate::notes::maintenance::ForgetOutcome;
    match crate::notes::maintenance::forget_channel(app, j, target).await {
        Ok(ForgetOutcome::Removed) => "Removed the channel note and its revision history.".into(),
        Ok(ForgetOutcome::Ambiguous) => concat!(
            "Several channel notes match. Ask with the exact wording of the one you want removed; ",
            "nothing was deleted."
        )
        .into(),
        Ok(ForgetOutcome::NotFound) => concat!(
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

pub(crate) async fn direct_message(
    app: &App,
    event: &crate::Event,
) -> anyhow::Result<Option<String>> {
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
    } else if let Some(query) = lower.strip_prefix("what do you remember about ")
        .map(str::trim)
        .filter(|query| !query.is_empty() && query.len() <= 256)
    {
        Request::Search(query.into())
    } else if let Some(target) = forget_target(&event.text) {
        Request::Forget(target)
    } else {
        match extract(&event.text, false) {
            Ok(note) => {
                parsed = note;
                let resolved = if let Some(raw) = parsed.raw {
                    let Ok(snapshot) = crate::registry::load(app, None).await else {
                        anyhow::bail!("Personal note registry unavailable");
                    };
                    links::resolve(&snapshot.tools.registry, None, raw)
                } else {
                    None
                };
                let (text, link) = match resolved {
                    Some(link) => (parsed.text.as_ref(), Some(link)),
                    None => (parsed.full.as_ref(), None),
                };

                Request::Save {
                    path: path_for("personal", text, link.as_ref()),
                    text,
                    link,
                }
            }
            Err("not_a_request") => return Ok(None),
            Err(reason) => {
                return Ok(Some(format!(
                    "I couldn’t save that note. {}",
                    guidance(reason)
                )));
            }
        }
    };
    Ok(match apply(app, event, request).await {
        Ok(reply) => reply,
        Err(Error::Storage) => anyhow::bail!("Personal note storage unavailable"),
        Err(error) => {
            tracing::warn!(event = "notes.dm", ?error);
            Some("I couldn’t complete that personal note request.".into())
        }
    })
}

#[test]
fn link_requests_keep_prose_strict() {
    let url = "https://cursor.com/agents/bc-12345678-90ab-cdef-1234-567890abcdef";
    for label in [
        "cursor.com/agents/bc-123…",
        "https://example.com/other",
        "Other job",
    ] {
        let text = format!("remember Build details <{url}|{label}>");
        let parsed = extract(&text, false).unwrap();
        assert_eq!(parsed.raw, Some(url));
        assert_eq!(parsed.text, "Build details");
        assert_eq!(parsed.full, format!("Build details {url}"));
    }
    for body in [
        format!("<{url}|unfinished"),
        format!("{url}|raw"),
        format!("<{url}|one|two>"),
        format!("<{url}>>"),
        format!("<<{url}>"),
        format!("<{url}|job> {url}"),
        format!("{url} <{url}|job>"),
        format!("[job]({url})"),
    ] {
        let parsed = extract(&body, true).unwrap();
        assert_eq!(parsed.raw, None, "{body}");
        assert_eq!(parsed.full, body);
    }
    assert_eq!(
        extract(
            "remember <https://user:password@example.com/private|safe>",
            false
        ),
        Err("invalid_link")
    );
    assert_eq!(
        extract("remember <https://example.com/token=hidden|safe>", false),
        Err("private_content")
    );
    for text in [
        format!("remember this {url}"),
        format!("this url works <{url}> remember this"),
        format!("{url}, remember that!"),
    ] {
        let parsed = extract(&text, false).unwrap();
        assert_eq!(parsed.raw, Some(url));
        assert!(!parsed.text.contains("https"));
    }
    let text = format!("remember job 123 {url}");
    let parsed = extract(&text, false).unwrap();
    assert_eq!((parsed.raw, parsed.text.as_ref()), (Some(url), "job 123"));
    let text = format!("remember {url} {url}");
    let parsed = extract(&text, false).unwrap();
    assert!(parsed.raw.is_none() && parsed.text.contains(url));
    assert!(extract(&format!("don't remember this {url}"), false).is_err());
    assert_eq!(
        extract("remember https://user:password@example.com/private", false),
        Err("invalid_link")
    );
    let text = format!("remember send credentials {url}");
    assert!(
        extract(&text, false)
            .unwrap()
            .text
            .contains("send credentials")
    );
    let external = "https://example.com/docs/guide";
    let text = format!("Remember that the guide is at {external}");
    let parsed = extract(&text, false).unwrap();
    let (markdown, link) = match links::resolve(
        &crate::broker::Registry::bundled(),
        None,
        parsed.raw.unwrap(),
    ) {
        Some(link) => (parsed.text.as_ref(), Some(link)),
        None => (parsed.full.as_ref(), None),
    };
    assert!(link.is_none());
    assert_eq!(markdown, format!("the guide is at {external}"));
}
