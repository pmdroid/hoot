//! The per-channel "Quick checks" permission. It is off by default, a
//! dashboard admin turns it on, and every decision made under it is audited.
//! Nobody confirms a single check: the channel permission is the approval.
use super::*;

type Row = (bool, i64);

fn dto((enabled, revision): Row) -> Value {
    json!({
        "enabled": enabled,
        "revision": revision,
        // Where the jail cannot exist the tool is never offered, whatever is saved.
        "available": crate::plugins::jail_supported(),
    })
}

async fn read(
    pool: &sqlx::PgPool,
    team: &str,
    generation: i64,
    channel: &str,
) -> sqlx::Result<Option<Row>> {
    sqlx::query_as::<_, Row>(
        "SELECT quick_checks,quick_checks_revision FROM channel_settings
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
    Ok(dto(row.unwrap_or_default()))
}

/// Whether a run in this channel is offered the tool. Reads only; the audited
/// decision is made again at every call by [`allowed`].
pub(crate) async fn offered(app: &App, job: &Job) -> bool {
    matches!(
        read(&app.db, &job.team_id, job.generation, &job.channel).await,
        Ok(Some((true, _)))
    )
}

/// The live decision for one quick check, written to the audit log with the
/// run and its reason. Any failure to read or to record the decision denies.
pub(crate) async fn allowed(app: &App, job: &Job, ready: bool) -> bool {
    let on = offered(app, job).await;
    let run = (
        job.team_id.as_str(),
        job.actor.as_str(),
        job.id,
        job.scope_revision,
    );
    decide(&app.db, run, on, ready).await.unwrap_or(false)
}

/// Team, actor, run and the scope revision the run was admitted under.
type Run<'a> = (&'a str, &'a str, Uuid, i64);

async fn decide(
    pool: &sqlx::PgPool,
    (team, actor, run, scope): Run<'_>,
    on: bool,
    ready: bool,
) -> sqlx::Result<bool> {
    let allowed = on && ready;
    sqlx::query(
        "INSERT INTO audit_log(team_id,actor,action,run_id,scope_revision,operation,reason)
         VALUES ($1,$2,$3,$4,$5,'QuickCheck',$6)",
    )
    .bind(team)
    .bind(actor)
    .bind(if allowed {
        "access.allow"
    } else {
        "access.deny"
    })
    .bind(run)
    .bind(scope)
    .bind(match (on, ready) {
        (false, _) => "quick_checks_off",
        (true, false) => "jail_unavailable",
        (true, true) => "quick_checks_on",
    })
    .execute(pool)
    .await?;
    Ok(allowed)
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
            "Only a Hoot admin can manage quick checks.",
        ));
    }
    let Json(change) = body.map_err(|_| ApiError::bad("Invalid quick checks request."))?;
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
            "Quick checks changed. Reload and try again.",
        )
    })?;
    Ok(Json(dto(row)))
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
        "UPDATE channel_settings SET quick_checks=$4,quick_checks_revision=quick_checks_revision+1
         WHERE team_id=$1 AND generation=$2 AND channel=$3 AND quick_checks_revision=$5
         RETURNING quick_checks,quick_checks_revision,behavior_revision",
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
        "quick_checks_on"
    } else {
        "quick_checks_off"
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
            "channel.quick_checks.on"
        } else {
            "channel.quick_checks.off"
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Some(row))
}

#[cfg(test)]
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn quick_checks_are_off_until_an_admin_change_and_every_decision_is_audited(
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
    assert!(
        store(
            &pool,
            "T1",
            2,
            "C1",
            "U1",
            Change {
                revision: 1,
                enabled: false
            }
        )
        .await?
        .is_none()
    );
    assert!(store(&pool, "T1", 1, "C9", "U1", on()).await?.is_none());
    assert_eq!(read(&pool, "T1", 1, "C2").await?, Some((false, 0)));
    assert_eq!(
        store(
            &pool,
            "T1",
            1,
            "C1",
            "U2",
            Change {
                revision: 1,
                enabled: false
            }
        )
        .await?,
        Some((false, 2))
    );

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
                vec!["quick_checks_on".to_owned()]
            ),
            (
                "C1".to_owned(),
                "U2".to_owned(),
                vec!["quick_checks_off".to_owned()]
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
            ("U1".to_owned(), "channel.quick_checks.on".to_owned()),
            ("U2".to_owned(), "channel.quick_checks.off".to_owned()),
        ]
    );

    let id = Uuid::from_u128(9);
    let run = ("T1", "U3", id, 7);
    assert!(!decide(&pool, run, false, true).await?);
    assert!(!decide(&pool, run, true, false).await?);
    assert!(decide(&pool, run, true, true).await?);
    let decisions: Vec<(String, String, String, i64, Uuid)> = sqlx::query_as(
        "SELECT action,operation,reason,scope_revision,run_id FROM audit_log
         WHERE operation='QuickCheck' ORDER BY id",
    )
    .fetch_all(&pool)
    .await?;
    let row = |action: &str, reason: &str| {
        (
            action.to_owned(),
            "QuickCheck".to_owned(),
            reason.to_owned(),
            7,
            id,
        )
    };
    assert_eq!(
        decisions,
        [
            row("access.deny", "quick_checks_off"),
            row("access.deny", "jail_unavailable"),
            row("access.allow", "quick_checks_on"),
        ]
    );
    Ok(())
}
