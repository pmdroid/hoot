//! The per-channel "Image generation" permission. It is off by default, a
//! dashboard admin turns it on, and every decision made under it is audited.
//! Nobody confirms a single image: the person's own request and the channel
//! permission are the approval. Each image is a paid request to the image
//! provider, so the price and daily caps in `crate::images` apply as well.
use super::*;

type Row = (bool, i64);

fn dto((enabled, revision): Row, available: bool) -> Value {
    json!({
        "enabled": enabled,
        "revision": revision,
        // Whether an admin picked an image model for the workspace. Without
        // one the tool is never offered, whatever is saved here.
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
        "SELECT image_generation,image_generation_revision FROM channel_settings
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
    Ok(dto(
        row.unwrap_or_default(),
        crate::images::model(app).await.is_some(),
    ))
}

/// Whether the channel's permission is on right now. Reads only.
pub(crate) async fn enabled(app: &App, job: &Job) -> bool {
    matches!(
        read(&app.db, &job.team_id, job.generation, &job.channel).await,
        Ok(Some((true, _)))
    )
}

/// One decision about a requested image, written to the audit log with the
/// run and a fixed reason, never the prompt. A decision that cannot be
/// recorded denies.
pub(crate) async fn record(app: &App, job: &Job, allow: bool, reason: &'static str) -> bool {
    let run = (
        job.team_id.as_str(),
        job.actor.as_str(),
        job.id,
        job.scope_revision,
    );
    decide(&app.db, run, allow, reason).await.unwrap_or(false)
}

/// Team, actor, run and the scope revision the run was admitted under.
type Run<'a> = (&'a str, &'a str, Uuid, i64);

async fn decide(
    pool: &sqlx::PgPool,
    (team, actor, run, scope): Run<'_>,
    on: bool,
    reason: &str,
) -> sqlx::Result<bool> {
    sqlx::query(
        "INSERT INTO audit_log(team_id,actor,action,run_id,scope_revision,operation,reason)
         VALUES ($1,$2,$3,$4,$5,'ImageGeneration',$6)",
    )
    .bind(team)
    .bind(actor)
    .bind(if on { "access.allow" } else { "access.deny" })
    .bind(run)
    .bind(scope)
    .bind(reason)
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
            "Only a Hoot admin can manage image generation.",
        ));
    }
    let Json(change) = body.map_err(|_| ApiError::bad("Invalid image generation request."))?;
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
            "Image generation changed. Reload and try again.",
        )
    })?;
    Ok(Json(dto(row, crate::images::model(&app).await.is_some())))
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
        "UPDATE channel_settings SET image_generation=$4,
           image_generation_revision=image_generation_revision+1
         WHERE team_id=$1 AND generation=$2 AND channel=$3 AND image_generation_revision=$5
         RETURNING image_generation,image_generation_revision,behavior_revision",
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
        "image_generation_on"
    } else {
        "image_generation_off"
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
            "channel.image_generation.on"
        } else {
            "channel.image_generation.off"
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Some(row))
}

#[cfg(test)]
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn image_generation_follows_the_channel_permission_and_every_decision_is_audited(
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
    // Image generation is off until an admin turns it on.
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
    // Mockups have their own switch and revision.
    let other: (bool, i64) =
        sqlx::query_as("SELECT mockups,mockups_revision FROM channel_settings WHERE channel='C1'")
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
                vec!["image_generation_on".to_owned()]
            ),
            (
                "C1".to_owned(),
                "U2".to_owned(),
                vec!["image_generation_off".to_owned()]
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
            ("U1".to_owned(), "channel.image_generation.on".to_owned()),
            ("U2".to_owned(), "channel.image_generation.off".to_owned()),
        ]
    );

    let id = Uuid::from_u128(9);
    let run = ("T1", "U3", id, 7);
    assert!(!decide(&pool, run, false, "images_off").await?);
    assert!(!decide(&pool, run, false, "over_daily_cap").await?);
    assert!(decide(&pool, run, true, "images_on").await?);
    let decisions: Vec<(String, String, i64, Uuid)> = sqlx::query_as(
        "SELECT action,reason,scope_revision,run_id FROM audit_log
         WHERE operation='ImageGeneration' ORDER BY id",
    )
    .fetch_all(&pool)
    .await?;
    assert_eq!(
        decisions,
        [
            ("access.deny".to_owned(), "images_off".to_owned(), 7, id),
            ("access.deny".to_owned(), "over_daily_cap".to_owned(), 7, id),
            ("access.allow".to_owned(), "images_on".to_owned(), 7, id),
        ]
    );
    Ok(())
}
