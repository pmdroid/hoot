//! Slack DMs never enter the shared channel queue. Only the verified sender
//! in this exact private DM can read or edit this document.
use super::{Change, Error, Scope, ScopeKind, lock_workspace, tagged};
use crate::{App, Event};

enum Command<'a> {
    Read,
    Replace(&'a str),
    Append(&'a str),
    Delete(&'a str),
}

fn command(text: &str) -> Option<Command<'_>> {
    let text = text.trim();
    let lower = text.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "show memory.md" | "show my memory" | "list my notes" | "read memory.md"
    ) {
        return Some(Command::Read);
    }
    if lower == "clear memory.md" {
        return Some(Command::Replace(""));
    }
    for marker in ["replace memory.md:", "replace memory.md\n"] {
        if lower.starts_with(marker) {
            return Some(Command::Replace(text[marker.len()..].trim_start()));
        }
    }
    for marker in ["remember that ", "remember ", "append to memory.md:"] {
        if lower.starts_with(marker) {
            return Some(Command::Append(text[marker.len()..].trim_start()));
        }
    }
    for marker in ["forget that ", "forget "] {
        if lower.starts_with(marker) {
            return Some(Command::Delete(text[marker.len()..].trim()));
        }
    }
    None
}

pub(crate) async fn direct_message(app: &App, event: &Event) -> anyhow::Result<Option<String>> {
    let Some(command) = command(&event.text) else {
        return Ok(None);
    };
    if event.team_id != app.config.team_id
        || !crate::slack::valid_id(&event.actor, "UW")
        || !crate::slack::valid_id(&event.channel, "D")
        || event.actor == app.config.bot_user_id
    {
        return Ok(None);
    }
    let member = app.slack.member(&event.actor).await?;
    if !member.eligible || member.id != event.actor || member.team_id != event.team_id {
        return Ok(None);
    }
    apply(app, event, command)
        .await
        .map_err(|e| anyhow::anyhow!("private memory unavailable: {e:?}"))
}

async fn apply(app: &App, event: &Event, command: Command<'_>) -> super::Result<Option<String>> {
    let scope = Scope::new(
        app,
        ScopeKind::Dm {
            sender: &event.actor,
            address: &event.channel,
        },
    )?;
    let mut tx = app.db.begin().await?;
    lock_workspace(app, &mut tx).await?;
    let key = tagged(app, ("dm-event", &scope.key, &event.event_id))?;
    let receipt = sqlx::query(
        "INSERT INTO memory_dm_receipts(team_id,generation,event_key)
        VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
    )
    .bind(&event.team_id)
    .bind(app.config.generation)
    .bind(key)
    .execute(&mut *tx)
    .await?;
    if receipt.rows_affected() == 0 {
        return Ok(None);
    }
    let doc = scope.read(app, &mut tx).await?;
    let change = match command {
        Command::Read => None,
        Command::Replace(text) => Some(Change::Replace(text)),
        Command::Append(text) => Some(Change::Append(text)),
        Command::Delete(old) => Some(Change::Edit { old, new: "" }),
    };
    let reply = if let Some(change) = change {
        match scope.change(app, &mut tx, doc.revision, change).await {
            Ok(_) => "Updated your private MEMORY.md.".into(),
            Err(Error::Invalid) => "I didn’t update MEMORY.md. Use plain Markdown without credentials.".into(),
            Err(Error::Conflict) => "I didn’t update MEMORY.md. The document changed or the text didn’t match exactly once.".into(),
            Err(error) => return Err(error),
        }
    } else if doc.markdown.is_empty() {
        "Your private MEMORY.md is empty.".into()
    } else {
        // Slack personal replies disable markup, mentions and unfurls.
        let end = doc
            .markdown
            .floor_char_boundary(doc.markdown.len().min(8 * 1024));
        let suffix = if end < doc.markdown.len() {
            "\n\n[Preview truncated.]"
        } else {
            ""
        };
        format!(
            "Your private MEMORY.md:\n\n{}{suffix}",
            &doc.markdown[..end]
        )
    };
    tx.commit().await?;
    Ok(Some(reply))
}
