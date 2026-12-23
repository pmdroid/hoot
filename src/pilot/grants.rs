//! Channel grants against PostgreSQL: concurrent revocation, stale runs,
//! cross-channel isolation and plugins added without a migration.
use super::*;
use crate::{Access, policy};

async fn channel_grants(db: &PgPool, channel: &str) -> Result<Workspace> {
    Ok(
        sqlx::query_as("SELECT * FROM channel_workspace WHERE channel=$1")
            .bind(channel)
            .fetch_one(db)
            .await?,
    )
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
async fn replicas_share_grants_and_revocation(db: PgPool) -> Result<()> {
    let (p, second, _) = http::fixture(db).await?;
    assert!(queue::admit(&p.app, &question(1, "U2", "Any errors?")).await?);
    let job = queue::claim(&second)
        .await?
        .expect("claimed on the second replica");
    assert!(allowed(&second, &job, "http_fixture", Access::Read).await?);

    // Revoke the shared grant while the other replica holds the lease.
    sqlx::query(
        "UPDATE channel_grants SET approved=false WHERE channel='C1' AND plugin_id='http_fixture'",
    )
    .execute(&p.app.db)
    .await?;
    for app in [&p.app, &second] {
        assert!(!allowed(app, &job, "http_fixture", Access::Read).await?);
    }
    let reason: String = sqlx::query_scalar(
        "SELECT reason FROM audit_log WHERE run_id=$1 AND plugin_id='http_fixture' ORDER BY id DESC LIMIT 1",
    )
    .bind(job.id)
    .fetch_one(&p.app.db)
    .await?;
    assert_eq!(reason, "target");

    // A new run gets the narrower grants. Restoring the grant does not
    // widen it, because the run keeps the grants it was admitted with.
    let mut followup = question(2, "U2", "And now?");
    followup.mention = true;
    assert!(queue::admit(&p.app, &followup).await?);
    let job = queue::claim(&p.app).await?.expect("second run");
    assert!(!allowed(&p.app, &job, "http_fixture", Access::Read).await?);
    sqlx::query(
        "UPDATE channel_grants SET approved=true WHERE channel='C1' AND plugin_id='http_fixture'",
    )
    .execute(&p.app.db)
    .await?;
    assert!(!allowed(&second, &job, "http_fixture", Access::Read).await?);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn channels_and_new_plugins_are_isolated_without_migrations(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    // A second channel with GitHub still pending, written like the old build.
    sqlx::query(
        "INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode,pending_sources)
         SELECT team_id,generation,'C3','two',true,scope_revision+100,'mentions','{github}' FROM workspace",
    )
    .execute(&p.app.db)
    .await?;
    let c3 = channel_grants(&p.app.db, "C3").await?;
    assert!(c3.approved().next().is_none());
    let mut ask = question(9, "U2", "GitHub issues?");
    ask.channel = "C3".into();
    ask.mention = true;
    assert!(queue::admit(&p.app, &ask).await?);
    let job = queue::claim(&p.app).await?.expect("C3 run");
    assert_eq!(job.channel, "C3");
    assert!(!allowed(&p.app, &job, "github", Access::Read).await?);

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
