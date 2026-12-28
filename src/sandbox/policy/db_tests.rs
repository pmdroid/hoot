//! The sandbox rule against PostgreSQL: the migration's defaults, admin
//! changes, the queue lease, pauses, revocation and the audit log.
use super::*;
use crate::{
    Stage,
    fixtures::{self, FakeProviders},
};
use anyhow::Result;
use std::sync::Arc;

/// Action, operation, reason, mode and sandbox revision of an audit row.
type AuditRow = (String, String, String, Option<String>, Option<i64>);

/// An active workspace and channel C1 at scope 5, with Quick Checks,
/// Mockups, image generation and repository reads of any repository all on.
pub(in crate::sandbox) async fn setup(db: sqlx::PgPool) -> Result<(App, Arc<FakeProviders>)> {
    let providers = Arc::new(FakeProviders::default());
    let app = fixtures::app_with_providers(db, providers.clone()).await;
    sqlx::query("UPDATE workspace SET active=true, channel='C1', scope_revision=5")
        .execute(&app.db)
        .await?;
    sqlx::query(
        "INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,
            reply_mode,quick_checks,quick_checks_revision,mockups,mockups_revision,
            image_generation,image_generation_revision,repository_allowlist)
         VALUES ('T1',1,'C1','one',true,5,'mentions',true,1,true,1,true,1,NULL)",
    )
    .execute(&app.db)
    .await?;
    Ok((app, providers))
}

/// A run in C1 under scope 5, claimed for reading with a live lease.
pub(in crate::sandbox) async fn claim(app: &App, root: &str) -> Result<Job> {
    claim_at(app, root, root).await
}

/// Like [`claim`], for the message `ts` in the thread `root`.
pub(in crate::sandbox) async fn claim_at(app: &App, root: &str, ts: &str) -> Result<Job> {
    let mut job = fixtures::job(root);
    job.ts = ts.into();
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

/// Hand the run over to a delivery worker with a new token, as the queue
/// does once the answer is sealed. The read token no longer holds.
async fn hand_over(app: &App, job: &Job) -> Result<Job> {
    let mut send = job.clone();
    send.token = Uuid::new_v4();
    send.stage = Stage::Send;
    sqlx::query(
        "UPDATE queue_runs SET stage='send', token=$2, answer='sealed',
            lease_until=clock_timestamp()+interval '30 seconds' WHERE id=$1",
    )
    .bind(job.id)
    .bind(send.token)
    .execute(&app.db)
    .await?;
    Ok(send)
}

pub(in crate::sandbox) async fn toggle(app: &App, enabled: bool, revision: i64) -> Result<Setting> {
    let editor = Editor {
        actor: "UADMIN",
        admin: true,
    };
    change(&app.db, "T1", 1, "C1", editor, Change { enabled, revision })
        .await
        .map_err(|e| anyhow::anyhow!("{e:?}"))
}

fn reason(d: Decision) -> &'static str {
    assert_eq!(d.allowed, d.reason == "scratch", "{d:?}");
    d.reason
}

async fn act(app: &App, job: &Job, action: Action) -> &'static str {
    reason(recheck(app, job, action).await)
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn scratch_needs_its_own_admin_opt_in_and_no_provider(db: sqlx::PgPool) -> Result<()> {
    let (app, providers) = setup(db).await?;
    // Off by default, whatever Quick Checks, Mockups, images and repository
    // reads say.
    assert_eq!(
        setting(&app.db, "T1", 1, "C1").await?,
        Some(Setting {
            enabled: false,
            revision: 0
        })
    );
    assert_eq!(setting(&app.db, "T1", 1, "C9").await?, None);
    let first = claim(&app, "100.000001").await?;
    assert_eq!(
        reason(open(&app, &first, Mode::Scratch, 0).await),
        "sandbox_off"
    );

    // Only an admin turns it on, and only from the revision they saw.
    let member = Editor {
        actor: "UMEMBER",
        admin: false,
    };
    let on = Change {
        enabled: true,
        revision: 0,
    };
    assert!(matches!(
        change(&app.db, "T1", 1, "C1", member, on).await,
        Err(ChangeError::Refused(Refused::NotAdmin))
    ));
    let stale = Change {
        enabled: true,
        revision: 7,
    };
    let admin = || Editor {
        actor: "UADMIN",
        admin: true,
    };
    assert!(matches!(
        change(&app.db, "T1", 1, "C1", admin(), stale).await,
        Err(ChangeError::Refused(Refused::Conflict))
    ));
    assert!(matches!(
        change(&app.db, "T1", 1, "C9", admin(), on).await,
        Err(ChangeError::Refused(Refused::Conflict))
    ));
    assert_eq!(setting(&app.db, "T1", 1, "C1").await?.unwrap().revision, 0);
    // Two admins saving the same revision: one wins, the other must reload.
    let (a, b) = tokio::join!(
        change(&app.db, "T1", 1, "C1", admin(), on),
        change(&app.db, "T1", 1, "C1", admin(), on)
    );
    let won = [a, b].into_iter().filter(|r| r.is_ok()).count();
    assert_eq!(won, 1);
    assert_eq!(
        setting(&app.db, "T1", 1, "C1").await?,
        Some(Setting {
            enabled: true,
            revision: 1
        })
    );

    // Repository access off and no provider or plugin connection at all.
    sqlx::query("UPDATE channel_settings SET repository_allowlist='{}'")
        .execute(&app.db)
        .await?;
    sqlx::query("DELETE FROM channel_grants")
        .execute(&app.db)
        .await?;
    let job = claim(&app, "100.000002").await?;
    assert_eq!(reason(open(&app, &job, Mode::Scratch, 1).await), "scratch");
    for action in [Action::Exec, Action::Edit, Action::Poll, Action::Deliver] {
        assert_eq!(act(&app, &job, action).await, "scratch", "{action:?}");
    }
    // Opening again under the same revision is the same sandbox.
    assert_eq!(reason(open(&app, &job, Mode::Scratch, 1).await), "scratch");
    // A repository is refused and leaves no sandbox behind to fall back to.
    let repo = claim(&app, "100.000003").await?;
    assert_eq!(
        reason(open(&app, &repo, Mode::Repository, 1).await),
        "repository_unavailable"
    );
    assert_eq!(act(&app, &repo, Action::Exec).await, "not_open");
    let recorded: Vec<(Uuid, String, i64, i64)> = sqlx::query_as(
        "SELECT run_id,mode,scope_revision,sandbox_revision FROM sandbox_runs ORDER BY opened_at",
    )
    .fetch_all(&app.db)
    .await?;
    assert_eq!(recorded, [(job.id, "scratch".to_owned(), 5, 1)]);

    // Nothing reached a provider, a token exchange or an outside service.
    assert!(providers.calls.lock().unwrap().is_empty());
    assert!(providers.reads.lock().unwrap().is_empty());
    assert!(providers.prompts.lock().unwrap().is_empty());
    assert!(providers.external.lock().unwrap().is_empty());
    assert!(providers.grants.lock().unwrap().is_empty());
    assert!(providers.refresh_scope.lock().unwrap().is_none());

    // Decisions name the mode, the operation and the revision, and never
    // the question, a command or a result.
    let decisions: Vec<AuditRow> = sqlx::query_as(
        "SELECT action,operation,reason,sandbox_mode,sandbox_revision FROM audit_log
         WHERE run_id=$1 ORDER BY id",
    )
    .bind(job.id)
    .fetch_all(&app.db)
    .await?;
    let allow = |op: &str| {
        (
            "access.allow".to_owned(),
            op.to_owned(),
            "scratch".to_owned(),
            Some("scratch".to_owned()),
            Some(1),
        )
    };
    assert_eq!(
        decisions,
        [
            allow("Sandbox.Open"),
            allow("Sandbox.Exec"),
            allow("Sandbox.Edit"),
            allow("Sandbox.Poll"),
            allow("Sandbox.Deliver"),
            allow("Sandbox.Open"),
        ]
    );
    let repository: (String, Option<String>) = sqlx::query_as(
        "SELECT reason,sandbox_mode FROM audit_log WHERE run_id=$1 AND operation='Sandbox.Open'",
    )
    .bind(repo.id)
    .fetch_one(&app.db)
    .await?;
    assert_eq!(
        repository,
        (
            "repository_unavailable".to_owned(),
            Some("repository".to_owned())
        )
    );
    let leaked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE row_to_json(audit_log)::text LIKE '%private-question%'",
    )
    .fetch_one(&app.db)
    .await?;
    assert_eq!(leaked, 0);
    let changes: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT actor,action,reason FROM audit_log WHERE operation='Sandbox.Configure' ORDER BY id",
    )
    .fetch_all(&app.db)
    .await?;
    let row = |actor: &str, action: &str, reason: &str| {
        (actor.to_owned(), action.to_owned(), Some(reason.to_owned()))
    };
    // The two concurrent saves may land in either order, so compare sorted.
    let mut sorted = changes;
    sorted.sort();
    assert_eq!(
        sorted,
        [
            row("UADMIN", "access.deny", "stale_revision"),
            row("UADMIN", "access.deny", "stale_revision"),
            row("UADMIN", "access.deny", "stale_revision"),
            row("UADMIN", "channel.sandbox.on", "admin"),
            row("UMEMBER", "access.deny", "not_admin"),
        ]
    );
    let behavior: Vec<Vec<String>> = sqlx::query_scalar(
        "SELECT changed_fields FROM channel_behavior_audit WHERE channel='C1' ORDER BY id",
    )
    .fetch_all(&app.db)
    .await?;
    assert_eq!(behavior, [vec!["sandbox_on".to_owned()]]);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn pauses_leases_and_policy_changes_apply_on_the_next_check(db: sqlx::PgPool) -> Result<()> {
    let (app, _) = setup(db).await?;
    assert_eq!(toggle(&app, true, 0).await?.revision, 1);
    let job = claim(&app, "200.000001").await?;
    assert_eq!(reason(open(&app, &job, Mode::Scratch, 1).await), "scratch");

    // Pausing the channel or Hoot stops the next action, and resuming
    // restores it.
    for (pause, resume) in [
        (
            "UPDATE channel_settings SET active=false",
            "UPDATE channel_settings SET active=true",
        ),
        (
            "UPDATE workspace SET active=false",
            "UPDATE workspace SET active=true",
        ),
    ] {
        sqlx::query(pause).execute(&app.db).await?;
        assert_eq!(act(&app, &job, Action::Exec).await, "paused");
        assert_eq!(act(&app, &job, Action::Deliver).await, "paused");
        sqlx::query(resume).execute(&app.db).await?;
        assert_eq!(act(&app, &job, Action::Exec).await, "scratch");
    }
    // Changing the channel's grants moves it to a new scope.
    sqlx::query("UPDATE channel_settings SET scope_revision=6")
        .execute(&app.db)
        .await?;
    assert_eq!(act(&app, &job, Action::Edit).await, "stale_scope");
    sqlx::query("UPDATE channel_settings SET scope_revision=5")
        .execute(&app.db)
        .await?;
    assert_eq!(act(&app, &job, Action::Edit).await, "scratch");

    // A sealed result goes to a delivery worker after the VM is gone. The
    // old read token cannot deliver, the new send lease can.
    let send = hand_over(&app, &job).await?;
    assert_eq!(act(&app, &job, Action::Deliver).await, "lease");
    assert_eq!(act(&app, &job, Action::Exec).await, "lease");
    assert_eq!(act(&app, &send, Action::Deliver).await, "scratch");
    assert_eq!(act(&app, &send, Action::Exec).await, "lease");

    // Turning the sandbox off and on again before delivery suppresses the
    // pending result: it was made under an older revision.
    assert_eq!(toggle(&app, false, 1).await?.revision, 2);
    assert_eq!(act(&app, &send, Action::Deliver).await, "sandbox_off");
    assert_eq!(toggle(&app, true, 2).await?.revision, 3);
    assert_eq!(act(&app, &send, Action::Deliver).await, "stale_sandbox");

    // A run offered the sandbox before the change cannot open it, and a run
    // offered it now can, without reviving the older one.
    let late = claim(&app, "200.000002").await?;
    assert_eq!(
        reason(open(&app, &late, Mode::Scratch, 1).await),
        "stale_sandbox"
    );
    assert_eq!(act(&app, &late, Action::Exec).await, "not_open");
    let fresh = claim(&app, "200.000003").await?;
    assert_eq!(
        reason(open(&app, &fresh, Mode::Scratch, 3).await),
        "scratch"
    );
    assert_eq!(act(&app, &send, Action::Deliver).await, "stale_sandbox");

    // A lost lease stops the run at once.
    sqlx::query(
        "UPDATE queue_runs SET lease_until=clock_timestamp()-interval '1 second' WHERE id=$1",
    )
    .bind(fresh.id)
    .execute(&app.db)
    .await?;
    assert_eq!(act(&app, &fresh, Action::Exec).await, "lease");

    // Policy storage going away denies instead of guessing.
    app.db.close().await;
    assert_eq!(
        reason(open(&app, &fresh, Mode::Scratch, 3).await),
        "unavailable"
    );
    assert_eq!(act(&app, &fresh, Action::Deliver).await, "unavailable");
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn delivery_still_checks_a_repository_the_run_left(db: sqlx::PgPool) -> Result<()> {
    let (app, _) = setup(db).await?;
    let granted = toggle(&app, true, 0).await?;
    let job = claim(&app, "202.000001").await?;
    let target = crate::sandbox::seed::Target {
        repository: "owner/name".into(),
        provider: "github".into(),
        connection: "main".into(),
        connection_revision: 4,
        connection_digest: "a".repeat(64),
        policy_revision: 2,
    };
    let mut request = Request::job(&job, Action::Open, Mode::Repository, granted.revision);
    request.repository = Some(&target);
    assert!(check(&app, &request).await.allowed);
    assert!(
        open(&app, &job, Mode::Scratch, granted.revision)
            .await
            .allowed
    );
    assert_eq!(repository_target(&app.db, job.id).await?, None);
    let send = hand_over(&app, &job).await?;
    assert!(!recheck(&app, &send, Action::Deliver).await.allowed);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn repository_grant_is_pinned_and_rechecked_after_teardown(db: sqlx::PgPool) -> Result<()> {
    let (app, _) = setup(db).await?;
    let granted = toggle(&app, true, 0).await?;
    let job = claim(&app, "201.000001").await?;
    let target = crate::sandbox::seed::Target {
        repository: "owner/name".into(),
        provider: "github".into(),
        connection: "main".into(),
        connection_revision: 4,
        connection_digest: "a".repeat(64),
        policy_revision: 2,
    };
    let mut request = Request::job(&job, Action::Open, Mode::Repository, granted.revision);
    request.repository = Some(&target);
    assert!(check(&app, &request).await.allowed);
    assert_eq!(repository_target(&app.db, job.id).await?, Some(target));
    let send = hand_over(&app, &job).await?;
    // This fixture has no connection. Delivery must fail even when the
    // sandbox itself is still granted to the channel.
    assert!(!recheck(&app, &send, Action::Deliver).await.allowed);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn outbound_requires_an_admin_and_the_reviewed_network_revisions(
    db: sqlx::PgPool,
) -> Result<()> {
    let (app, _) = setup(db).await?;
    assert!(!outbound_enabled(&app, "C1", 0).await?);
    toggle(&app, true, 0).await?;
    sqlx::query("UPDATE channel_settings SET sandbox_previews=true")
        .execute(&app.db)
        .await?;
    assert!(!outbound_enabled(&app, "C1", 1).await?);
    let approve = |admin, workspace, channel| {
        change_features(
            &app.db,
            "T1",
            1,
            "C1",
            Editor { actor: "U1", admin },
            Change {
                enabled: true,
                revision: 1,
            },
            Features {
                previews: None,
                outbound: Some(true),
                network: Some(NetworkRevision { workspace, channel }),
            },
        )
    };
    assert!(matches!(
        approve(false, 1, 1).await,
        Err(ChangeError::Refused(Refused::NotAdmin))
    ));
    for (workspace, channel) in [(0, 1), (1, 0)] {
        assert!(matches!(
            approve(true, workspace, channel).await,
            Err(ChangeError::Refused(Refused::Conflict))
        ));
    }
    assert!(!outbound_enabled(&app, "C1", 1).await?);
    assert_eq!(approve(true, 1, 1).await.unwrap().revision, 2);
    assert!(matches!(
        approve(true, 1, 1).await,
        Err(ChangeError::Refused(Refused::Conflict))
    ));
    assert!(outbound_enabled(&app, "C1", 2).await?);
    assert!(!outbound_enabled(&app, "C1", 1).await?);
    let audit:Vec<String> = sqlx::query_scalar(
        "SELECT changed_fields FROM channel_behavior_audit WHERE channel='C1' ORDER BY id DESC LIMIT 1",
    ).fetch_one(&app.db).await?;
    assert!(audit.contains(&"sandbox_outbound_on".to_owned()));
    toggle(&app, false, 2).await?;
    assert!(!outbound_enabled(&app, "C1", 2).await?);
    toggle(&app, true, 3).await?;
    assert!(!outbound_enabled(&app, "C1", 4).await?);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn outbound_follows_live_workspace_and_channel_rules(db: sqlx::PgPool) -> Result<()> {
    let (app, _) = setup(db).await?;
    sqlx::query(
        "UPDATE channel_settings SET sandbox=true,sandbox_outbound=true,sandbox_revision=1",
    )
    .execute(&app.db)
    .await?;
    let current = || outbound_enabled(&app, "C1", 1);
    assert!(current().await?);
    sqlx::query("INSERT INTO workspace_network_rules(team_id,generation,origin) VALUES ('T1',1,'https://registry.npmjs.org')")
        .execute(&app.db).await?;
    assert!(current().await?);
    sqlx::query("INSERT INTO channel_network_rules(team_id,generation,channel,origin) VALUES ('T1',1,'C1','https://other.example')")
        .execute(&app.db).await?;
    assert!(!current().await?);
    sqlx::query("INSERT INTO channel_network_rules(team_id,generation,channel,origin) VALUES ('T1',1,'C1','https://registry.npmjs.org')")
        .execute(&app.db).await?;
    assert!(current().await?);
    sqlx::query("UPDATE channel_settings SET network_block_all=true")
        .execute(&app.db)
        .await?;
    assert!(!current().await?);
    sqlx::query("UPDATE channel_settings SET network_block_all=false, active=false")
        .execute(&app.db)
        .await?;
    assert!(!current().await?);
    Ok(())
}
