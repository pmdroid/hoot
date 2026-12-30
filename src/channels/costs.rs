//! What each channel spent, and the budgets an admin sets. Numbers only.
use super::*;

const MONTH: std::ops::RangeInclusive<i64> = 1_000_000..=100_000_000_000;
async fn admin(app: &App, headers: &HeaderMap, write: bool) -> Result<(), ApiError> {
    if !member(app, headers, write).await?.1 {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Only a Hoot admin can manage costs.",
        ));
    }
    Ok(())
}

#[derive(FromRow, serde::Serialize)]
struct Row {
    channel: String,
    name: Option<String>,
    month_micros: i64,
    last_month_micros: i64,
    today_micros: i64,
    questions: i64,
    unpriced: i64,
    reserved_micros: i64,
    overage: bool,
    month_budget: Option<i64>,
}

async fn view(app: &App) -> Result<Value, ApiError> {
    let (revision, month): (i64, Option<i64>) = sqlx::query_as(
        "SELECT budget_revision,channel_month_micros
         FROM workspace WHERE team_id=$1 AND generation=$2",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_one(&app.db)
    .await?;
    let channels: Vec<Row> = sqlx::query_as(
        "WITH at AS (SELECT (now() AT TIME ZONE 'UTC')::date AS today,
                date_trunc('month',now() AT TIME ZONE 'UTC')::date AS month),
         held AS (SELECT h.channel,sum(h.micros)::bigint AS remaining
            FROM channel_cost_holds h, at WHERE h.team_id=$1 AND h.generation=$2
              AND h.day>=at.month GROUP BY h.channel),
         spent AS (SELECT c.channel, bool_or(c.overage AND c.day>=at.month) AS overage,
                coalesce(sum(c.micros) FILTER (WHERE c.day>=at.month),0)::bigint AS month_micros,
                coalesce(sum(c.micros) FILTER (WHERE c.day<at.month),0)::bigint AS last_month_micros,
                coalesce(sum(c.micros) FILTER (WHERE c.day=at.today),0)::bigint AS today_micros,
                coalesce(sum(c.questions) FILTER (WHERE c.day>=at.month),0)::bigint AS questions,
                coalesce(sum(c.unpriced) FILTER (WHERE c.day>=at.month),0)::bigint AS unpriced
            FROM channel_costs c, at WHERE c.team_id=$1 AND c.generation=$2
              AND c.day>=(at.month - interval '1 month')::date GROUP BY c.channel)
         SELECT channel, s.name, coalesce(spent.month_micros,0) AS month_micros,
            coalesce(spent.last_month_micros,0) AS last_month_micros,
            coalesce(spent.today_micros,0) AS today_micros,
            coalesce(spent.questions,0) AS questions, coalesce(spent.unpriced,0) AS unpriced,
            coalesce(held.remaining,0) AS reserved_micros, coalesce(spent.overage,false) AS overage,
            b.month_micros AS month_budget
         FROM spent
         FULL JOIN (SELECT channel,name FROM channel_settings
            WHERE team_id=$1 AND generation=$2) s USING (channel)
         LEFT JOIN held USING (channel)
         LEFT JOIN (SELECT channel,month_micros FROM channel_budgets
            WHERE team_id=$1 AND generation=$2) b USING (channel)
         ORDER BY 3 DESC, 4 DESC, s.name NULLS LAST, channel",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_all(&app.db)
    .await?;
    Ok(json!({
        "month": Utc::now().format("%Y-%m").to_string(),
        "budget": {
            "revision": revision,
            "channel_month_micros": month,
        },
        "channels": channels,
    }))
}

pub(super) async fn overview(
    State(app): State<App>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    admin(&app, &headers, false).await?;
    view(&app).await.map(Json)
}

/// Two 30-day UTC windows of costs and run metrics, with a 24-hour fallback.
/// Never return participant keys, messages or thread references.
pub(super) async fn usage(
    State(app): State<App>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    admin(&app, &headers, false).await?;
    #[derive(FromRow, serde::Serialize)]
    struct Daily {
        channel: String,
        day: chrono::NaiveDate,
        questions: i64,
        requests: i64,
        micros: i64,
        unpriced: i64,
    }
    let today = Utc::now().date_naive();
    let days: Vec<Daily> = sqlx::query_as(
        "SELECT channel,day,questions,requests,micros,unpriced
         FROM channel_costs WHERE team_id=$1 AND generation=$2
         AND day BETWEEN ($3::date - 59) AND $3
         AND (questions>0 OR requests>0 OR micros>0)
         ORDER BY day DESC, channel",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(today)
    .fetch_all(&app.db)
    .await?;
    // Queue records expire after 24 hours. Count each person once across all
    // channels without retaining any new identifiers or extending that window.
    let activity: Value = sqlx::query_scalar(
        "WITH recent AS (
            SELECT r.channel, r.actor, r.received_at,
                   floor(extract(epoch FROM now() - r.received_at) / 3600)::int AS age
              FROM queue_runs r
              JOIN channel_settings c USING(team_id, generation, channel, scope_revision)
             WHERE r.team_id=$1 AND r.generation=$2 AND r.expires_at > now()
               AND r.received_at > now() - interval '24 hours' AND r.received_at <= now()
               AND r.admitted AND NOT r.scheduled AND r.actor NOT LIKE 'B%'
               AND r.edit_of IS NULL AND r.watch_parent IS NULL AND r.ts NOT LIKE 'button:%'
         ), hourly AS (
            SELECT age, count(DISTINCT actor) AS users FROM recent GROUP BY age
         ), latest AS (
            SELECT channel, max(received_at) AS last_at, count(DISTINCT actor) AS users FROM recent GROUP BY channel
         )
         SELECT jsonb_build_object(
            'users', (SELECT count(DISTINCT actor) FROM recent),
            'hourly', (SELECT jsonb_agg(coalesce(users,0) ORDER BY age)
                         FROM generate_series(0,23) AS hours(age) LEFT JOIN hourly USING(age)),
            'last', coalesce((SELECT jsonb_object_agg(channel, last_at) FROM latest), '{}'::jsonb),
            'by_channel', coalesce((SELECT jsonb_object_agg(channel, users) FROM latest), '{}'::jsonb),
            'as_of', now()
         )",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_one(&app.db)
    .await?;
    let insights: Value = sqlx::query_scalar(include_str!("insights.sql"))
        .bind(&app.config.team_id)
        .bind(app.config.generation)
        .bind(today)
        .fetch_one(&app.db)
        .await?;
    Ok(Json(
        json!({"today": today, "days": days, "activity": activity,"insights":insights}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Workspace {
    revision: i64,
    channel_month_micros: Option<i64>,
}

pub(super) async fn save_workspace(
    State(app): State<App>,
    headers: HeaderMap,
    body: Result<Json<Workspace>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    admin(&app, &headers, true).await?;
    let Json(change) = body.map_err(|_| ApiError::bad("Invalid budget."))?;
    if change
        .channel_month_micros
        .is_some_and(|n| !MONTH.contains(&n))
    {
        return Err(ApiError::bad("This budget is outside the supported range."));
    }
    let saved = sqlx::query(
        "UPDATE workspace SET channel_month_micros=$3,budget_revision=budget_revision+1
         WHERE team_id=$1 AND generation=$2 AND budget_revision=$4",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(change.channel_month_micros)
    .bind(change.revision)
    .execute(&app.db)
    .await?;
    if saved.rows_affected() == 0 {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "The budget changed. Reload and try again.",
        ));
    }
    view(&app).await.map(Json)
}

/// Empty follows the workspace, and
/// a monthly budget of 0 means no limit for this channel.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Channel {
    month_micros: Option<i64>,
}

pub(super) async fn save_channel(
    State(app): State<App>,
    headers: HeaderMap,
    Path(channel): Path<String>,
    body: Result<Json<Channel>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    admin(&app, &headers, true).await?;
    let Json(change) = body.map_err(|_| ApiError::bad("Invalid budget."))?;
    if change
        .month_micros
        .is_some_and(|n| n != 0 && !MONTH.contains(&n))
    {
        return Err(ApiError::bad("This budget is outside the supported range."));
    }
    let saved = sqlx::query(
        "INSERT INTO channel_budgets(team_id,generation,channel,month_micros)
         SELECT team_id,generation,channel,$4 FROM channel_settings
         WHERE team_id=$1 AND generation=$2 AND channel=$3 FOR NO KEY UPDATE
         ON CONFLICT (team_id,generation,channel) DO UPDATE
         SET month_micros=excluded.month_micros",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(&channel)
    .bind(change.month_micros)
    .execute(&app.db)
    .await?;
    if saved.rows_affected() == 0 {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "Channel not found."));
    }
    view(&app).await.map(Json)
}
