use super::{
    leases::{advance, controlled},
    *,
};
use std::sync::Arc;

const DOWN: &str = concat!(
    include_str!("../../../migrations/rollback/0035_thread_compaction.sql"),
    include_str!("../../../migrations/rollback/0034_thread_history.sql")
);
const UP: &str = concat!(
    include_str!("../../../migrations/0034_thread_history.sql"),
    include_str!("../../../migrations/0035_thread_compaction.sql")
);

async fn count(app: &App) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT count(*) FROM thread_turns")
        .fetch_one(&app.db)
        .await?)
}

async fn ask(app: &App, ts: &str) -> Result<Job> {
    let mut e = event("U1", ts, "1.0");
    e.mention = true;
    assert!(admit(app, &e).await?);
    next(app, Stage::Read).await
}

async fn across_day(db: PgPool, days: i32) -> Result<()> {
    let mut app = controlled(db).await?;
    Arc::get_mut(&mut app.config).unwrap().threads.days = days;
    let first = next(&app, Stage::Read).await?;
    answer(&app, &first, "private evidence", "2.0").await?;
    sqlx::query("UPDATE queue_runs SET expires_at=now()+interval '10 years', next_poll=now()")
        .execute(&app.db)
        .await?;
    advance(&app, 90000).await?;
    cleanup(&app).await?;
    assert!(
        !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT FROM queue_runs)")
            .fetch_one(&app.db)
            .await?
    );
    assert_eq!(count(&app).await?, i64::from(days != 1));
    // Defaults normally bind to pg_catalog at migration time. Rebind the
    // new job to the same simulated clock as lease and history checks.
    sqlx::raw_sql(
        "ALTER TABLE queue_runs ALTER received_at SET DEFAULT public.clock_timestamp(),
        ALTER expires_at SET DEFAULT public.now()+interval '24 hours'",
    )
    .execute(&app.db)
    .await?;
    let current = ask(&app, "3.0").await?;
    assert_eq!(history(&app, &current).await?.len(), usize::from(days != 1));
    if days != 1 {
        Arc::get_mut(&mut app.config).unwrap().threads.days = 1;
        history::prepare(&app).await?;
        assert_eq!(count(&app).await?, 0);
        assert!(history(&app, &current).await?.is_empty());
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn default_day(db: PgPool) -> Result<()> {
    across_day(db, 1).await
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn thirty_days(db: PgPool) -> Result<()> {
    across_day(db, 30).await
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn indefinite(db: PgPool) -> Result<()> {
    across_day(db, 0).await
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn checkpoint_race_forget_and_delayed_receipt(db: PgPool) -> Result<()> {
    let mut app = active(db).await?;
    Arc::get_mut(&mut app.config).unwrap().threads.turns = 1;
    for (q, a) in [("1.0", "2.0"), ("3.0", "4.0")] {
        answer(&app, &ask(&app, q).await?, "private evidence", a).await?;
    }
    let pending = ask(&app, "5.0").await?;
    complete(&app, &pending, "late reply").await?;
    let sending = next(&app, Stage::Send).await?;
    assert!(mark_sending(&app, &sending).await?);
    let current = ask(&app, "6.0").await?;
    let mut foreign = current.clone();
    foreign.channel = "C3".into();
    assert!(history(&app, &foreign).await.is_err());
    assert_eq!(history(&app, &current).await?.len(), 1);
    assert_eq!(count(&app).await?, 2);
    assert!(history::read(&app, &current, None, 51, None).await.is_err());
    let page = history::read(&app, &current, None, 1, Some(1)).await?;
    let seq = page.turns[0].0;
    let older = history::read(&app, &current, Some(seq), 1, None).await?;
    assert_eq!(older.turns[0].1.ts, "1.0");
    let worker = || history::publish(&app, &current, &page, seq, 1, b"private summary");
    let (a, b) = tokio::try_join!(worker(), worker())?;
    assert_ne!(a, b);
    let fresh = history::read(&app, &current, None, 2, Some(1)).await?;
    assert_eq!(fresh.checkpoint.as_ref().unwrap().bytes, b"private summary");
    assert!(
        history::read(&app, &current, None, 2, Some(2))
            .await?
            .checkpoint
            .is_none()
    );
    assert!(sqlx::query_scalar::<_,bool>("SELECT bool_and(position('private'::bytea in sealed)=0 AND position('private'::bytea in checkpoint)=0)
        FROM thread_turns CROSS JOIN queue_threads").fetch_one(&app.db).await?);
    assert!(sqlx::raw_sql(DOWN).execute(&app.db).await.is_err());
    assert!(history::publish(&app, &current, &fresh, seq, 2, b"new format").await?);
    let fresh = history::read(&app, &current, None, 2, Some(2)).await?;
    assert_eq!(fresh.checkpoint.as_ref().unwrap().bytes, b"new format");
    assert!(!history::publish(&app, &current, &fresh, seq, 1, b"downgrade").await?);
    history::forget(&app, &current).await?;
    assert!(
        history::publish(&app, &current, &fresh, seq, 1, b"late")
            .await
            .is_err()
    );
    assert!(history(&app, &current).await.is_err());
    confirm(&app, &sending, "7.0").await?;
    assert!(!confirm_echo(&app, "T1", 1, "C1", "1.0", sending.id, "7.0").await?);
    assert_eq!(count(&app).await?, 0);
    let later = ask(&app, "8.0").await?;
    let empty = history::read(&app, &later, None, 2, Some(1)).await?;
    assert!(empty.turns.is_empty() && empty.checkpoint.is_none());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn migration_preserves_deadlines_and_caps_stale_work(db: PgPool) -> Result<()> {
    let mut app = active(db).await?;
    answer(&app, &ask(&app, "1.0").await?, "legacy", "2.0").await?;
    sqlx::raw_sql(DOWN).execute(&app.db).await?;
    app.db = PgPool::connect_with((*app.db.connect_options()).clone()).await?;
    let stale = ask(&app, "3.0").await?;
    sqlx::raw_sql(
        "UPDATE queue_runs SET received_at=now()-interval '2 days',
       expires_at=now()+interval '2 days',next_poll=now()",
    )
    .execute(&app.db)
    .await?;
    sqlx::raw_sql(UP).execute(&app.db).await?;
    app.db = PgPool::connect_with((*app.db.connect_options()).clone()).await?;
    history::prepare(&app).await?;
    assert!(history(&app, &stale).await.is_err());
    cleanup(&app).await?;
    assert!(claim(&app).await?.is_none());
    let live = ask(&app, "4.0").await?;
    assert_eq!(history(&app, &live).await?[0].answer, "legacy");
    assert!(
        sqlx::query_scalar::<_, bool>(
            "SELECT legacy AND expires_at>now()+interval '47 hours' FROM thread_turns"
        )
        .fetch_one(&app.db)
        .await?
    );
    sqlx::query("UPDATE channel_settings SET active=false WHERE channel='C1'")
        .execute(&app.db)
        .await?;
    assert!(history(&app, &live).await.is_err());
    history::purge(&app).await?;
    assert_eq!(count(&app).await?, 0);
    sqlx::raw_sql(DOWN).execute(&app.db).await?;
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn checkpoint_expires_before_cleanup_and_cannot_be_republished(db: PgPool) -> Result<()> {
    let app = controlled(db).await?;
    let first = next(&app, Stage::Read).await?;
    answer(&app, &first, "temporary", "2.0").await?;
    sqlx::query("UPDATE thread_turns SET expires_at=now()+interval '10 seconds'")
        .execute(&app.db)
        .await?;
    let job = ask(&app, "3.0").await?;
    let page = history::read(&app, &job, None, 2, Some(1)).await?;
    let seq = page.turns[0].0;
    assert!(history::publish(&app, &job, &page, seq, 1, b"temporary").await?);
    let stale = history::read(&app, &job, None, 2, Some(1)).await?;
    assert!(stale.checkpoint.is_some());
    advance(&app, 11).await?;
    let expired = history::read(&app, &job, None, 2, Some(1)).await?;
    assert!(expired.turns.is_empty() && expired.checkpoint.is_none());
    assert!(!history::publish(&app, &job, &stale, seq, 1, b"late").await?);
    history::purge(&app).await?;
    assert_eq!(count(&app).await?, 0);
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT checkpoint IS NULL FROM queue_threads")
            .fetch_one(&app.db)
            .await?
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn authentication_binds_ciphertext_to_the_logical_turn(db: PgPool) -> Result<()> {
    let app = active(db).await?;
    for (q, a) in [("1.0", "2.0"), ("3.0", "4.0")] {
        answer(&app, &ask(&app, q).await?, "shared", a).await?;
    }
    sqlx::query("UPDATE thread_turns SET sealed=(SELECT sealed FROM thread_turns WHERE ts='1.0') WHERE ts='3.0'").execute(&app.db).await?;
    assert!(history(&app, &ask(&app, "5.0").await?).await.is_err());
    Ok(())
}

async fn audit_marks(app: &App) -> Result<Vec<String>> {
    Ok(
        sqlx::query_scalar("SELECT actor FROM audit_log WHERE action='retention_test' ORDER BY id")
            .fetch_all(&app.db)
            .await?,
    )
}

async fn audit_rows_aged(app: &App, days: &[i32]) -> Result<()> {
    for age in days {
        sqlx::query(
            "INSERT INTO audit_log(team_id,actor,action,created_at)
             VALUES('T1',$1,'retention_test',now()-$2*interval '1 day')",
        )
        .bind(format!("{age}d"))
        .bind(age)
        .execute(&app.db)
        .await?;
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn audit_rows_expire_after_the_configured_period(db: PgPool) -> Result<()> {
    let mut app = active(db).await?;
    sqlx::query("DELETE FROM audit_log")
        .execute(&app.db)
        .await?;
    audit_rows_aged(&app, &[400, 181, 181, 179, 31, 10, 0]).await?;
    assert_eq!(app.config.audit_days, 180);
    cleanup(&app).await?;
    assert_eq!(audit_marks(&app).await?, ["179d", "31d", "10d", "0d"]);

    // An explicit zero keeps every row.
    Arc::get_mut(&mut app.config).unwrap().audit_days = 0;
    cleanup(&app).await?;
    assert_eq!(audit_marks(&app).await?.len(), 4);

    Arc::get_mut(&mut app.config).unwrap().audit_days = 30;
    cleanup(&app).await?;
    assert_eq!(audit_marks(&app).await?, ["10d", "0d"]);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn audit_expiry_is_batched_and_keeps_recent_rows(db: PgPool) -> Result<()> {
    let app = active(db).await?;
    async fn expire(app: &App, days: i32, batch: i32) -> Result<i64> {
        Ok(sqlx::query_scalar("SELECT hoot_expire_audit_log($1,$2)")
            .bind(days)
            .bind(batch)
            .fetch_one(&app.db)
            .await?)
    }
    sqlx::query("DELETE FROM audit_log")
        .execute(&app.db)
        .await?;
    audit_rows_aged(&app, &[200, 200, 200, 200, 200, 31, 29, 0]).await?;
    // Each pass removes at most its batch, oldest first.
    assert_eq!(expire(&app, 180, 2).await?, 2);
    assert_eq!(expire(&app, 180, 2).await?, 2);
    assert_eq!(expire(&app, 180, 0).await?, 1);
    assert_eq!(expire(&app, 180, 2).await?, 0);
    assert_eq!(audit_marks(&app).await?, ["31d", "29d", "0d"]);
    // No requested period reaches rows younger than 30 days.
    assert_eq!(expire(&app, 0, 100).await?, 1);
    assert_eq!(expire(&app, -5, 100).await?, 0);
    assert_eq!(audit_marks(&app).await?, ["29d", "0d"]);
    Ok(())
}
