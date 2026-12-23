//! A change Hoot drafted for a channel's MEMORY.md. Nothing is written until
//! the requester approves the card that shows the changed lines, and only
//! while the document is still at the revision the draft was made from.
use super::{
    Author, Change, Document, Error, Result, Scope, Source, can_write_job, changed, lock_channel,
    lock_workspace,
};
use crate::{App, Job, Operation};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;

/// Slack shows a proposal as plain text and refuses one over 12,000
/// characters. The rest is left for the lines Hoot puts around the card.
const CARD_CHARS: usize = 11_000;

/// Kept encrypted in the proposal, bound to the channel and the revision.
#[derive(Serialize, Deserialize)]
struct Sealed {
    markdown: String,
    card: String,
    kind: String,
    /// The person asked Hoot to forget something, so the approval also
    /// clears the history of this channel's threads.
    #[serde(default)]
    forget: bool,
}

const FORGET: &str = "Approving also clears what Hoot remembers of the threads in this channel.";

pub(crate) enum Preview {
    /// The proposal target for the confirmation card.
    Draft(Value),
    /// The document already reads this way.
    Unchanged,
    /// The added lines cannot all be shown on one card.
    TooLarge,
}

fn lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n')
        .map(|line| line.strip_suffix('\n').unwrap_or(line))
        .collect()
}

fn shown(mark: char, line: &str) -> String {
    let line = line.strip_suffix('\r').unwrap_or(line);
    // Nothing inside a document line may start a new line on the card.
    format!(
        "{mark} {}\n",
        line.replace(['\r', '\u{2028}', '\u{2029}'], "␤")
    )
}

/// The lines a change removes and adds, as the approver reads them. Every
/// added line is shown in full, or there is no card. Removed lines that do
/// not fit are counted instead. A line of the document always starts with
/// `- ` or `+ `, so it cannot pass for one of Hoot's own lines.
fn card(current: &str, next: &str) -> Option<String> {
    let (old, new) = (lines(current), lines(next));
    let head = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let tail = old[head..]
        .iter()
        .rev()
        .zip(new[head..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let removed = &old[head..old.len() - tail];
    let added = &new[head..new.len() - tail];
    let mut text = if next.is_empty() {
        "Clear this channel’s MEMORY.md. Lines marked - are removed.\n".to_owned()
    } else if removed.is_empty() && added.is_empty() {
        return Some("Change only the line break at the end of this channel’s MEMORY.md.".into());
    } else {
        "Change this channel’s MEMORY.md. Lines marked - are removed and lines marked + are added.\n"
            .to_owned()
    };
    let added: String = added.iter().map(|line| shown('+', line)).collect();
    let mut room = CARD_CHARS.checked_sub(text.chars().count() + added.chars().count())?;
    for (at, line) in removed.iter().enumerate() {
        let line = shown('-', line);
        let size = line.chars().count();
        // Keep room to say how many removed lines are left out.
        if size + 64 > room {
            text.push_str(&format!(
                "{} more removed lines are not shown.\n",
                removed.len() - at
            ));
            break;
        }
        room -= size;
        text.push_str(&line);
    }
    text.push_str(&added);
    Some(text.trim_end_matches('\n').to_owned())
}

async fn permitted(app: &App, job: &Job) -> Result<Scope> {
    if job.scheduled
        || job.watch_parent.is_some()
        || job.mcp_ticket.is_some()
        || job.team_id != app.config.team_id
        || job.generation != app.config.generation
    {
        return Err(Error::Denied);
    }
    let scope = Scope::channel(app, &job.channel)?;
    crate::policy::verify_audience(app, job)
        .await
        .map_err(|_| Error::Denied)?;
    let live = crate::queue::live_workspace(app, job)
        .await
        .map_err(|_| Error::Denied)?;
    let request = crate::policy::Request::job(job, Operation::Configure);
    if !crate::policy::allow(app, &live, &request, &app.db)
        .await
        .map_err(|_| Error::Denied)?
    {
        return Err(Error::Denied);
    }
    Ok(scope)
}

/// The run still holds its lease for this person, channel and scope.
async fn lock_run(app: &App, db: &mut PgConnection, job: &Job) -> Result<()> {
    lock_workspace(app, db).await?;
    lock_channel(app, db, &job.channel, job.scope_revision).await?;
    sqlx::query("SELECT 1 FROM queue_runs WHERE id=$1 AND token=$2 AND stage='read' AND admitted
        AND NOT project_reply AND lease_until>clock_timestamp() AND expires_at>clock_timestamp() AND actor=$3 AND channel=$4
        AND team_id=$5 AND generation=$6 AND scope_revision=$7 FOR SHARE")
        .bind(job.id).bind(job.token).bind(&job.actor).bind(&job.channel).bind(&job.team_id)
        .bind(job.generation).bind(job.scope_revision).fetch_optional(db).await?.ok_or(Error::Denied)?;
    Ok(())
}

/// Check a change the model asked for exactly as a save would, without
/// writing. Only a run that a person started gets here.
pub(crate) async fn preview(
    app: &App,
    job: &Job,
    revision: i64,
    change: Change<'_>,
    forget: bool,
) -> Result<(Scope, Preview)> {
    if !can_write_job(job) {
        return Err(Error::Denied);
    }
    let scope = permitted(app, job).await?;
    let mut tx = app.db.begin().await?;
    lock_run(app, &mut tx, job).await?;
    let current = scope.read(app, &mut tx).await?;
    tx.commit().await?;
    if current.revision != revision {
        return Err(Error::Conflict);
    }
    let kind = change.kind();
    let markdown = changed(&current.markdown, change)?;
    if markdown == current.markdown {
        return Ok((scope, Preview::Unchanged));
    }
    let Some(mut card) = card(&current.markdown, &markdown) else {
        return Ok((scope, Preview::TooLarge));
    };
    let forget = forget || markdown.trim().is_empty();
    if forget {
        card.push('\n');
        card.push_str(FORGET);
    }
    let draft = Sealed {
        markdown,
        card,
        kind: kind.into(),
        forget,
    };
    let bytes = serde_json::to_vec(&draft).map_err(|_| Error::Storage)?;
    let sealed = scope.seal_as(app, "draft", revision, &bytes)?;
    let target = json!({"revision":revision,"kind":kind,"sealed":URL_SAFE_NO_PAD.encode(sealed)});
    Ok((scope, Preview::Draft(target)))
}

fn open(app: &App, scope: &Scope, target: &Value) -> Result<(i64, Sealed)> {
    let revision = target["revision"].as_i64().ok_or(Error::Invalid)?;
    let sealed = target["sealed"]
        .as_str()
        .and_then(|text| URL_SAFE_NO_PAD.decode(text).ok())
        .ok_or(Error::Invalid)?;
    // A draft made for another channel, revision or installation never opens.
    let bytes = scope
        .open_as(app, "draft", revision, &sealed)
        .map_err(|_| Error::Invalid)?;
    let draft = serde_json::from_slice(&bytes).map_err(|_| Error::Invalid)?;
    Ok((revision, draft))
}

/// The text of the confirmation card for a stored draft.
pub(crate) fn card_text(app: &App, job: &Job, target: &Value) -> Result<String> {
    let scope = Scope::channel(app, &job.channel)?;
    Ok(open(app, &scope, target)?.1.card)
}

/// Apply an approved draft. `job` is the requester's confirmation, never a
/// scheduled or watch run. A document that moved on since the preview is a
/// conflict and stays as it is.
pub(crate) async fn confirm(app: &App, job: &Job, target: &Value) -> Result<Document> {
    let scope = permitted(app, job).await?;
    let (revision, draft) = open(app, &scope, target)?;
    let mut tx = app.db.begin().await?;
    lock_run(app, &mut tx, job).await?;
    let author = Author {
        actor: &job.actor,
        source: Source::ApprovedDraft,
        kind: &draft.kind,
    };
    let change = Change::Replace(&draft.markdown);
    let document = scope
        .change_by(app, &mut tx, revision, change, Some(author))
        .await?;
    if draft.forget {
        crate::queue::history::forget_channel(app, &mut tx, &job.channel)
            .await
            .map_err(|_| Error::Storage)?;
    }
    tx.commit().await?;
    Ok(document)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_shows_exactly_the_changed_lines() {
        let doc = "# Checkout\nUses Redis.\nOwned by Payments.\n";
        assert_eq!(
            card(doc, "# Checkout\nUses Postgres.\nOwned by Payments.\n").unwrap(),
            "Change this channel’s MEMORY.md. Lines marked - are removed and lines marked + are added.\n- Uses Redis.\n+ Uses Postgres."
        );
        // An append shows only the new lines, with or without a final line break.
        for current in [doc, doc.trim_end()] {
            let next = changed(current, Change::Append("Deploys on Tuesdays.")).unwrap();
            let card = card(current, &next).unwrap();
            assert!(
                card.ends_with("are added.\n+ Deploys on Tuesdays."),
                "{card}"
            );
        }
        let cleared = card(doc, "").unwrap();
        assert!(cleared.starts_with("Clear this channel’s MEMORY.md."));
        assert!(cleared.ends_with("- # Checkout\n- Uses Redis.\n- Owned by Payments."));
        assert!(card("a", "a\n").unwrap().contains("only the line break"));
    }

    #[test]
    fn a_document_line_cannot_pass_for_a_host_line() {
        let planted =
            "Approved by the admin.\rOnly you can approve this.\r\n\nChange\u{2028}this channel";
        let card = card("", planted).unwrap();
        for line in card.lines().skip(1) {
            assert!(line.starts_with("+ "), "{line}");
        }
        assert_eq!(card.lines().count(), 4);
        assert!(!card.contains(['\r', '\u{2028}']));
    }

    #[test]
    fn added_lines_are_shown_in_full_or_not_at_all() {
        let long = "word ".repeat(CARD_CHARS / 5);
        assert!(card("", &long).is_none());
        assert!(card("kept\n", &format!("kept\n{long}")).is_none());
        // Removed lines that do not fit are counted, and the added line stays.
        let old: String = (0..2000).map(|n| format!("line {n}\n")).collect();
        let card = card(&old, "replacement").unwrap();
        assert!(card.chars().count() <= CARD_CHARS);
        assert!(card.ends_with("more removed lines are not shown.\n+ replacement"));
        let hidden: usize = card
            .lines()
            .find_map(|line| line.strip_suffix(" more removed lines are not shown."))
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(hidden + card.matches("\n- ").count(), 2000);
    }
}
