//! What a channel spends on the model, and what it may spend.
//!
//! Every paid request for a channel goes through [`chat`], which counts it
//! before it is sent and adds the price OpenRouter reports. A request that
//! never reports a price stays visible as unpriced. The rows hold a channel, a
//! day and numbers, never a person or any text.
use crate::{App, Job, diag::Class, limits::Limits};
use anyhow::Result;
use chrono::NaiveDate;
use serde_json::Value;
use std::time::Duration;

/// Less than this left in the month cannot pay for a useful answer.
const LEAST: u64 = 100_000;

pub(crate) const USED_UP: &str = "This channel has used its Hoot budget for this month. A Hoot admin can raise it in the dashboard under Settings, Costs.";

/// What one question in this channel may use now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Allowance {
    pub question: u64,
    pub duration: Duration,
    pub turns: Option<usize>,
    /// What is left of the monthly budget, if the channel has one.
    pub left: Option<u64>,
}

impl Allowance {
    pub(crate) fn used_up(self) -> bool {
        self.left.is_some_and(|left| left < LEAST)
    }

    pub(crate) fn apply(self, limits: &mut Limits) {
        limits.micros = self.question.min(self.left.unwrap_or(u64::MAX));
        limits.duration = self.duration;
        if let Some(turns) = self.turns {
            limits.attempts = turns + 1;
        }
    }
}

/// Months and days are UTC, like OpenRouter's own.
pub(crate) async fn allowance(app: &App, job: &Job) -> Result<Allowance> {
    type Stored = (Option<i64>, Option<i32>, Option<i32>, Option<i64>, i64);
    let (question, seconds, turns, month, spent): Stored = sqlx::query_as(
        "SELECT coalesce(b.question_micros,w.question_micros), w.question_secs, w.question_turns,
            nullif(coalesce(b.month_micros,w.channel_month_micros),0),
            (SELECT coalesce(sum(c.micros),0)::bigint FROM channel_costs c
             WHERE (c.team_id,c.generation,c.channel)=(w.team_id,w.generation,$3)
               AND c.day >= date_trunc('month',now() AT TIME ZONE 'UTC')::date)
         FROM workspace w LEFT JOIN channel_budgets b
           ON (b.team_id,b.generation,b.channel)=(w.team_id,w.generation,$3)
         WHERE w.team_id=$1 AND w.generation=$2",
    )
    .bind(&job.team_id)
    .bind(job.generation)
    .bind(&job.channel)
    .fetch_one(&app.db)
    .await?;
    Ok(Allowance {
        question: question.map_or(u64::MAX, i64::unsigned_abs),
        duration: seconds.map_or(crate::limits::LONGEST, |s| {
            Duration::from_secs(u64::from(s.unsigned_abs()))
        }),
        turns: turns.map(|t| t.unsigned_abs() as usize),
        left: month.map(|month| u64::try_from(month - spent).unwrap_or(0)),
    })
}

/// Count a question once, on its first attempt.
pub(crate) async fn question(app: &App, job: &Job) {
    if job.attempts > 1 {
        return;
    }
    let saved = sqlx::query(
        "INSERT INTO channel_costs(team_id,generation,channel,day,questions)
         VALUES ($1,$2,$3,(now() AT TIME ZONE 'UTC')::date,1)
         ON CONFLICT (team_id,generation,channel,day)
         DO UPDATE SET questions=channel_costs.questions+1",
    )
    .bind(&job.team_id)
    .bind(job.generation)
    .bind(&job.channel)
    .execute(&app.db)
    .await;
    if saved.is_err() {
        unsettled();
    }
}

fn unsettled() {
    tracing::warn!(
        event = "channel.cost",
        outcome = "unsettled",
        "channel cost not recorded"
    );
}

/// The channel a paid request is counted for.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Channel<'a> {
    pub team_id: &'a str,
    pub generation: i64,
    pub channel: &'a str,
}

impl<'a> Channel<'a> {
    fn of(job: &'a Job) -> Self {
        Self {
            team_id: &job.team_id,
            generation: job.generation,
            channel: &job.channel,
        }
    }
}

/// Count a request before it is sent. It is unpriced until [`settle`] runs, so
/// a request that is cut off or never answered stays visible.
async fn start(app: &App, job: Channel<'_>) -> Result<NaiveDate> {
    Ok(sqlx::query_scalar(
        "INSERT INTO channel_costs(team_id,generation,channel,day,requests,unpriced)
         VALUES ($1,$2,$3,(now() AT TIME ZONE 'UTC')::date,1,1)
         ON CONFLICT (team_id,generation,channel,day)
         DO UPDATE SET requests=channel_costs.requests+1,unpriced=channel_costs.unpriced+1
         RETURNING day",
    )
    .bind(job.team_id)
    .bind(job.generation)
    .bind(job.channel)
    .fetch_one(&app.db)
    .await?)
}

#[derive(Default)]
struct Bill {
    input: u64,
    output: u64,
    micros: u64,
    exact: bool,
}

/// The reported price, or the most the request's own price ceiling allows.
fn bill(request: &Value, reply: &Value) -> Bill {
    let usage = &reply["usage"];
    let input = usage["prompt_tokens"].as_u64().unwrap_or_default();
    let output = usage["completion_tokens"].as_u64().unwrap_or_default();
    let reported = usage["cost"]
        .as_f64()
        .filter(|cost| cost.is_finite() && *cost >= 0.0);
    let ceiling = |kind: &str| {
        request["provider"]["max_price"][kind]
            .as_str()
            .and_then(|price| price.parse::<f64>().ok())
            .unwrap_or_default()
    };
    // Dollars per million tokens are micro-dollars per token.
    let micros = reported.map_or_else(
        || input as f64 * ceiling("prompt") + output as f64 * ceiling("completion"),
        |cost| cost * 1_000_000.0,
    );
    Bill {
        input,
        output,
        micros: micros.ceil() as u64,
        exact: reported.is_some(),
    }
}

async fn settle(app: &App, job: Channel<'_>, day: NaiveDate, bill: Bill) {
    let number = |n: u64| i64::try_from(n).unwrap_or(i64::MAX / 1_000_000);
    let saved = sqlx::query(
        "UPDATE channel_costs SET input_tokens=input_tokens+$5,output_tokens=output_tokens+$6,
            micros=micros+$7,unpriced=unpriced-$8
         WHERE team_id=$1 AND generation=$2 AND channel=$3 AND day=$4",
    )
    .bind(job.team_id)
    .bind(job.generation)
    .bind(job.channel)
    .bind(day)
    .bind(number(bill.input))
    .bind(number(bill.output))
    .bind(number(bill.micros))
    .bind(i64::from(bill.exact))
    .execute(&app.db)
    .await;
    if saved.is_err() {
        unsettled();
    }
}

/// One paid model request for this job's channel.
pub(crate) async fn chat(app: &App, job: &Job, key: &str, request: &Value) -> Result<Value> {
    chat_for(app, Channel::of(job), key, request).await
}

/// One paid model request for `job`'s channel that no chat run makes, such
/// as a background Implementer job's. Counted like a chat turn's request.
pub(crate) async fn chat_for(
    app: &App,
    job: Channel<'_>,
    key: &str,
    request: &Value,
) -> Result<Value> {
    metered(app, job, request, app.providers.chat(key, request)).await
}

pub(crate) async fn embed(app: &App, job: &Job, key: &str, request: &Value) -> Result<Value> {
    metered(
        app,
        Channel::of(job),
        request,
        app.providers.embed(key, request),
    )
    .await
}

async fn metered(
    app: &App,
    job: Channel<'_>,
    request: &Value,
    send: impl Future<Output = Result<Value>>,
) -> Result<Value> {
    let day = start(app, job).await?;
    let reply = send.await;
    match &reply {
        Ok(data) => settle(app, job, day, bill(request, data)).await,
        // The provider may still bill a request that only timed out here.
        Err(e) if crate::diag::classify(e).0 != Class::Timeout => {
            let free = Bill {
                exact: true,
                ..Bill::default()
            };
            settle(app, job, day, free).await;
        }
        Err(_) => (),
    }
    reply
}

/// The price of a generated image, counted with the channel's model costs.
pub(crate) async fn image(app: &App, job: &Job, micros: Option<u64>) {
    let job = Channel::of(job);
    let Ok(day) = start(app, job).await else {
        return unsettled();
    };
    if let Some(micros) = micros {
        let bill = Bill {
            micros,
            exact: true,
            ..Bill::default()
        };
        settle(app, job, day, bill).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_missing_price_uses_the_ceiling_sent_with_the_request() {
        let request = json!({"provider":{"max_price":{"prompt":"2","completion":"10"}}});
        let mut reply = json!({"usage":{"prompt_tokens":1000,"completion_tokens":100}});
        let guess = bill(&request, &reply);
        assert_eq!((guess.micros, guess.exact), (3000, false));
        reply["usage"]["cost"] = json!(0.0012);
        let exact = bill(&request, &reply);
        assert_eq!((exact.micros, exact.exact), (1200, true));
        assert_eq!((exact.input, exact.output), (1000, 100));
    }

    #[test]
    fn the_smaller_of_both_budgets_wins() {
        let mut limits = crate::limits::Policy::default().run();
        let mut own = Allowance {
            question: 5_000_000,
            duration: Duration::from_secs(300),
            turns: Some(7),
            left: None,
        };
        own.apply(&mut limits);
        assert_eq!((limits.micros, limits.duration.as_secs()), (5_000_000, 300));
        assert_eq!(limits.attempts, 8);
        assert!(!own.used_up());
        own.left = Some(700_000);
        own.apply(&mut limits);
        assert_eq!(limits.micros, 700_000);
        own.left = Some(99_999);
        assert!(own.used_up());
    }
}
