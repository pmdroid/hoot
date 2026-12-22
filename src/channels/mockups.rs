//! The per-channel "Mockups" permission. A dashboard admin turns it on or
//! off, and every decision made under it is audited. Nobody confirms a single
//! mockup: the person's own request and the channel permission are the
//! approval.
use super::*;

type Row = (bool, i64);

fn dto((enabled, revision): Row, available: bool) -> Value {
    json!({
        "enabled": enabled,
        "revision": revision,
        // Whether this host passed the renderer's sandbox test. Where it has
        // not, a request gets the text fallback whatever is saved here.
        "available": available,
    })
}

async fn read(
    pool: &sqlx::PgPool,
    team: &str,
    generation: i64,
    channel: &str,
) -> sqlx::Result<Option<Row>> {
    sqlx::query_as::<_, Row>(
        "SELECT mockups,mockups_revision FROM channel_settings
         WHERE team_id=$1 AND generation=$2 AND channel=$3",
    )
    .bind(team)
    .bind(generation)
    .bind(channel)
    .fetch_optional(pool)
    .await
}

/// The permission as the channel's Tools & access tab shows it.
pub(super) async fn state(app: &App, channel: &str) -> Result<Value, ApiError> {
    let row = read(&app.db, &app.config.team_id, app.config.generation, channel).await?;
    Ok(dto(row.unwrap_or_default(), app.renderer.available()))
}

/// The live decision for one requested mockup, written to the audit log with
/// the run and its reason. Any failure to read or to record the decision
/// denies.
pub(crate) async fn allowed(app: &App, job: &Job) -> bool {
    let on = matches!(
        read(&app.db, &job.team_id, job.generation, &job.channel).await,
        Ok(Some((true, _)))
    );
    let run = (
        job.team_id.as_str(),
        job.actor.as_str(),
        job.id,
        job.scope_revision,
    );
    decide(&app.db, run, on).await.unwrap_or(false)
}

/// Team, actor, run and the scope revision the run was admitted under.
type Run<'a> = (&'a str, &'a str, Uuid, i64);

async fn decide(
    pool: &sqlx::PgPool,
    (team, actor, run, scope): Run<'_>,
    on: bool,
) -> sqlx::Result<bool> {
    sqlx::query(
        "INSERT INTO audit_log(team_id,actor,action,run_id,scope_revision,operation,reason)
         VALUES ($1,$2,$3,$4,$5,'Mockup',$6)",
    )
    .bind(team)
    .bind(actor)
    .bind(if on { "access.allow" } else { "access.deny" })
    .bind(run)
    .bind(scope)
    .bind(if on { "mockups_on" } else { "mockups_off" })
    .execute(pool)
    .await?;
    Ok(on)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    revision: i64,
    enabled: bool,
}

pub(super) async fn save(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<Change>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let (actor, admin) = member(&app, &headers, true).await?;
    if !admin {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Only a Hoot admin can manage mockups.",
        ));
    }
    let Json(change) = body.map_err(|_| ApiError::bad("Invalid mockups request."))?;
    load_channel(&app, &id).await?.ok_or_else(forbidden)?;
    let row = store(
        &app.db,
        &app.config.team_id,
        app.config.generation,
        &id,
        &actor,
        change,
    )
    .await?
    .ok_or_else(|| {
        ApiError::new(
            StatusCode::CONFLICT,
            "Mockups changed. Reload and try again.",
        )
    })?;
    Ok(Json(dto(row, app.renderer.available())))
}

/// One optimistic change. The audit rows commit with it or not at all.
async fn store(
    pool: &sqlx::PgPool,
    team: &str,
    generation: i64,
    channel: &str,
    actor: &str,
    change: Change,
) -> sqlx::Result<Option<Row>> {
    let mut tx = pool.begin().await?;
    let Some((row, behavior)) = sqlx::query_as::<_, (bool, i64, i64)>(
        "UPDATE channel_settings SET mockups=$4,mockups_revision=mockups_revision+1
         WHERE team_id=$1 AND generation=$2 AND channel=$3 AND mockups_revision=$5
         RETURNING mockups,mockups_revision,behavior_revision",
    )
    .bind(team)
    .bind(generation)
    .bind(channel)
    .bind(change.enabled)
    .bind(change.revision)
    .fetch_optional(&mut *tx)
    .await?
    .map(|(enabled, revision, behavior)| ((enabled, revision), behavior)) else {
        return Ok(None);
    };
    let field = if change.enabled {
        "mockups_on"
    } else {
        "mockups_off"
    };
    sqlx::query(
        "INSERT INTO channel_behavior_audit(team_id,generation,channel,actor,revision,changed_fields)
         VALUES($1,$2,$3,$4,$5,$6)",
    )
    .bind(team)
    .bind(generation)
    .bind(channel)
    .bind(actor)
    .bind(behavior)
    .bind(vec![field])
    .execute(&mut *tx)
    .await?;
    audit(
        &mut tx,
        team,
        actor,
        if change.enabled {
            "channel.mockups.on"
        } else {
            "channel.mockups.off"
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Some(row))
}

#[cfg(test)]
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn mockups_follow_the_channel_permission_and_every_decision_is_audited(
    pool: sqlx::PgPool,
) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO workspace(team_id,generation) VALUES ('T1',1)")
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode)
         VALUES ('T1',1,'C1','one',true,1,'mentions'),('T1',1,'C2','two',true,2,'mentions')",
    )
    .execute(&pool)
    .await?;
    // A channel added after the migration starts with mockups off.
    assert_eq!(read(&pool, "T1", 1, "C1").await?, Some((false, 0)));
    assert_eq!(read(&pool, "T1", 1, "C9").await?, None);

    let on = || Change {
        revision: 0,
        enabled: true,
    };
    let (a, b) = tokio::join!(
        store(&pool, "T1", 1, "C1", "U1", on()),
        store(&pool, "T1", 1, "C1", "U1", on())
    );
    assert!(matches!(
        (a?, b?),
        (Some((true, 1)), None) | (None, Some((true, 1)))
    ));
    // A stale revision, another generation and an unknown channel change nothing.
    assert!(store(&pool, "T1", 1, "C1", "U1", on()).await?.is_none());
    let off = || Change {
        revision: 1,
        enabled: false,
    };
    assert!(store(&pool, "T1", 2, "C1", "U1", off()).await?.is_none());
    assert!(store(&pool, "T1", 1, "C9", "U1", on()).await?.is_none());
    assert_eq!(read(&pool, "T1", 1, "C2").await?, Some((false, 0)));
    assert_eq!(
        store(&pool, "T1", 1, "C1", "U2", off()).await?,
        Some((false, 2))
    );
    // Quick checks have their own switch and revision.
    let other: (bool, i64) = sqlx::query_as(
        "SELECT quick_checks,quick_checks_revision FROM channel_settings WHERE channel='C1'",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(other, (false, 0));

    let changes: Vec<(String, String, Vec<String>)> = sqlx::query_as(
        "SELECT channel,actor,changed_fields FROM channel_behavior_audit ORDER BY id",
    )
    .fetch_all(&pool)
    .await?;
    assert_eq!(
        changes,
        [
            (
                "C1".to_owned(),
                "U1".to_owned(),
                vec!["mockups_on".to_owned()]
            ),
            (
                "C1".to_owned(),
                "U2".to_owned(),
                vec!["mockups_off".to_owned()]
            ),
        ]
    );
    let actions: Vec<(String, String)> =
        sqlx::query_as("SELECT actor,action FROM audit_log ORDER BY id")
            .fetch_all(&pool)
            .await?;
    assert_eq!(
        actions,
        [
            ("U1".to_owned(), "channel.mockups.on".to_owned()),
            ("U2".to_owned(), "channel.mockups.off".to_owned()),
        ]
    );

    let id = Uuid::from_u128(9);
    let run = ("T1", "U3", id, 7);
    assert!(!decide(&pool, run, false).await?);
    assert!(decide(&pool, run, true).await?);
    let decisions: Vec<(String, String, i64, Uuid)> = sqlx::query_as(
        "SELECT action,reason,scope_revision,run_id FROM audit_log
         WHERE operation='Mockup' ORDER BY id",
    )
    .fetch_all(&pool)
    .await?;
    assert_eq!(
        decisions,
        [
            ("access.deny".to_owned(), "mockups_off".to_owned(), 7, id),
            ("access.allow".to_owned(), "mockups_on".to_owned(), 7, id),
        ]
    );
    Ok(())
}

/// Channels that existed before the permission keep their mockups.
#[cfg(test)]
#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn channels_from_before_the_permission_keep_mockups(
    pool: sqlx::PgPool,
) -> anyhow::Result<()> {
    let migrations = sqlx::migrate!("./migrations");
    let apply = |before: bool| {
        let (pool, migrations) = (pool.clone(), &migrations);
        async move {
            for migration in migrations.iter().filter(|m| (m.version < 87) == before) {
                sqlx::raw_sql(migration.sql.clone()).execute(&pool).await?;
            }
            anyhow::Ok(())
        }
    };
    let add = |channel: &'static str, revision: i64| {
        sqlx::query(
            "INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode)
             VALUES ('T1',1,$1,$1,true,$2,'mentions')",
        )
        .bind(channel)
        .bind(revision)
        .execute(&pool)
    };
    apply(true).await?;
    sqlx::query("INSERT INTO workspace(team_id,generation) VALUES ('T1',1)")
        .execute(&pool)
        .await?;
    add("OLD", 1).await?;
    apply(false).await?;
    add("NEW", 2).await?;
    assert_eq!(read(&pool, "T1", 1, "OLD").await?, Some((true, 0)));
    assert_eq!(read(&pool, "T1", 1, "NEW").await?, Some((false, 0)));
    Ok(())
}
