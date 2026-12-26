//! What each channel spent, and the budgets an admin sets. Numbers only.
use super::*;

const QUESTION: std::ops::RangeInclusive<i64> = 1_000_000..=100_000_000;
const MONTH: std::ops::RangeInclusive<i64> = 1_000_000..=100_000_000_000;
const SECONDS: std::ops::RangeInclusive<i32> = 60..=1800;
const TURNS: std::ops::RangeInclusive<i32> = 1..=10_000;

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
    /// The channel's own budgets. Empty follows the workspace.
    question_budget: Option<i64>,
    month_budget: Option<i64>,
}

async fn view(app: &App) -> Result<Value, ApiError> {
    type Stored = (i64, Option<i64>, Option<i32>, Option<i32>, Option<i64>);
    let (revision, question, seconds, turns, month): Stored = sqlx::query_as(
        "SELECT budget_revision,question_micros,question_secs,question_turns,channel_month_micros
         FROM workspace WHERE team_id=$1 AND generation=$2",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .fetch_one(&app.db)
    .await?;
    let channels: Vec<Row> = sqlx::query_as(
        "WITH at AS (SELECT (now() AT TIME ZONE 'UTC')::date AS today,
                date_trunc('month',now() AT TIME ZONE 'UTC')::date AS month),
         spent AS (SELECT c.channel,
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
            b.question_micros AS question_budget, b.month_micros AS month_budget
         FROM spent
         FULL JOIN (SELECT channel,name FROM channel_settings
            WHERE team_id=$1 AND generation=$2) s USING (channel)
         LEFT JOIN (SELECT channel,question_micros,month_micros FROM channel_budgets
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
            "question_micros": question,
            "question_secs": seconds,
            "question_turns": turns,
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Workspace {
    revision: i64,
    question_micros: Option<i64>,
    question_secs: Option<i32>,
    question_turns: Option<i32>,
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
        .question_micros
        .is_some_and(|n| !QUESTION.contains(&n))
        || change.question_secs.is_some_and(|n| !SECONDS.contains(&n))
        || change.question_turns.is_some_and(|n| !TURNS.contains(&n))
        || change
            .channel_month_micros
            .is_some_and(|n| !MONTH.contains(&n))
    {
        return Err(ApiError::bad("This budget is outside the supported range."));
    }
    let saved = sqlx::query(
        "UPDATE workspace SET question_micros=$3,question_secs=$4,channel_month_micros=$5,
            question_turns=$7,budget_revision=budget_revision+1
         WHERE team_id=$1 AND generation=$2 AND budget_revision=$6",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(change.question_micros)
    .bind(change.question_secs)
    .bind(change.channel_month_micros)
    .bind(change.revision)
    .bind(change.question_turns)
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

/// Both values replace what the channel had. Empty follows the workspace, and
/// a monthly budget of 0 means no limit for this channel.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Channel {
    question_micros: Option<i64>,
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
        .question_micros
        .is_some_and(|n| !QUESTION.contains(&n))
        || change
            .month_micros
            .is_some_and(|n| n != 0 && !MONTH.contains(&n))
    {
        return Err(ApiError::bad("This budget is outside the supported range."));
    }
    let saved = sqlx::query(
        "INSERT INTO channel_budgets(team_id,generation,channel,question_micros,month_micros)
         SELECT team_id,generation,channel,$4,$5 FROM channel_settings
         WHERE team_id=$1 AND generation=$2 AND channel=$3
         ON CONFLICT (team_id,generation,channel) DO UPDATE
         SET question_micros=excluded.question_micros,month_micros=excluded.month_micros",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(&channel)
    .bind(change.question_micros)
    .bind(change.month_micros)
    .execute(&app.db)
    .await?;
    if saved.rows_affected() == 0 {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "Channel not found."));
    }
    view(&app).await.map(Json)
}
