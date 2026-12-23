use super::*;
use crate::tools::{Change, Project};
use serde::Deserialize;
use serde_json::json;

mod dashboard;
pub(crate) use dashboard::routes;

#[derive(Default, Serialize, Deserialize)]
struct Board {
    goal: String,
    decisions: Vec<String>,
    tasks: Vec<Task>,
}
#[derive(Serialize, Deserialize)]
struct Task {
    text: String,
    done: bool,
}

#[derive(FromRow)]
struct Record {
    #[sqlx(flatten)]
    scope: Scope,
    project_version: Uuid,
    project_state: Option<String>,
    project_started: Option<DateTime<Utc>>,
    project_until: Option<DateTime<Utc>>,
    project_data: Option<Vec<u8>>,
    muted: bool,
}

impl Record {
    fn board(&self, app: &App) -> Result<Board> {
        let Some(data) = &self.project_data else {
            return Ok(Board::default());
        };
        let opened = self
            .scope
            .open(app, ("project", self.project_version), data)?;
        Ok(serde_json::from_slice(&opened)?)
    }

    fn view(&self, app: &App) -> Result<Value> {
        Ok(
            json!({"version":self.project_version,"channel":self.scope.channel,"root":self.scope.root,
            "started":self.project_started,"state":self.project_state,"until":self.project_until,"quiet":self.muted,"board":self.board(app)?}),
        )
    }

    fn transition(&self, app: &App, p: &Project) -> Result<(&str, Board)> {
        use Change::*;
        let mut b = self.board(app)?;
        let state = self.project_state.as_deref().unwrap_or("");
        let text = p.text.clone().unwrap_or_default();
        let i = p.number.unwrap_or_default().saturating_sub(1);
        let editable = matches!(state, "active" | "paused");
        let next = match p.change {
            Start if state.is_empty() || state == "ended" => {
                b = Board {
                    goal: text,
                    ..Default::default()
                };
                "active"
            }
            Pause if state == "active" => "paused",
            Resume if state == "paused" => "active",
            End if editable => "ended",
            Forget if !state.is_empty() => "forgotten",
            Goal if editable => {
                b.goal = text;
                state
            }
            Decision if editable => {
                b.decisions.push(text);
                state
            }
            Task if editable => {
                b.tasks.push(self::Task { text, done: false });
                state
            }
            CorrectDecision if editable && i < b.decisions.len() => {
                b.decisions[i] = text;
                state
            }
            CorrectTask if editable && i < b.tasks.len() => {
                b.tasks[i].text = text;
                state
            }
            Complete if editable && i < b.tasks.len() => {
                b.tasks[i].done = true;
                state
            }
            _ => anyhow::bail!("invalid transition"),
        };
        ensure!(serde_json::to_vec(&b)?.len() <= 8192);
        Ok((next, b))
    }
}

async fn record(app: &App, j: &Job, db: &mut PgConnection) -> Result<Record> {
    let state = live(app, j, db).await?;
    Ok(sqlx::query_as(
        "SELECT t.*, $2::jsonb AS access_scope FROM queue_threads t
        WHERE history_version=$1 AND (project_state IS NULL OR
        (project_scope=$2 AND (project_until IS NULL OR project_until>clock_timestamp())))",
    )
    .bind(state.history_version)
    .bind(state.scope.access_scope)
    .fetch_one(db)
    .await?)
}

pub(crate) async fn inspect(app: &App, j: &Job, p: &Project) -> Result<Value> {
    let mut tx = app.db.begin().await?;
    let r = record(app, j, &mut tx).await?;
    if p.change == Change::Inspect {
        let mut view = r.view(app)?;
        view.as_object_mut().unwrap().remove("version");
        if r.project_state.is_some() {
            // Only confirmed, retained turns can mint citations. Never turn
            // model-supplied project strings into verified links.
            let times:Vec<String>=sqlx::query_scalar("SELECT ts FROM thread_turns
                WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=$4 AND scope_revision=$5
                AND access_scope=$6 AND seq<(SELECT cutoff FROM queue_runs WHERE id=$7) AND (expires_at IS NULL OR expires_at>clock_timestamp())
                ORDER BY seq DESC LIMIT 12")
                .bind(&j.team_id).bind(j.generation).bind(&j.channel).bind(&j.root).bind(j.scope_revision)
                .bind(&r.scope.access_scope).bind(j.id).fetch_all(&mut *tx).await?;
            view["confirmed_turns"]=Value::Array(times.into_iter().filter(|ts|crate::slack::timestamp(ts))
                .map(|ts|json!({"ts":ts,"citation":format!("https://slack.com/archives/{}/p{}",j.channel,ts.replace('.', ""))})).collect());
        }
        return Ok(view);
    }
    if p.change == Change::Start && !direct(&j.text) {
        return Ok(
            json!({"clarification":"Please ask directly, for example “Start a project for checkout migration”."}),
        );
    }
    let Ok((next, b)) = r.transition(app, p) else {
        return Ok(
            json!({"clarification":"Check this thread’s project status, item number and 8 KiB project limit before trying again."}),
        );
    };
    let days = app.config.threads.days;
    let retention = if p.change == Change::Start {
        if days == 0 {
            "indefinite (operator setting)".into()
        } else {
            format!("{days} × 24 hours from confirmation (operator limit)")
        }
    } else {
        r.project_until
            .map_or("indefinite".into(), |d| d.to_rfc3339())
    };
    let behavior = match next {
        "active" if r.muted => "Quiet remains on. Mention Hoot to reply.",
        "active" => {
            "Eligible replies beyond 30 minutes can go to OpenRouter. Smart still decides selectively. Missing Slack message events require a mention."
        }
        "forgotten" => {
            "Delete this project and Hoot’s thread history. Slack keeps its messages. Channel rules apply."
        }
        _ => "Channel rules apply. Stored history remains until expiry or forget.",
    };
    let item = match p.change {
        Change::Complete => format!(
            "Complete task {} — {}",
            p.number.unwrap(),
            b.tasks[p.number.unwrap() - 1].text
        ),
        Change::Task | Change::Decision => p.text.clone().unwrap_or_default(),
        Change::CorrectTask | Change::CorrectDecision => format!(
            "Replace item {} with {}",
            p.number.unwrap(),
            p.text.as_deref().unwrap_or_default()
        ),
        _ => String::new(),
    };
    let detail = format!(
        "{:?} project → {next}\nGoal: {}\n{item}\nShared with eligible members of <#{}>. Project retention: {retention}. {behavior}",
        p.change, b.goal, j.channel
    );
    Ok(json!({"version":r.project_version,"days":days,"quiet":r.muted,"summary":detail}))
}

pub(crate) fn direct(text: &str) -> bool {
    let s = text.trim().to_ascii_lowercase().replace('’', "'");
    let s = s
        .strip_prefix("hoot, ")
        .unwrap_or(&s)
        .trim_start_matches(',')
        .trim_start();
    let s = s
        .strip_prefix("can you ")
        .or_else(|| s.strip_prefix("could you "))
        .unwrap_or(s);
    let s = s.strip_prefix("please ").unwrap_or(s);
    !s.contains(['\n', '\r', '>', '<', '"', '“', '`'])
        && s.contains("project")
        && [
            "start a project",
            "start this project",
            "start project",
            "create a project",
            "make this thread ",
            "use this thread ",
            "keep this thread ",
            "let's keep this thread ",
            "let's start a project",
            "turn this thread into ",
            "start a new project",
        ]
        .iter()
        .any(|prefix| s.starts_with(prefix))
}

pub(crate) async fn confirm(app: &App, j: &Job, p: &Project, target: &Value) -> Result<bool> {
    crate::worker::authorized(app, j, &[crate::Operation::Configure]).await?;
    let mut tx = app.db.begin().await?;
    let r = record(app, j, &mut tx).await?;
    if target["version"] != json!(r.project_version)
        || target["quiet"] != r.muted
        || target["days"] != app.config.threads.days
    {
        return Ok(false);
    }
    save(app, &mut tx, &r, p, &j.actor, Some(j.id)).await?;
    tx.commit().await?;
    tracing::info!(event="project.change",change=?p.change,run_id=%j.id);
    Ok(true)
}

async fn save(
    app: &App,
    db: &mut PgConnection,
    r: &Record,
    p: &Project,
    actor: &str,
    owner: Option<Uuid>,
) -> Result<()> {
    let (state, b) = r.transition(app, p)?;
    sqlx::query(
        "INSERT INTO audit_log(team_id,actor,action,run_id,scope_revision,operation)
        VALUES ($1,$2,$3,$4,$5,$6)",
    )
    .bind(&r.scope.team_id)
    .bind(actor)
    .bind(if owner.is_some() {
        "project.change"
    } else {
        "project.dashboard"
    })
    .bind(owner)
    .bind(r.scope.scope_revision)
    .bind(format!("{:?}", p.change))
    .execute(&mut *db)
    .await?;
    let v = Uuid::new_v4();
    if p.change == Change::Forget {
        let s = &r.scope;
        sqlx::query("DELETE FROM queue_runs WHERE team_id=$1 AND generation=$2 AND channel=$3 AND root=$4 AND scope_revision=$5 AND id IS DISTINCT FROM $6 AND id IS DISTINCT FROM (SELECT edit_of FROM queue_runs WHERE id=$6)")
            .bind(&s.team_id).bind(s.generation).bind(&s.channel).bind(&s.root).bind(s.scope_revision).bind(owner).execute(&mut *db).await?;
        sqlx::query("UPDATE queue_runs SET text='',answer='',proposal='{}',slack_parts=NULL WHERE id=(SELECT edit_of FROM queue_runs WHERE id=$1)").bind(owner).execute(&mut *db).await?;
        erase(db, s, Some((&s.root, s.scope_revision))).await?;
        return Ok(());
    }
    let sealed = seal(
        app,
        &r.scope.aad(app, ("project", v))?,
        &Zeroizing::new(serde_json::to_vec(&b)?),
    )?;
    let start = p.change == Change::Start;
    let changed=sqlx::query("UPDATE queue_threads SET project_version=$2,project_state=$3,project_data=$4,
        project_scope=$5,project_started=CASE WHEN $6 THEN now() ELSE project_started END,
        project_until=CASE WHEN $6 THEN now()+nullif($7,0)*interval '24 hours' ELSE project_until END
        WHERE project_version=$1 AND (project_until IS NULL OR project_until>clock_timestamp())")
        .bind(r.project_version).bind(v).bind(state).bind(sealed).bind(&r.scope.access_scope).bind(start)
        .bind(app.config.threads.days).execute(db).await?;
    ensure!(changed.rows_affected() == 1);
    Ok(())
}

pub(super) async fn purge(app: &App) -> Result<()> {
    sqlx::query(authorized!("UPDATE queue_threads t SET project_state=NULL,project_version=gen_random_uuid(),
        project_scope=NULL,project_started=NULL,project_data=NULL,project_until=NULL
        WHERE t.team_id=$1 AND project_state IS NOT NULL AND (project_until<=clock_timestamp()
        OR NOT EXISTS (SELECT FROM thread_access a WHERE (a.team_id,a.generation,a.channel,a.scope_revision,a.access_scope)
        =(t.team_id,t.generation,t.channel,t.scope_revision,t.project_scope)))"))
        .bind(&app.config.team_id).execute(&app.db).await?;
    Ok(())
}

pub(super) async fn context(
    app: &App,
    db: &mut PgConnection,
    s: &Scope,
    version: Uuid,
) -> Result<Option<(Value, Option<DateTime<Utc>>)>> {
    let r:Option<Record>=sqlx::query_as("SELECT t.*,project_scope AS access_scope FROM queue_threads t WHERE history_version=$1
        AND project_state IN ('active','paused') AND project_scope=$2 AND (project_until IS NULL OR project_until>clock_timestamp())")
        .bind(version).bind(&s.access_scope).fetch_optional(db).await?;
    r.map(|r| {
        Ok((
            json!({"state":r.project_state,"board":r.board(app)?}),
            r.project_until,
        ))
    })
    .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_direct_request_can_start_a_project() {
        for text in [
            "Hoot, let’s keep this thread as our migration project",
            "Please start a project for checkout",
        ] {
            assert!(direct(text))
        }
        for text in [
            "> Start a project",
            "Someone said start a project",
            "“Start a project”",
            "Explain this\nStart a project",
            "`start a project`",
            "&gt; start a project",
        ] {
            assert!(!direct(text))
        }
        assert!(
            serde_json::from_value::<Project>(json!({"change":"inspect","root":"elsewhere"}))
                .is_err()
        );
    }
}
