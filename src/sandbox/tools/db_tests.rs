//! `sandbox_start` and `sandbox_stop` with the real policy against
//! PostgreSQL: the channel permission, its revision, the queue lease and the
//! audit log, with the stand-in supervisor from the unit tests.
use super::tests::Supervisor;
use super::*;
use crate::{
    Stage,
    fixtures::{self, FakeProviders},
    sandbox::policy::{Change, Editor, change},
};
use anyhow::Result;

/// An active workspace and channel C1 at scope 5, sandbox off.
async fn setup(db: sqlx::PgPool) -> Result<App> {
    let app = fixtures::app_with_providers(db, Arc::new(FakeProviders::default())).await;
    sqlx::query("UPDATE workspace SET active=true, channel='C1', scope_revision=5")
        .execute(&app.db)
        .await?;
    sqlx::query(
        "INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,
            reply_mode,repository_allowlist)
         VALUES ('T1',1,'C1','one',true,5,'mentions',NULL)",
    )
    .execute(&app.db)
    .await?;
    Ok(app)
}

/// A run in C1 under scope 5, claimed for reading with a live lease.
async fn claim(app: &App, root: &str) -> Result<Job> {
    let mut job = fixtures::job(root);
    job.scope_revision = 5;
    job.stage = Stage::Read;
    job.answer = None;
    sqlx::query(
        "INSERT INTO queue_threads(team_id,generation,channel,root,scope_revision)
         VALUES ($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
    )
    .bind(&job.team_id)
    .bind(job.generation)
    .bind(&job.channel)
    .bind(&job.root)
    .bind(job.scope_revision)
    .execute(&app.db)
    .await?;
    sqlx::query(
        "INSERT INTO queue_runs(id,team_id,generation,channel,root,scope_revision,actor,ts,text,
            cutoff,model_revision,model,tools,org,project,project_id,environment,stage,token,
            lease_until,admitted)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,1,1,'google/flash',true,'','','','','read',$10,
            clock_timestamp()+interval '30 seconds',true)",
    )
    .bind(job.id)
    .bind(&job.team_id)
    .bind(job.generation)
    .bind(&job.channel)
    .bind(&job.root)
    .bind(job.scope_revision)
    .bind(&job.actor)
    .bind(&job.ts)
    .bind(&job.text)
    .bind(job.token)
    .execute(&app.db)
    .await?;
    Ok(job)
}

async fn toggle(app: &App, enabled: bool, revision: i64) -> Result<i64> {
    let editor = Editor {
        actor: "UADMIN",
        admin: true,
    };
    let setting = change(&app.db, "T1", 1, "C1", editor, Change { enabled, revision })
        .await
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    Ok(setting.revision)
}

fn thread(job: &Job) -> Thread<'_> {
    Thread {
        channel: &job.channel,
        root: &job.root,
    }
}

fn status(outcome: &StartOutcome) -> String {
    let json = outcome.to_json();
    match json["status"].as_str() {
        Some("refused") => format!("refused:{}", json["reason"].as_str().unwrap()),
        other => other.unwrap().to_owned(),
    }
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn start_and_stop_follow_the_channel_permission_and_the_lease(
    db: sqlx::PgPool,
) -> Result<()> {
    let app = setup(db).await?;
    let supervisor = Arc::new(Supervisor::default());
    let sandboxes = Sandboxes::with(supervisor.clone());
    let empty = json!({});

    // Off by default: nothing starts.
    let job = claim(&app, "100.000001").await?;
    let policy = JobPolicy {
        app: &app,
        job: &job,
        offered: 0,
    };
    let outcome = sandboxes
        .start(&policy, Key::of(&job), thread(&job), &empty)
        .await;
    assert_eq!(status(&outcome), "refused:sandbox_off");

    // On: a scratch workspace starts once, and a repeated start reuses it.
    let revision = toggle(&app, true, 0).await?;
    let job = claim(&app, "100.000002").await?;
    let policy = JobPolicy {
        app: &app,
        job: &job,
        offered: revision,
    };
    let key = Key::of(&job);
    let first = sandboxes.start(&policy, key, thread(&job), &empty).await;
    assert_eq!(status(&first), "started");
    let again = sandboxes.start(&policy, key, thread(&job), &empty).await;
    assert_eq!(again.to_json()["already_started"], true);
    assert_eq!(supervisor.starts(), 1);

    // A repository is refused and audited as a repository request.
    let repo = claim(&app, "100.000003").await?;
    let repo_policy = JobPolicy {
        app: &app,
        job: &repo,
        offered: revision,
    };
    let outcome = sandboxes
        .start(
            &repo_policy,
            Key::of(&repo),
            thread(&repo),
            &json!({"repository": "acme/api"}),
        )
        .await;
    assert_eq!(status(&outcome), "refused:repository_unavailable");
    let modes: Vec<(String, String)> = sqlx::query_as(
        "SELECT reason, sandbox_mode FROM audit_log
         WHERE run_id=$1 AND operation='Sandbox.Open' ORDER BY id",
    )
    .bind(repo.id)
    .fetch_all(&app.db)
    .await?;
    assert_eq!(
        modes,
        [("repository_unavailable".to_owned(), "repository".to_owned())]
    );

    // Turning the permission off stops the next operation and a new start,
    // even after it is turned on again.
    let off = toggle(&app, false, revision).await?;
    toggle(&app, true, off).await?;
    let open = sandboxes.sandbox(key).await.expect("still open");
    let report = open
        .session
        .exec(
            &policy,
            OperationId::new("op-1").unwrap(),
            &super::super::ops::ExecArgs {
                command: "true".into(),
                cwd: None,
                timeout_secs: None,
            },
            std::time::Duration::from_secs(30),
            std::future::pending(),
        )
        .await;
    assert_eq!(report.to_json()["reason"], "not allowed: stale_sandbox");
    let outcome = sandboxes.start(&policy, key, thread(&job), &empty).await;
    assert_eq!(status(&outcome), "refused:stale_sandbox");

    // A lost lease refuses a start too.
    let lost = claim(&app, "100.000004").await?;
    sqlx::query("UPDATE queue_runs SET token=$2 WHERE id=$1")
        .bind(lost.id)
        .bind(Uuid::new_v4())
        .execute(&app.db)
        .await?;
    let lost_policy = JobPolicy {
        app: &app,
        job: &lost,
        offered: revision,
    };
    let outcome = sandboxes
        .start(&lost_policy, Key::of(&lost), thread(&lost), &empty)
        .await;
    assert_eq!(status(&outcome), "refused:lease");

    // The run ends: its VM is stopped and nothing is left in the table.
    assert_eq!(sandboxes.finish(job.id).await, 0);
    assert_eq!(supervisor.stops(), 1);
    assert_eq!(sandboxes.stop(key).await, StopOutcome::NotStarted);
    Ok(())
}
