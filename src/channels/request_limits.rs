use super::*;

type Row = (Option<i32>, Option<i32>, i64);

fn dto(app: &App, (cost, timeout, revision): Row) -> Value {
    let (max_cost, max_timeout) = app.config.limits.request_ceilings();
    json!({
        "cost_micros": cost,
        "timeout_secs": timeout,
        "revision": revision,
        "max_cost_micros": max_cost,
        "max_timeout_secs": max_timeout,
        "effective_cost_micros": cost.unwrap_or(max_cost).min(max_cost),
        "effective_timeout_secs": timeout.unwrap_or(max_timeout).min(max_timeout)
    })
}

pub(super) async fn get_limits(
    State(app): State<App>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_admin(&app, &headers, false).await?;
    let row = sqlx::query_as::<_, Row>(
        "SELECT request_cost_micros,request_timeout_secs,request_limits_revision
         FROM workspace WHERE team_id=$1 AND generation=$2",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_one(&app.db)
    .await?;
    Ok(Json(dto(&app, row)))
}

async fn require_admin(app: &App, headers: &HeaderMap, write: bool) -> Result<(), ApiError> {
    if !member(app, headers, write).await?.1 {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Only a Hoot admin can manage request limits.",
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    revision: i64,
    cost_micros: Option<i32>,
    timeout_secs: Option<i32>,
}

pub(super) async fn save_limits(
    State(app): State<App>,
    headers: HeaderMap,
    body: Result<Json<Change>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    require_admin(&app, &headers, true).await?;
    let Json(change) = body.map_err(|_| ApiError::bad("Invalid request limits."))?;
    let (max_cost, max_timeout) = app.config.limits.request_ceilings();
    if change
        .cost_micros
        .is_some_and(|n| !(100_000..=max_cost).contains(&n))
        || change
            .timeout_secs
            .is_some_and(|n| !(5..=max_timeout).contains(&n))
    {
        return Err(ApiError::bad(
            "Request limits must be within the server limits.",
        ));
    }
    let row = store(&app.db, &app.config.team_id, app.config.generation, change)
        .await?
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::CONFLICT,
                "Request limits changed. Reload and try again.",
            )
        })?;
    Ok(Json(dto(&app, row)))
}

async fn store(
    pool: &sqlx::PgPool,
    team: &str,
    generation: i64,
    change: Change,
) -> sqlx::Result<Option<Row>> {
    sqlx::query_as::<_, Row>(
        "UPDATE workspace SET request_cost_micros=$3,request_timeout_secs=$4,
            request_limits_revision=request_limits_revision+1
         WHERE team_id=$1 AND generation=$2 AND request_limits_revision=$5
         RETURNING request_cost_micros,request_timeout_secs,request_limits_revision",
    )
    .bind(team)
    .bind(generation)
    .bind(change.cost_micros)
    .bind(change.timeout_secs)
    .bind(change.revision)
    .fetch_optional(pool)
    .await
}

#[cfg(test)]
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn request_limits_persist_once_and_fence_stale_workspace(
    pool: sqlx::PgPool,
) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO workspace(team_id,generation) VALUES ('T1',1),('T2',1)")
        .execute(&pool)
        .await?;
    let set = || Change {
        revision: 0,
        cost_micros: Some(200_000),
        timeout_secs: Some(6),
    };
    let (a, b) = tokio::join!(store(&pool, "T1", 1, set()), store(&pool, "T1", 1, set()));
    let expected = Some((Some(200_000), Some(6), 1));
    assert!(matches!((a?, b?), (x, None) | (None, x) if x == expected));
    assert!(store(&pool, "T1", 2, set()).await?.is_none());
    let unchanged: Row = sqlx::query_as(
        "SELECT request_cost_micros,request_timeout_secs,request_limits_revision
         FROM workspace WHERE team_id='T2'",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(unchanged, (None, None, 0));
    assert_eq!(
        store(
            &pool,
            "T1",
            1,
            Change {
                revision: 1,
                cost_micros: None,
                timeout_secs: None
            }
        )
        .await?,
        Some((None, None, 2))
    );
    Ok(())
}
