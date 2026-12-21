//! Channel grants against PostgreSQL: the versioned backfill, manual
//! rollback, replicas on the previous build, concurrent revocation, stale
//! runs, cross-channel isolation and plugins added without a migration.
use super::*;
use crate::{Access, Grant, MIGRATIONS, fixtures::granted, policy};

const ROLLBACK: &str = include_str!("../../migrations/rollback/0016_connection_grants.sql");
const ROLLBACK_SENTRY_FIXED: &str =
    include_str!("../../migrations/rollback/0019_sentry_fixed_capability.sql");

/// The grant mapping: 0016 creates it and 0019 adds the fixed-channel Sentry
/// capability. 0017 is unrelated to grants.
async fn grant_mapping(db: &PgPool) -> Result<()> {
    apply(db, 16..=16).await?;
    apply(db, 19..=19).await
}

async fn apply(db: &PgPool, versions: std::ops::RangeInclusive<i64>) -> Result<()> {
    for m in MIGRATIONS.iter().filter(|m| versions.contains(&m.version)) {
        sqlx::raw_sql(&m.sql).execute(db).await?;
    }
    Ok(())
}

async fn channel_grants(db: &PgPool, channel: &str) -> Result<Workspace> {
    Ok(
        sqlx::query_as("SELECT * FROM channel_workspace WHERE channel=$1")
            .bind(channel)
            .fetch_one(db)
            .await?,
    )
}

/// What the offline fixture derives from the same columns, with the stored
/// credential revisions.
fn expected(w: &Workspace, revision: i64) -> Vec<Grant> {
    let mut grants = granted(w.clone()).grants.0;
    grants.iter_mut().for_each(|g| g.revision = revision);
    grants.sort_by(|a, b| {
        (&a.plugin, &a.connection, a.operation as u8).cmp(&(
            &b.plugin,
            &b.connection,
            b.operation as u8,
        ))
    });
    grants
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn upgrade_backfills_grants_keeps_runs_and_rolls_back(db: PgPool) -> Result<()> {
    apply(&db, 1..=15).await?;
    // The manual rollbacks remove their own sqlx bookkeeping row.
    sqlx::raw_sql("CREATE TABLE _sqlx_migrations (version bigint PRIMARY KEY)")
        .execute(&db)
        .await?;
    // An installation from the previous release: two channels, Datadog saved
    // but still pending in C1, Linear writes on, and a run in flight in C1.
    sqlx::raw_sql(
        "INSERT INTO workspace(team_id,generation,active,channel,scope_revision,model,tools,
            org,project,project_id,environment,revision,linear_scope,linear_writes,linear_oauth,
            linear_key_revision,datadog_site,datadog_key_revision,sentry_key_revision)
         VALUES ('T1',1,true,'C1',3,'google/flash',true,'acme','checkout','42','production',9,
            'workspace',true,true,4,'datadoghq.eu',4,4);
         INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode,pending_sources)
         VALUES ('T1',1,'C1','one',true,3,'mentions','{datadog}'),
                ('T1',1,'C2','two',true,2,'mentions','{linear,datadog}');
         INSERT INTO queue_threads(team_id,generation,channel,root,scope_revision) VALUES ('T1',1,'C1','1.0',3);
         INSERT INTO queue_runs(id,team_id,generation,channel,root,scope_revision,actor,ts,text,cutoff,
            model_revision,model,tools,org,project,project_id,environment)
         VALUES ('00000000-0000-0000-0000-000000000001','T1',1,'C1','1.0',3,'U1','1.0','Any errors?',1,
            0,'google/flash',true,'acme','checkout','42','production');",
    )
    .execute(&db)
    .await?;
    grant_mapping(&db).await?;

    for channel in ["C1", "C2"] {
        let w = channel_grants(&db, channel).await?;
        // The retired Datadog column still maps to a pending legacy row,
        // which no bundled plugin reads.
        let (retired, current): (Vec<_>, Vec<_>) = w
            .grants
            .0
            .iter()
            .cloned()
            .partition(|g| g.plugin == "datadog");
        assert!(
            retired.len() == 1 && !retired[0].approved,
            "{channel}: {retired:?}"
        );
        assert_eq!(current, expected(&w, 4), "{channel}");
    }
    // Nothing pending became approved. C2 keeps Sentry only.
    let c1 = channel_grants(&db, "C1").await?;
    assert!(c1.grant("datadog", Access::Read).is_none());
    assert!(c1.grant("linear", Access::Write).is_some());
    let c2 = channel_grants(&db, "C2").await?;
    assert_eq!(
        c2.approved().map(|g| g.plugin.as_str()).collect::<Vec<_>>(),
        ["sentry"]
    );

    // The in-flight run adopted exactly C1's approved grants.
    let pinned: sqlx::types::Json<Vec<Grant>> = sqlx::query_scalar("SELECT grants FROM queue_runs")
        .fetch_one(&db)
        .await?;
    assert_eq!(pinned.0, c1.approved().cloned().collect::<Vec<_>>());

    // A replica on the previous build inserts without grants. The trigger pins them.
    sqlx::raw_sql(
        "INSERT INTO queue_runs(id,team_id,generation,channel,root,scope_revision,actor,ts,text,cutoff,
            model_revision,model,tools,org,project,project_id,environment)
         VALUES ('00000000-0000-0000-0000-000000000002','T1',1,'C1','1.0',3,'U2','2.0','More?',2,
            0,'google/flash',true,'acme','checkout','42','production')",
    )
    .execute(&db)
    .await?;
    let count: i64 = sqlx::query_scalar("SELECT count(DISTINCT grants::text) FROM queue_runs")
        .fetch_one(&db)
        .await?;
    assert_eq!(count, 1);

    // Rollback restores the previous schema with the legacy data intact.
    // Roll back the newer mapping first.
    sqlx::raw_sql(ROLLBACK_SENTRY_FIXED).execute(&db).await?;
    let fixed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM channel_grants WHERE 'sentry_fixed' = ANY (capabilities)",
    )
    .fetch_one(&db)
    .await?;
    assert_eq!(fixed, 0);
    // Unfinished runs follow the restored mapping, so the old build still
    // accepts them.
    let c1_old = channel_grants(&db, "C1").await?;
    let pinned: Vec<sqlx::types::Json<Vec<Grant>>> =
        sqlx::query_scalar("SELECT grants FROM queue_runs")
            .fetch_all(&db)
            .await?;
    for run in pinned {
        assert_eq!(run.0, c1_old.approved().cloned().collect::<Vec<_>>());
    }
    sqlx::raw_sql(ROLLBACK).execute(&db).await?;
    let tables: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pg_tables WHERE tablename='channel_grants'")
            .fetch_one(&db)
            .await?;
    assert_eq!(tables, 0);
    let pending: Vec<String> =
        sqlx::query_scalar("SELECT pending_sources FROM channel_workspace WHERE channel='C2'")
            .fetch_one(&db)
            .await?;
    assert_eq!(pending, ["linear", "datadog"]);
    // Upgrading again yields the same grants.
    grant_mapping(&db).await?;
    assert_eq!(channel_grants(&db, "C1").await?.grants.0, c1.grants.0);
    Ok(())
}

async fn allowed(app: &App, job: &Job, plugin: &str, access: Access) -> Result<bool> {
    let Ok(live) = queue::live_workspace(app, job).await else {
        return Ok(false);
    };
    Ok(policy::allow(
        app,
        &live,
        &policy::Request::plugin(job, plugin, access),
        &app.db,
    )
    .await?)
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn replicas_on_either_build_share_grants_and_revocation(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    let mut second = App::new(p.app.db.clone(), fixtures::config())?;
    second.slack = p.slack.clone();
    second.providers = p.providers.clone();

    assert!(queue::admit(&p.app, &question(1, "U2", "Any errors?")).await?);
    let job = queue::claim(&second)
        .await?
        .expect("claimed on the second replica");
    assert!(allowed(&second, &job, "sentry", Access::Read).await?);
    assert!(allowed(&p.app, &job, "linear", Access::Write).await?);

    // The previous build revokes Linear writes through the legacy column
    // while the run is leased elsewhere. Both replicas deny at once.
    sqlx::query("UPDATE workspace SET linear_writes=false, revision=revision+1")
        .execute(&p.app.db)
        .await?;
    for app in [&p.app, &second] {
        assert!(!allowed(app, &job, "linear", Access::Write).await?);
        assert!(!allowed(app, &job, "sentry", Access::Read).await?);
    }
    let reason: String = sqlx::query_scalar(
        "SELECT reason FROM audit_log WHERE run_id=$1 AND plugin_id='linear' ORDER BY id DESC LIMIT 1",
    )
    .bind(job.id)
    .fetch_one(&p.app.db)
    .await?;
    assert_eq!(reason, "target");

    // A new run gets the narrower grants. Turning writes back on does not
    // widen it, because the run keeps the grants it was admitted with.
    assert!(queue::admit(&p.app, &question(2, "U2", "And now?")).await?);
    let job = queue::claim(&p.app).await?.expect("second run");
    assert!(allowed(&p.app, &job, "linear", Access::Read).await?);
    sqlx::query("UPDATE workspace SET linear_writes=true, revision=revision+1")
        .execute(&p.app.db)
        .await?;
    assert!(!allowed(&second, &job, "linear", Access::Write).await?);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn channels_and_new_plugins_are_isolated_without_migrations(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    // A second channel approved for Sentry only, written like the old build.
    sqlx::query(
        "INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode,pending_sources)
         SELECT team_id,generation,'C3','two',true,scope_revision+100,'mentions','{linear}' FROM workspace",
    )
    .execute(&p.app.db)
    .await?;
    let c3 = channel_grants(&p.app.db, "C3").await?;
    assert_eq!(
        c3.approved().map(|g| g.plugin.as_str()).collect::<Vec<_>>(),
        ["sentry"]
    );
    let mut ask = question(9, "U2", "Linear issues?");
    ask.channel = "C3".into();
    ask.mention = true;
    assert!(queue::admit(&p.app, &ask).await?);
    let job = queue::claim(&p.app).await?.expect("C3 run");
    assert_eq!(job.channel, "C3");
    assert!(!allowed(&p.app, &job, "linear", Access::Read).await?);
    assert!(allowed(&p.app, &job, "sentry", Access::Read).await?);

    // A plugin with no migration, enum or provider switch. It starts
    // unapproved, survives legacy resyncs and works once approved.
    sqlx::query(
        "INSERT INTO connection_credentials(team_id,provider,revision,key_id,nonce,ciphertext)
         VALUES ('T1','fixture',1,'key1',decode(repeat('00',24),'hex'),decode(repeat('00',17),'hex'))",
    )
    .execute(&p.app.db)
    .await?;
    sqlx::query(
        "INSERT INTO channel_grants(team_id,generation,channel,scope_revision,plugin_id,connection_id,
            operation,resource,capabilities,connection_revision)
         SELECT team_id,generation,channel,scope_revision,'fixture','shared','read','{\"region\":\"eu\"}','{fixture}',1
           FROM channel_settings WHERE channel='C3'",
    )
    .execute(&p.app.db)
    .await?;
    sqlx::query("UPDATE workspace SET revision=revision+1")
        .execute(&p.app.db)
        .await?;
    let c3 = channel_grants(&p.app.db, "C3").await?;
    assert!(
        c3.grants
            .iter()
            .any(|g| g.plugin == "fixture" && !g.approved)
    );
    assert!(!c3.capable("fixture", "fixture"));
    sqlx::query("UPDATE channel_grants SET approved=true WHERE plugin_id='fixture'")
        .execute(&p.app.db)
        .await?;
    let c3 = channel_grants(&p.app.db, "C3").await?;
    assert!(c3.capable("fixture", "fixture"));
    // C1 never sees it, and the earlier C3 run was not widened.
    assert!(
        !channel_grants(&p.app.db, "C1")
            .await?
            .grants
            .iter()
            .any(|g| g.plugin == "fixture")
    );
    assert!(!allowed(&p.app, &job, "fixture", Access::Read).await?);
    Ok(())
}
