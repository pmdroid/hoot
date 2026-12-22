//! Functions that run with the schema owner's rights are callable only by the
//! roles the installation guide grants them to.
use super::*;

const ROLLBACK: &str =
    include_str!("../../migrations/rollback/0090_definer_function_privileges.sql");

/// Owner-rights functions in the public schema that any role may call.
async fn open_to_every_role(db: &PgPool) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT p.oid::regprocedure::text FROM pg_proc p
         JOIN pg_namespace n ON n.oid=p.pronamespace
         WHERE n.nspname='public' AND p.prosecdef
           AND has_function_privilege('public',p.oid,'EXECUTE')
         ORDER BY 1",
    )
    .fetch_all(db)
    .await?)
}

const RESTRICTED_BY_0090: [&str; 4] = [
    "hoot_configured_mcp_origins(text,bigint)",
    "hoot_native_mcp_delivery_read(uuid,uuid)",
    "hoot_native_mcp_live_read(uuid,uuid,text,uuid,boolean)",
    "hoot_native_mcp_record_read(uuid,uuid,uuid)",
];

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn owner_rights_functions_are_not_open_to_every_role(db: PgPool) -> Result<()> {
    // Inventory the migrated schema, so a function added later is covered.
    assert_eq!(open_to_every_role(&db).await?, Vec::<String>::new());
    let definers: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_proc p JOIN pg_namespace n ON n.oid=p.pronamespace
         WHERE n.nspname='public' AND p.prosecdef",
    )
    .fetch_one(&db)
    .await?;
    assert!(definers >= 10, "{definers}");

    // The rollback returns exactly the four functions to the default and
    // corrects the migration ledger, so `hoot migrate` applies 0090 again.
    sqlx::raw_sql(ROLLBACK).execute(&db).await?;
    assert_eq!(open_to_every_role(&db).await?, RESTRICTED_BY_0090);
    let recorded: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM _sqlx_migrations WHERE version=90)")
            .fetch_one(&db)
            .await?;
    assert!(!recorded);
    crate::MIGRATIONS.run(&db).await?;
    assert_eq!(open_to_every_role(&db).await?, Vec::<String>::new());
    Ok(())
}

/// A database migrated with psql alone has no sqlx ledger; the rollback still runs.
#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn privilege_rollback_runs_without_a_migration_ledger(db: PgPool) -> Result<()> {
    for migration in crate::MIGRATIONS.iter() {
        sqlx::raw_sql(migration.sql.clone()).execute(&db).await?;
    }
    let ledger: Option<String> = sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations')::text")
        .fetch_one(&db)
        .await?;
    assert_eq!(ledger, None);
    assert_eq!(open_to_every_role(&db).await?, Vec::<String>::new());
    sqlx::raw_sql(ROLLBACK).execute(&db).await?;
    assert_eq!(open_to_every_role(&db).await?, RESTRICTED_BY_0090);
    Ok(())
}
