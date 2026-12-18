//! Socket Mode IMs never become channel jobs. The verified sender and Slack
//! workspace select one canonical encrypted MEMORY.md, with no channel tools or grants.
use super::maintenance::{Match, lock, mark_forgotten, match_one, store};
use super::*;
use crate::Event;

pub(crate) fn canonical_scope(sender: &str) -> Scope {
    Scope::Personal { sender: sender.into(), account: "canonical-memory".into() }
}

pub(crate) enum Request<'a> {
    Save {
        path: String,
        text: &'a str,
        link: Option<links::Link>,
    },
    List,
    Search(String),
    Forget(String),
}

pub(crate) async fn apply(
    app: &App,
    event: &Event,
    request: Request<'_>,
) -> Result<Option<String>> {
    let actor = &event.actor;
    if event.team_id != app.config.team_id
        || !crate::slack::valid_id(&event.channel, "D")
        || !crate::slack::valid_id(actor, "UW")
        || actor == &app.config.bot_user_id
    {
        return Err(Error::Denied);
    }
    let member = app.slack.member(actor).await.map_err(|_| Error::Denied)?;
    if !member.eligible || member.team_id != event.team_id || member.id != *actor {
        return Err(Error::Denied);
    }
    if let Request::Save { path, .. } = &request
        && !valid_path(path)
    {
        return Err(Error::Invalid);
    }
    let capability = resolver::Capability::event(app, event).await?;
    if capability.origin != resolver::Origin::DirectMessage
        || !capability.allows(resolver::Action::Write)
    {
        return Err(Error::Denied);
    }
    // The new namespace follows the verified sender across DM addresses. Only
    // the same-address legacy namespace is provable; never scan other DMs.
    let scope = canonical_scope(actor);
    let key = scope.key(&app.config)?;
    let legacy_key = capability.scope.key(&app.config)?;
    let live = if matches!(request, Request::List | Request::Search(_) | Request::Save { link: Some(_), .. }) {
        Some(
            crate::registry::load(app, None)
                .await
                .map_err(|_| Error::Storage)?,
        )
    } else {
        None
    };
    let mut tx = app.db.begin().await?;
    let mut keys = [&key, &legacy_key];
    keys.sort();
    for key in keys {
        lock(&mut tx, key).await?;
    }
    let now = clock(&mut tx).await?;
    let micros = event
        .ts
        .replace('.', "")
        .parse::<i64>()
        .map_err(|_| Error::Invalid)?;
    let operation = crypto::tag(&app.config, ("im", &key, &event.event_id))?;
    let inserted=sqlx::query("INSERT INTO note_operations(scope,operation,restrictions,expires_at,consumed)
        SELECT scope,$2,$1,clock_timestamp()+interval '1 day',true FROM note_scopes
        WHERE scope=$1 AND EXISTS(SELECT FROM workspace WHERE team_id=$3 AND generation=$4 AND active FOR SHARE)
        ON CONFLICT DO NOTHING")
        .bind(&key).bind(&operation).bind(&event.team_id).bind(app.config.generation).execute(&mut *tx).await?;
    if inserted.rows_affected() == 0 {
        return Ok(None);
    }
    let query = match &request {
        Request::Search(query) => query.to_lowercase(),
        _ => String::new(),
    };
    let mut files = load(app, &mut tx, &key).await?;
    let legacy = load(app, &mut tx, &legacy_key).await?;
    let legacy_ids: std::collections::BTreeSet<_> = legacy.iter().map(|file| file.id).collect();
    files.extend(legacy);
    let mut forgotten = false;
    let reply = match request {
        Request::List | Request::Search(_) => {
            files.retain(|f| {
                (query.is_empty() || f.current.markdown.to_lowercase().contains(&query)
                    || f.current.title.to_lowercase().contains(&query))
                && f.current.link.as_ref().is_none_or(|l| {
                    live.as_ref()
                        .is_some_and(|r| l.active(&r.tools.registry, None))
                })
            });
            files.sort_by_key(|f| std::cmp::Reverse(f.current.updated_at));
            if files.is_empty() {
                "You have no personal notes.".into()
            } else {
                let mut list = String::from("Your personal notes in this DM");
                for f in files {
                    list.push_str("\n• ");
                    list.push_str(&f.current.markdown);
                    if let Some(link) = f.current.link {
                        list.push_str(&format!(" — Saved link: {} ({})", link.label, link.url));
                    }
                }
                list
            }
        }
        Request::Forget(target) => match match_one(&files, "personal/", &target) {
            Match::Ambiguous => {
                "Several personal notes match. Use the exact wording of the one you want to remove."
                    .into()
            }
            Match::None => "I couldn’t find that personal note. Use its exact wording.".into(),
            Match::One(file) => {
                let operation = crypto::tag(&app.config, ("forget", &key, &operation))?;
                let owner_key = if legacy_ids.contains(&file.id) { &legacy_key } else { &key };
                mark_forgotten(app, &mut tx, owner_key, file, Some(operation)).await?;
                forgotten = true;
                "Removed your personal note and its revision history.".into()
            }
        },
        Request::Save { path, text, link } => {
            if link.as_ref().is_some_and(|l| {
                !live
                    .as_ref()
                    .is_some_and(|r| l.active(&r.tools.registry, None))
            }) {
                return Err(Error::Denied);
            }
            let full = files.len() >= app.config.notes.files;
            let mut same = files.into_iter().filter(|f| f.path == path);
            let old = same.next();
            if same.next().is_some() { return Err(Error::Conflict); }
            let legacy_owner = old.as_ref().is_some_and(|f| legacy_ids.contains(&f.id));
            let owner_key = if legacy_owner { &legacy_key } else { &key };
            if old.is_none() && full {
                return Err(Error::Conflict);
            }
            let durable = durable_expiry(&app.config, now);
            let expires_at = old
                .as_ref()
                .map_or(durable, |f| durable.min(f.current.expires_at));
            let source = Source {
                scope: if legacy_owner { capability.scope } else { scope },
                run: Uuid::new_v4(),
                actor: Some(actor.clone()),
                grants: vec![],
                team_id: event.team_id.clone(),
                app_id: app.config.app_id.clone(),
                generation: app.config.generation,
                event_micros: Some(micros),
                verified_at: now,
                expires_at,
            };
            let replacement = old.as_ref().and_then(|f| {
                let body = &f.current.markdown;
                let (before, purpose) = body.rsplit_once(" for ")?;
                let (after, new_purpose) = text.rsplit_once(" for ")?;
                (!body.contains('\n')
                    && purpose == new_purpose
                    && before.rsplit_once(' ')?.0 == after.rsplit_once(' ')?.0)
                    .then_some(body.as_str())
            });
            let markdown = crate::worker::merge_note(old.as_ref(), text, replacement);
            crate::worker::validate_note(&markdown, app.config.notes.document_bytes)
                .map_err(|_| Error::Invalid)?;
            store(
                app,
                &mut tx,
                owner_key,
                &path,
                old,
                Version {
                    origins: vec![],
                    revision: 1,
                    title: text[..text.floor_char_boundary(80)].into(),
                    markdown,
                    link,
                    sources: vec![source],
                    updated_at: now,
                    expires_at,
                },
            )
            .await?;
            if expires_at >= durable && durable.timestamp() == 253402300799 {
                format!("Personal note saved in MEMORY.md: {text}.")
            } else {
                format!(
                    "Personal note saved in MEMORY.md: {text} (until {} UTC).",
                    expires_at.format("%Y-%m-%d %H:%M")
                )
            }
        }
    };
    tx.commit().await?;
    if forgotten && let Err(error) = cleanup(&app.db).await {
        tracing::warn!(event = "notes.cleanup", outcome = "retry", ?error);
    }
    Ok(Some(reply))
}
