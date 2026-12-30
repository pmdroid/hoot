//! Aggregate only after scoping to the active installation and channel revision.
//! Keep run IDs, individual timings and all event sequences off the wire.
use super::*;
use crate::recall_metrics::{Outcome, Sample, TOOLS};
use futures_util::TryStreamExt;
use serde::Serialize;

#[derive(Deserialize)]
pub(super) struct Filter {
    days: usize,
    channel: Option<String>,
    background: bool,
}
#[derive(Default, Serialize)]
struct Counts {
    eligible: u64,
    used: u64,
    calls: u64,
    hits: u64,
    empty: u64,
    errors: u64,
    timeouts: u64,
    refused: u64,
    truncated: u64,
    #[serde(skip)]
    times: Vec<u64>,
    p95: Option<u64>,
}
#[derive(Default, Serialize)]
struct Totals {
    runs: u64,
    automatic: u64,
    matched: u64,
    searched: u64,
    linkable: u64,
    cited: u64,
    unknown: u64,
    tools: [Counts; 3],
}
impl Totals {
    fn add(&mut self, s: &Sample, delivered: bool) {
        self.runs += 1;
        self.automatic += u64::from(s.automatic);
        self.matched += u64::from(s.matched_read);
        self.searched += u64::from(
            s.calls
                .iter()
                .any(|c| c.tool == 1 && c.outcome == Outcome::Hit),
        );
        if delivered && s.linkable {
            if let Some(cited) = s.cited {
                self.linkable += 1;
                self.cited += u64::from(cited);
            } else {
                self.unknown += 1;
            }
        }
        for (index, t) in self.tools.iter_mut().enumerate() {
            if !s.offered[index] {
                continue;
            }
            t.eligible += 1;
            t.used += u64::from(s.calls.iter().any(|c| c.tool == index));
            for c in s.calls.iter().filter(|c| c.tool == index) {
                t.calls += 1;
                t.truncated += u64::from(c.truncated);
                match c.outcome {
                    Outcome::Hit => t.hits += 1,
                    Outcome::Empty => t.empty += 1,
                    Outcome::Error => t.errors += 1,
                    Outcome::Timeout => t.timeouts += 1,
                    Outcome::Refused => t.refused += 1,
                }
                t.times.extend(c.elapsed);
            }
        }
    }
    fn finish(&mut self) {
        for tool in &mut self.tools {
            tool.p95 = percentile(&mut tool.times, 95);
        }
    }
}
fn percentile(values: &mut [u64], p: usize) -> Option<u64> {
    if values.is_empty() {
        return None;
    }
    let i = (values.len() * p).div_ceil(100) - 1;
    Some(*values.select_nth_unstable(i).1)
}
#[derive(Default)]
struct Group {
    durations: Vec<u64>,
    tokens: Vec<u64>,
    prices: Vec<u64>,
}
impl Group {
    fn summary(&mut self) -> Value {
        json!({"runs":self.durations.len(),"median":percentile(&mut self.durations,50),"p95":percentile(&mut self.durations,95),
            "tokens":percentile(&mut self.tokens,50),"priced":self.prices.len(),"measured":self.tokens.len(),
            "micros":self.prices.iter().map(|n|*n as f64).sum::<f64>()/self.prices.len().max(1) as f64})
    }
}

pub(super) async fn report(
    State(app): State<App>,
    headers: HeaderMap,
    Query(filter): Query<Filter>,
) -> Result<Json<Value>, ApiError> {
    if !member(&app, &headers, false).await?.1 {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Admin access required.",
        ));
    }
    let n = filter.days;
    if !matches!(n, 1 | 7 | 30) {
        return Err(ApiError::bad("Choose 1, 7 or 30 days."));
    }
    let today = Utc::now().date_naive();
    let mut rows=sqlx::query_as::<_,(chrono::NaiveDate,bool,sqlx::types::Json<Sample>)>(
        "SELECT (m.recorded_at AT TIME ZONE 'UTC')::date,m.delivered,m.sample FROM recall_metrics m
         JOIN channel_settings c USING(team_id,generation,channel,scope_revision)
         WHERE m.team_id=$1 AND m.generation=$2 AND m.background=$3 AND c.active AND m.channel LIKE 'C%'
           AND ($4::text IS NULL OR m.channel=$4)
           AND m.recorded_at >= ($5::date::timestamp AT TIME ZONE 'UTC')
           AND m.recorded_at < (($6::date+1)::timestamp AT TIME ZONE 'UTC')")
        .bind(&app.config.team_id).bind(app.config.generation).bind(filter.background).bind(&filter.channel)
        .bind(today-chrono::Duration::days((2*n-1) as i64)).bind(today).fetch(&app.db);
    let mut daily = vec![[0u64; 4]; n];
    let mut current = Totals::default();
    let mut previous = Totals::default();
    let mut groups: [Group; 4] = Default::default();
    while let Some((date, delivered, sqlx::types::Json(s))) = rows.try_next().await? {
        let ago = (today - date).num_days() as usize;
        if ago >= n {
            previous.add(&s, delivered);
            continue;
        }
        current.add(&s, delivered);
        let day = &mut daily[n - 1 - ago];
        day[0] += 1;
        for (i, _) in TOOLS.iter().enumerate() {
            day[i + 1] += u64::from(s.offered[i] && s.calls.iter().any(|c| c.tool == i));
        }
        let memory = s.calls.iter().any(|c| c.tool == 0);
        let session = s.calls.iter().any(|c| c.tool == 1 || c.tool == 2);
        let g = &mut groups[usize::from(memory) + 2 * usize::from(session)];
        g.durations.push(s.duration);
        g.tokens.extend(s.tokens);
        g.prices.extend(s.micros);
    }
    current.finish();
    previous.finish();
    Ok(Json(
        json!({"today":today,"current":current,"previous":previous,"daily":daily,
        "groups":groups.iter_mut().map(Group::summary).collect::<Vec<_>>() }),
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::recall_metrics::{Call, Outcome};
    #[test]
    fn adoption_counts_runs_and_success_counts_calls() {
        let mut totals = Totals::default();
        for i in 0..100 {
            let mut sample = Sample {
                offered: [true, true, true],
                ..Default::default()
            };
            for _ in 0..(usize::from(i < 20) + usize::from(i < 10)) {
                sample.calls.push(Call {
                    tool: 1,
                    elapsed: Some(i),
                    count: 1,
                    truncated: false,
                    outcome: if i < 9 {
                        Outcome::Hit
                    } else if i >= 17 {
                        Outcome::Error
                    } else {
                        Outcome::Empty
                    },
                });
            }
            totals.add(&sample, true);
        }
        totals.finish();
        let t = &totals.tools[1];
        assert_eq!(
            (t.eligible, t.used, t.calls, t.hits, t.empty, t.errors),
            (100, 20, 30, 18, 9, 3)
        );
        assert_eq!(t.p95, Some(18));
        assert_eq!(totals.tools[0].p95, None);
    }
}
