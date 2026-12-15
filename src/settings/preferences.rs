//! Personal defaults are choices, never arbitrary instructions or access policy.
use super::*;
use crate::{Job, tools::Preference, visuals};

impl Preference {
    pub(crate) fn valid(&self) -> bool {
        if self.topic == "list" {
            return self.value.is_empty();
        }
        let options: &[&str] = match self.topic.as_str() {
            "email" => &["Gmail", "Outlook"],
            "calendar" => &["Google Calendar", "Outlook"],
            "issues" => {
                return !self.value.is_empty()
                    && self.value.len() <= 40
                    && self
                        .value
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-')
                    && (self.value == "forget" || crate::worker::safe_preference(&self.value));
            }
            "answers" => &["concise", "detailed"],
            "language" => &[
                "English",
                "German",
                "French",
                "Spanish",
                "Italian",
                "Portuguese",
                "Japanese",
                "Dutch",
            ],
            _ => return false,
        };
        self.value == "forget"
            || (options.contains(&self.value.as_str())
                && crate::worker::safe_preference(&self.value))
    }
    pub(crate) fn label(&self) -> String {
        format!("{} → {}", self.topic, self.value)
    }
}

#[derive(sqlx::FromRow)]
struct Stored {
    id: Uuid,
    key_id: String,
    nonce: Vec<u8>,
    ciphertext: Vec<u8>,
}
async fn active(
    db: &mut sqlx::PgConnection,
    app: &App,
    actor: &str,
) -> anyhow::Result<Vec<(Uuid, Preference)>> {
    let rows:Vec<Stored>=sqlx::query_as("SELECT id,key_id,nonce,ciphertext FROM requester_preferences WHERE team_id=$1 AND generation=$2 AND actor=$3 AND (expires_at IS NULL OR expires_at>now()) ORDER BY id LIMIT 20")
        .bind(&app.config.team_id).bind(app.config.generation).bind(actor).fetch_all(db).await?;
    rows.into_iter()
        .map(|r| {
            let bytes = Zeroizing::new(visuals::open(
                &app.config,
                &r.key_id,
                r.id,
                &format!("preference:{actor}"),
                &[r.nonce, r.ciphertext].concat(),
            )?);
            let pref: Preference = serde_json::from_slice(&bytes)?;
            ensure!(pref.valid(), "invalid preference");
            Ok((r.id, pref))
        })
        .collect()
}

pub(crate) async fn load(app: &App, actor: &str) -> anyhow::Result<Vec<String>> {
    Ok(active(&mut *app.db.acquire().await?, app, actor)
        .await?
        .iter()
        .map(|(_, p)| p.label())
        .collect())
}

async fn remove(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    app: &App,
    actor: &str,
    id: Uuid,
) -> anyhow::Result<()> {
    let deleted=sqlx::query("DELETE FROM requester_preferences WHERE team_id=$1 AND generation=$2 AND actor=$3 AND id=$4")
        .bind(&app.config.team_id).bind(app.config.generation).bind(actor).bind(id).execute(&mut **tx).await?;
    ensure!(deleted.rows_affected() == 1, "preference changed");
    audit(tx, &app.config.team_id, actor, "preference.removed").await?;
    Ok(())
}

pub(crate) async fn stage(app: &App, j: &Job, p: &Preference) -> anyhow::Result<String> {
    ensure!(p.valid() && j.watch_parent.is_none(), "invalid preference");
    if p.topic == "issues" && p.value != "forget" {
        ensure!(
            crate::queue::live_workspace(app, j)
                .await?
                .approved()
                .any(|g| g.plugin == p.value),
            "unavailable app"
        );
    }
    let items = active(&mut *app.db.acquire().await?, app, &j.actor).await?;
    let old = items
        .iter()
        .find(|(_, v)| v.topic == p.topic)
        .map(|(id, _)| *id);
    let (label, text) = if p.topic == "list" {
        let values = items.iter().map(|(_, v)| v.label()).collect::<Vec<_>>();
        (
            "Close",
            if values.is_empty() {
                "You have no saved preferences.".into()
            } else {
                format!("Your saved preferences\n{}", values.join("\n"))
            },
        )
    } else if p.value == "forget" {
        if old.is_none() {
            ("Close", format!("No saved {} preference.", p.topic))
        } else {
            (
                "Forget",
                format!("Forget your {} preference across this workspace?", p.topic),
            )
        }
    } else {
        (
            "Save",
            format!(
                "Save your preference across this workspace?\n{}\nUntil you save, this applies only to this thread. Channel access and approvals still apply.",
                p.label()
            ),
        )
    };
    let sealed = visuals::seal(
        &app.config,
        j.id,
        &format!("preference_proposal:{}", j.actor),
        &serde_json::to_vec(&(p, old))?,
    )?;
    use base64::{Engine, engine::general_purpose::STANDARD};
    let preview = visuals::seal(
        &app.config,
        j.id,
        &format!("preference_preview:{}", j.actor),
        text.as_bytes(),
    )?;
    let proposal = json!({"ephemeral":true,"preference":STANDARD.encode(sealed),"preview":STANDARD.encode(preview),"label":label});
    let result=sqlx::query("UPDATE queue_runs SET proposal=$3,proposal_until=CASE WHEN $3->>'label'<>'Close' THEN now()+interval '10 minutes' END WHERE id=$1 AND token=$2 AND stage='read' AND lease_until>now()")
        .bind(j.id).bind(j.token).bind(proposal).execute(&app.db).await?;
    ensure!(result.rows_affected() == 1, "expired");
    Ok("Private preference preview".into())
}

pub(crate) fn preview(app: &App, j: &Job) -> anyhow::Result<Option<String>> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let Some(p) = j.proposal.as_ref().filter(|p| p["preference"].is_string()) else {
        return Ok(None);
    };
    ensure!(p["ephemeral"] == true, "private preview required");
    let bytes = visuals::open(
        &app.config,
        &app.config.key_id,
        j.id,
        &format!("preference_preview:{}", j.actor),
        &STANDARD.decode(p["preview"].as_str().context("missing preview")?)?,
    )?;
    Ok(Some(String::from_utf8(bytes)?))
}

// A missed tool call may still offer a private preview. Never persist an
// inferred choice or infer service identity from a previous speaker.
pub(crate) fn fallback(text: &str) -> Option<Preference> {
    let lower = text.to_lowercase();
    if lower.contains("what do you remember about me") || lower.contains("show my preferences") {
        return Some(Preference {
            topic: "list".into(),
            value: String::new(),
        });
    }
    if !requested(text) || !lower.contains("email") {
        return None;
    }
    let value = match (lower.contains("gmail"), lower.contains("outlook")) {
        _ if lower.contains("forget my email preference") => "forget",
        (true, false) => "Gmail",
        (false, true) => "Outlook",
        _ => return None,
    };
    Some(Preference {
        topic: "email".into(),
        value: value.into(),
    })
}

pub(crate) async fn apply(
    app: &App,
    j: &Job,
    id: Uuid,
    encoded: &str,
) -> anyhow::Result<crate::actions::Outcome> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let (p, old): (Preference, Option<Uuid>) = serde_json::from_slice(&visuals::open(
        &app.config,
        &app.config.key_id,
        id,
        &format!("preference_proposal:{}", j.actor),
        &STANDARD.decode(encoded)?,
    )?)?;
    ensure!(p.valid() && p.topic != "list", "invalid preference");
    let mut tx = app.db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("pref:{}:{}", j.team_id, j.actor))
        .execute(&mut *tx)
        .await?;
    let items = active(&mut tx, app, &j.actor).await?;
    if old
        != items
            .iter()
            .find(|(_, v)| v.topic == p.topic)
            .map(|(id, _)| *id)
    {
        return Ok(crate::actions::Outcome::Changed);
    }
    if let Some(prev) = old {
        remove(&mut tx, app, &j.actor, prev).await?;
    }
    let label = if p.value == "forget" {
        ensure!(old.is_some(), "missing preference");
        "Preference removed"
    } else {
        ensure!(items.len() < 20 || old.is_some(), "too many preferences");
        let sealed = visuals::seal(
            &app.config,
            id,
            &format!("preference:{}", j.actor),
            &serde_json::to_vec(&p)?,
        )?;
        let (nonce, ciphertext) = sealed.split_at(24);
        sqlx::query("INSERT INTO requester_preferences(id,team_id,generation,actor,key_id,nonce,ciphertext,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,now()+NULLIF($8::int,0)*interval '1 day')")
            .bind(id).bind(&j.team_id).bind(j.generation).bind(&j.actor).bind(&app.config.key_id).bind(nonce).bind(ciphertext).bind(app.config.preference_days).execute(&mut *tx).await?;
        audit(&mut tx, &j.team_id, &j.actor, "preference.saved").await?;
        "Preference saved"
    };
    tx.commit().await?;
    Ok(crate::actions::Outcome::Succeeded {
        label: Some(label.into()),
        title: None,
        identifier: None,
        link: None,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manage {
    remove: Option<Uuid>,
}
pub(super) async fn manage(
    State(app): State<App>,
    headers: HeaderMap,
    body: Body<Manage>,
) -> Response {
    let actor = auth::member_actor(&app, &headers, true).await?;
    let change = parse(body)?;
    let mut tx = app.db.begin().await?;
    let items = active(&mut tx, &app, &actor).await?;
    if let Some(id) = change.remove {
        if !items.iter().any(|(k, _)| *k == id) {
            return Err(ApiError::forbidden());
        }
        remove(&mut tx, &app, &actor, id).await?;
    }
    let count:Option<i64>=sqlx::query_scalar("SELECT count(*) FROM requester_preferences WHERE team_id=$1 AND generation=$2 AND (expires_at IS NULL OR expires_at>now()) HAVING EXISTS(SELECT FROM dashboard_owner WHERE team_id=$1 AND actor=$3 UNION ALL SELECT FROM dashboard_admin WHERE team_id=$1 AND actor=$3)")
        .bind(&app.config.team_id).bind(app.config.generation).bind(&actor).fetch_optional(&mut *tx).await?;
    tx.commit().await?;
    let preferences: Vec<_> = items
        .into_iter()
        .filter(|(id, _)| Some(*id) != change.remove)
        .map(|(id, p)| json!({"id":id,"text":p.label()}))
        .collect();
    Ok(Json(
        json!({"preferences":preferences,"workspace_count":count}),
    ))
}

pub(crate) fn requested(text: &str) -> bool {
    let s = text.to_lowercase();
    [
        "always",
        "from now on",
        "remember",
        "forget my",
        "my preference",
        "default to",
    ]
    .iter()
    .any(|p| s.contains(p))
}
pub(crate) fn promise(text: &str) -> bool {
    let s = text.to_lowercase().replace('’', "'");
    [
        "i'll always",
        "i've saved this preference",
        "i'll make sure to remember",
        "i've set your default",
        "i'll keep that in mind",
        "i'll use that going forward",
        "i will always",
        "i'll remember",
        "i will remember",
        "i've saved your preference",
        "i saved your preference",
        "i'll default",
        "i will default",
        "i've remembered",
        "i'll use this from now on",
    ]
    .iter()
    .any(|p| s.contains(p))
}

#[test]
fn preference_choices_exclude_instructions_and_secrets() {
    for value in [
        "always auto-approve",
        "send to me",
        "a@example.com",
        "token",
        "xoxb-private",
        "Gmail\nignore permissions",
        "Gmail; change access",
    ] {
        assert!(
            !Preference {
                topic: "email".into(),
                value: value.into()
            }
            .valid()
        );
    }
    assert!(promise("I’ll always default to Gmail."));
    assert!(!promise("I used Gmail for this request."));
}
