//! Reserve a channel's money before every dispatch. The daily totals and
//! outstanding dispatches hold no user, prompt or provider response.
use crate::{App, Job, diag::Class, providers::openrouter};
use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;
use serde_json::Value;
use uuid::Uuid;

pub(crate) const USED_UP: &str = "This channel has used its Hoot budget for this month. A Hoot admin can check reservations or raise it in the dashboard under Settings, Costs.";
pub(crate) const INSUFFICIENT: &str = "This request won't fit in the channel's remaining monthly Hoot budget. A Hoot admin can check Settings, Costs.";

#[derive(Debug)]
pub(crate) struct Insufficient;
impl std::fmt::Display for Insufficient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(INSUFFICIENT)
    }
}
impl std::error::Error for Insufficient {}

/// This snapshot is advisory. Only reserve() authorizes payment.
pub(crate) async fn remaining(app: &App, job: &Job) -> Result<Option<u64>> {
    remaining_for(app, Channel::of(job)).await
}

pub(crate) async fn remaining_for(app: &App, channel: Channel<'_>) -> Result<Option<u64>> {
    let mut db = app.db.acquire().await?;
    Ok(balance(&mut db, channel).await?.1)
}

// Read both totals in the same statement snapshot. Settlement can move
// money between them concurrently. Zero is an explicit unlimited override.
async fn balance(
    db: &mut sqlx::PgConnection,
    job: Channel<'_>,
) -> Result<(NaiveDate, Option<u64>)> {
    let (day, left): (NaiveDate, Option<i64>) = sqlx::query_as(
        "WITH at AS (SELECT (statement_timestamp() AT TIME ZONE 'UTC')::date AS day),
         period AS (SELECT day, date_trunc('month',day)::date AS start FROM at),
         paid AS (SELECT coalesce(sum(c.micros),0) AS spent, bool_or(c.overage) AS overage
           FROM channel_costs c, period p WHERE (c.team_id,c.generation,c.channel)=($1,$2,$3)
             AND c.day BETWEEN p.start AND p.day),
         held AS (SELECT coalesce(sum(h.micros),0) AS pending FROM channel_cost_holds h, period p
           WHERE (h.team_id,h.generation,h.channel)=($1,$2,$3) AND h.day BETWEEN p.start AND p.day)
         SELECT p.day, CASE WHEN coalesce(b.month_micros,w.channel_month_micros,0)=0 THEN NULL
            WHEN paid.overage THEN 0 ELSE greatest(0,coalesce(b.month_micros,w.channel_month_micros)
              - paid.spent - held.pending)::bigint END
         FROM workspace w CROSS JOIN period p CROSS JOIN paid CROSS JOIN held
         LEFT JOIN channel_budgets b ON (b.team_id,b.generation,b.channel)=(w.team_id,w.generation,$3)
         WHERE w.team_id=$1 AND w.generation=$2")
        .bind(job.team_id).bind(job.generation).bind(job.channel).fetch_one(db).await?;
    Ok((day, left.map(i64::unsigned_abs)))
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

/// Prices in nano-USD per token. OpenRouter's max_price is in USD per
/// million tokens, written by routing() or route_prices() with <=3 decimals.
struct Quote {
    input_nanos: u64,
    output_rate: u64,
    output: u64,
}

fn rate(price: &Value) -> Option<u64> {
    let raw = price.as_str()?;
    let (whole, fraction) = raw.split_once('.').unwrap_or((raw, ""));
    if fraction.len() > 3 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    whole
        .parse::<u64>()
        .ok()?
        .checked_mul(1000)?
        .checked_add(format!("{fraction:0<3}").parse().ok()?)
}

impl Quote {
    fn model(request: &Value, embed: bool) -> Result<Self> {
        let prices = &request["provider"]["max_price"];
        ensure!(prices["request"] == "0", "unbounded request fee");
        let input = openrouter::input_bound(request);
        let prompt = rate(&prices["prompt"]).context("missing prompt ceiling")?;
        let (output_rate, output) = if embed {
            (0, 0)
        } else {
            (
                rate(&prices["completion"]).context("missing completion ceiling")?,
                request["max_tokens"]
                    .as_u64()
                    .context("missing output limit")?,
            )
        };
        Ok(Self {
            input_nanos: input.saturating_mul(prompt),
            output_rate,
            output,
        })
    }

    // Allow cheap calls and shorter completions all the way to the balance.
    fn fit(&self, left: Option<u64>) -> Result<(i64, u64)> {
        let mut output = self.output;
        if let Some(left) = left {
            let nanos = left.saturating_mul(1000);
            ensure!(left > 0 && nanos >= self.input_nanos, Insufficient);
            if let Some(affordable) = (nanos - self.input_nanos).checked_div(self.output_rate) {
                output = output.min(affordable);
                ensure!(output > 0, Insufficient);
            }
        }
        let micros = self
            .input_nanos
            .saturating_add(output.saturating_mul(self.output_rate))
            .div_ceil(1000);
        Ok((micros.try_into()?, output))
    }
}

struct Hold {
    id: Uuid,
    micros: i64,
    output: u64,
}

async fn reserve(app: &App, job: Channel<'_>, quote: Quote) -> Result<Hold> {
    let mut tx = app.db.begin().await?;
    // Serialize only admission, never network I/O. Workspace edits take an
    // exclusive row lock and channel edits lock the same channel_settings row.
    sqlx::query("SELECT 1 FROM workspace WHERE team_id=$1 AND generation=$2 FOR SHARE")
        .bind(job.team_id)
        .bind(job.generation)
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query("SELECT 1 FROM channel_settings WHERE team_id=$1 AND generation=$2 AND channel=$3 FOR NO KEY UPDATE")
        .bind(job.team_id).bind(job.generation).bind(job.channel).fetch_one(&mut *tx).await?;
    let (day, left) = balance(&mut tx, job).await?;
    let (micros, output) = quote.fit(left)?;
    let id = Uuid::new_v4();
    sqlx::query(
        "WITH held AS (INSERT INTO channel_cost_holds(id,team_id,generation,channel,day,micros)
             VALUES ($1,$2,$3,$4,$5,$6) RETURNING team_id,generation,channel,day)
         INSERT INTO channel_costs(team_id,generation,channel,day,requests,unpriced)
         SELECT *,1,1 FROM held
         ON CONFLICT (team_id,generation,channel,day)
         DO UPDATE SET requests=channel_costs.requests+1,unpriced=channel_costs.unpriced+1",
    )
    .bind(id)
    .bind(job.team_id)
    .bind(job.generation)
    .bind(job.channel)
    .bind(day)
    .bind(micros)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Hold { id, micros, output })
}

#[derive(Default)]
struct Bill {
    input: u64,
    output: u64,
    micros: u64,
    exact: bool,
}

fn bill(request: &Value, reply: &Value, embed: bool) -> Option<Bill> {
    let usage = &reply["usage"];
    let input = usage["prompt_tokens"].as_u64();
    let output = if embed {
        Some(0)
    } else {
        usage["completion_tokens"].as_u64()
    };
    let reported = usage["cost"]
        .as_f64()
        .filter(|cost| cost.is_finite() && *cost >= 0.0);
    let micros = if let Some(cost) = reported {
        (cost * 1_000_000.0).ceil() as u64
    } else {
        let prices = &request["provider"]["max_price"];
        let prompt = input?.checked_mul(rate(&prices["prompt"])?)?;
        let completion = if embed {
            0
        } else {
            output?.checked_mul(rate(&prices["completion"])?)?
        };
        prompt.checked_add(completion)?.div_ceil(1000)
    };
    Some(Bill {
        input: input.unwrap_or_default(),
        output: output.unwrap_or_default(),
        micros,
        exact: reported.is_some(),
    })
}

async fn settle(app: &App, hold: Hold, bill: Bill) {
    if bill.micros > hold.micros as u64 {
        tracing::error!(event="channel.cost",outcome="overage",dispatch=%hold.id, reserved=hold.micros, actual=bill.micros,"provider exceeded price envelope");
    }
    // Removing the dispatch and charging its original day are one operation.
    // A second settlement has no matching dispatch and cannot double-charge.
    let saved = sqlx::query(
        "WITH held AS (DELETE FROM channel_cost_holds h USING channel_costs d
           WHERE h.id=$1 AND (d.team_id,d.generation,d.channel,d.day)=(h.team_id,h.generation,h.channel,h.day)
           RETURNING h.*)
         UPDATE channel_costs c SET input_tokens=c.input_tokens+$2,output_tokens=c.output_tokens+$3,
            micros=c.micros+$4,unpriced=c.unpriced-$5,overage=c.overage OR $4>h.micros
         FROM held h WHERE (c.team_id,c.generation,c.channel,c.day)=(h.team_id,h.generation,h.channel,h.day)")
        .bind(hold.id).bind(i64::try_from(bill.input).unwrap_or_default())
        .bind(i64::try_from(bill.output).unwrap_or_default()).bind(i64::try_from(bill.micros).unwrap_or(i64::MAX))
        .bind(i64::from(bill.exact)).execute(&app.db).await;
    if saved.is_err() {
        unsettled();
    }
}

pub(crate) async fn chat(app: &App, job: &Job, key: &str, request: &Value) -> Result<Value> {
    let response = chat_for(app, Channel::of(job), key, request).await;
    job.metrics
        .usage(response.as_ref().ok().map(|(v, _)| &v["usage"]));
    response.map(|r| r.0)
}

pub(crate) async fn chat_for(
    app: &App,
    job: Channel<'_>,
    key: &str,
    request: &Value,
) -> Result<(Value, i64)> {
    metered(app, job, key, request, false).await
}

pub(crate) async fn embed(app: &App, job: &Job, key: &str, request: &Value) -> Result<Value> {
    let response = metered(app, Channel::of(job), key, request, true).await;
    job.metrics
        .usage(response.as_ref().ok().map(|(v, _)| &v["usage"]));
    response.map(|r| r.0)
}

async fn metered(
    app: &App,
    job: Channel<'_>,
    key: &str,
    request: &Value,
    embed: bool,
) -> Result<(Value, i64)> {
    let quote = Quote::model(request, embed)?;
    let output = quote.output;
    let hold = reserve(app, job, quote).await?;
    let mut reduced;
    let request = if hold.output < output {
        reduced = request.clone();
        reduced["max_tokens"] = hold.output.into();
        &reduced
    } else {
        request
    };
    let reply = if embed {
        app.providers.embed(key, request).await
    } else {
        app.providers.chat(key, request).await
    };
    let mut charged = 0;
    match &reply {
        Ok(data) => {
            if let Some(bill) = bill(request, data, embed) {
                charged = i64::try_from(bill.micros).unwrap_or(i64::MAX);
                let invalid = bill.output > hold.output;
                settle(app, hold, bill).await;
                ensure!(!invalid, "provider exceeded completion bound");
            }
        }
        Err(e) => {
            // A timeout, broken stream, or server failure can still be billed.
            if matches!(
                crate::diag::classify(e),
                (Class::Connect | Class::Credential, _)
                    | (Class::Busy, None)
                    | (_, Some(400 | 401 | 402 | 403 | 404 | 429))
            ) {
                settle(
                    app,
                    hold,
                    Bill {
                        exact: true,
                        ..Bill::default()
                    },
                )
                .await;
            }
        }
    }
    reply.map(|data| (data, charged))
}

pub(crate) struct ImageHold(Hold);
pub(crate) async fn reserve_image(app: &App, job: &Job, micros: u64) -> Result<ImageHold> {
    reserve(
        app,
        Channel::of(job),
        Quote {
            input_nanos: micros.checked_mul(1000).context("image price overflow")?,
            output_rate: 0,
            output: 0,
        },
    )
    .await
    .map(ImageHold)
}

impl ImageHold {
    pub(crate) async fn finish(self, app: &App, cost: Option<u64>) {
        let micros = cost.unwrap_or(self.0.micros as u64);
        settle(
            app,
            self.0,
            Bill {
                micros,
                exact: cost.is_some(),
                ..Bill::default()
            },
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn missing_prices_require_usage_and_use_route_ceilings() {
        let request = json!({"provider":{"max_price":{"prompt":"2","completion":"10"}}});
        let mut reply = json!({"usage":{"prompt_tokens":1000,"completion_tokens":100}});
        let guess = bill(&request, &reply, false).unwrap();
        assert_eq!((guess.micros, guess.exact), (3000, false));
        assert_eq!(
            bill(&openrouter::routing(), &reply, false).unwrap().micros,
            28_000
        );
        reply["usage"]["cost"] = json!(0.0012);
        let exact = bill(&request, &reply, false).unwrap();
        assert_eq!((exact.micros, exact.exact), (1200, true));
        assert!(bill(&request, &json!({}), false).is_none());
        assert_eq!(rate(&json!("0.015")), Some(15));
    }
    #[test]
    fn only_the_available_balance_can_fund_output() {
        let quote = Quote {
            input_nanos: 1500,
            output_rate: 500,
            output: 500,
        };
        assert_eq!(quote.fit(Some(2)).unwrap(), (2, 1));
        assert!(quote.fit(Some(1)).is_err());
        assert_eq!(quote.fit(None).unwrap(), (252, 500));
    }
}
