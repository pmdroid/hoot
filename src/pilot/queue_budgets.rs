//! Admission budgets, fair claiming and the dashboard queue view.
use super::*;
use crate::telemetry::capture::Capture;
use axum::http::Method;

const MEMBER_NOTICE: &str = "you already have several requests in progress";
const CHANNEL_NOTICE: &str = "this channel already has many requests in progress";

/// A pilot whose member and channel may hold this many open runs.
async fn limited(db: PgPool, member: usize, channel: usize) -> Result<Pilot> {
    let mut p = Pilot::new(db).await?;
    let limits = crate::limits::Policy::load(|name| match name {
        "HOOT_MEMBER_OPEN_RUNS" => Some(member.to_string()),
        "HOOT_CHANNEL_OPEN_RUNS" => Some(channel.to_string()),
        _ => None,
    })?;
    p.app.config = Arc::new(Config {
        limits,
        ..fixtures::config()
    });
    Ok(p)
}

/// A second active channel. Its grants mirror the workspace sources.
async fn second_channel(p: &Pilot) -> Result<()> {
    sqlx::query(
        "INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode,pending_sources)
         SELECT team_id,generation,'C3','operations',true,scope_revision+100,'threads','{}' FROM workspace",
    )
    .execute(&p.app.db)
    .await?;
    Ok(())
}

/// A new top-level mention. Every one opens its own thread.
fn ask(n: u32, actor: &str, channel: &str) -> Event {
    let ts = format!("300.{n:06}");
    Event {
        team_id: "T1".into(),
        channel: channel.into(),
        actor: actor.into(),
        text: "private-question".into(),
        root: ts.clone(),
        ts,
        event_id: format!("EvBudget{n}"),
        mention: true,
    }
}

fn follow_up(n: u32, actor: &str, root: &Event, text: &str) -> Event {
    Event {
        text: text.into(),
        root: root.root.clone(),
        mention: false,
        ..ask(n, actor, &root.channel)
    }
}

fn click(key: &str, actor: &str, root: &Event) -> Event {
    Event {
        ts: key.into(),
        event_id: key.into(),
        text: "confirm 00000000-0000-4000-8000-000000000000".into(),
        root: root.root.clone(),
        ..ask(0, actor, &root.channel)
    }
}

async fn refusal(p: &Pilot, event: &Event) -> Result<Option<(String, bool)>> {
    Ok(sqlx::query_as(
        "SELECT refusal, noticed FROM queue_inbox WHERE event_id=$1 AND refusal IS NOT NULL",
    )
    .bind(&event.event_id)
    .fetch_optional(&p.app.db)
    .await?)
}

/// The notice is sent after the acknowledgement, on a task of its own.
async fn notices(p: &Pilot, expected: usize) -> Vec<(String, String, String)> {
    for _ in 0..200 {
        if p.slack.ephemerals.lock().unwrap().len() >= expected {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    // Let a notice that should not exist show up before the count is read.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    p.slack.ephemerals.lock().unwrap().clone()
}

async fn charged_open(p: &Pilot) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM queue_runs WHERE budgeted AND stage IN ('read','send','reconcile')",
    )
    .fetch_one(&p.app.db)
    .await?)
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn member_and_channel_budgets_refuse_at_the_limit(db: PgPool) -> Result<()> {
    let (log, _guard) = Capture::start();
    let p = limited(db, 2, 3).await?;
    for n in 1..=2 {
        assert!(queue::admit(&p.app, &ask(n, "U1", "C1")).await?);
    }
    // The member's third open request is refused, once, and they are told.
    let third = ask(3, "U1", "C1");
    assert!(!queue::admit(&p.app, &third).await?);
    assert!(!queue::admit(&p.app, &third).await?);
    assert_eq!(
        refusal(&p, &third).await?,
        Some(("actor_budget".into(), true))
    );
    // A second refusal inside the notice window is recorded but stays quiet.
    let fourth = ask(4, "U1", "C1");
    assert!(!queue::admit(&p.app, &fourth).await?);
    assert_eq!(
        refusal(&p, &fourth).await?,
        Some(("actor_budget".into(), false))
    );
    let sent = notices(&p, 1).await;
    assert_eq!(sent.len(), 1);
    assert_eq!((sent[0].0.as_str(), sent[0].1.as_str()), ("C1", "U1"));
    assert!(sent[0].2.contains(MEMBER_NOTICE));

    // Another member still fits, and then the channel is full for everyone.
    assert!(queue::admit(&p.app, &ask(5, "U2", "C1")).await?);
    let full = ask(6, "U2", "C1");
    assert!(!queue::admit(&p.app, &full).await?);
    assert_eq!(
        refusal(&p, &full).await?,
        Some(("channel_budget".into(), true))
    );
    let sent = notices(&p, 2).await;
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1].1, "U2");
    assert!(sent[1].2.contains(CHANNEL_NOTICE));
    // Someone Slack does not confirm as an eligible member is told nothing.
    let guest = ask(7, "UGUEST", "C1");
    assert!(!queue::admit(&p.app, &guest).await?);
    assert_eq!(
        refusal(&p, &guest).await?,
        Some(("channel_budget".into(), true))
    );
    assert_eq!(notices(&p, 3).await.len(), 2);
    assert_eq!(charged_open(&p).await?, 3);

    // A finished or cancelled run frees its place.
    let job = p.take(Stage::Read).await?;
    queue::cancel(&p.app, &job).await?;
    assert!(queue::admit(&p.app, &ask(8, &job.actor, "C1")).await?);
    assert!(!queue::admit(&p.app, &ask(9, "U3", "C1")).await?);
    assert_eq!(notices(&p, 3).await.len(), 3);

    let admissions = log.named("slack.admission");
    let refused: Vec<_> = admissions
        .iter()
        .filter(|e| e["outcome"] == "refused")
        .map(|e| e["reason"].as_str())
        .collect();
    assert_eq!(
        refused,
        [
            "actor_budget",
            "actor_budget",
            "channel_budget",
            "channel_budget",
            "channel_budget"
        ]
    );
    assert_eq!(
        log.named("slack.notice")
            .iter()
            .map(|e| (e["outcome"].as_str(), e["reason"].as_str()))
            .collect::<Vec<_>>(),
        [
            ("sent", "actor_budget"),
            ("sent", "channel_budget"),
            ("skipped", "audience_unverified"),
            ("sent", "channel_budget")
        ]
    );
    log.assert_safe(&["private-", "U1", "U2", "UGUEST"]);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_admissions_cannot_overshoot_a_budget(db: PgPool) -> Result<()> {
    let p = limited(db, 2, 2).await?;
    second_channel(&p).await?;
    // One member in two channels and two members in one channel, all at once.
    let events: Vec<Event> = (1..=6)
        .map(|n| ask(n, "U1", if n % 2 == 0 { "C1" } else { "C3" }))
        .chain((7..=12).map(|n| ask(n, if n % 2 == 0 { "U2" } else { "U3" }, "C1")))
        .collect();
    let results =
        futures_util::future::try_join_all(events.iter().map(|e| queue::admit(&p.app, e))).await?;
    let admitted: Vec<&Event> = events
        .iter()
        .zip(&results)
        .filter_map(|(e, ok)| ok.then_some(e))
        .collect();
    assert!(admitted.iter().filter(|e| e.actor == "U1").count() <= 2);
    assert!(admitted.iter().filter(|e| e.channel == "C1").count() <= 2);
    assert_eq!(admitted.iter().filter(|e| e.channel == "C1").count(), 2);
    assert_eq!(charged_open(&p).await?, admitted.len() as i64);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn stop_and_approval_clicks_pass_a_full_budget(db: PgPool) -> Result<()> {
    let p = limited(db, 1, 1).await?;
    let first = ask(1, "U1", "C1");
    assert!(queue::admit(&p.app, &first).await?);
    let running = p.take(Stage::Read).await?;
    // The budget is full for a follow-up, a new question and a regenerate click.
    let more = follow_up(2, "U1", &first, "and another thing");
    assert!(!queue::admit(&p.app, &more).await?);
    assert_eq!(
        refusal(&p, &more).await?,
        Some(("actor_budget".into(), true))
    );
    assert!(!queue::admit(&p.app, &ask(3, "U2", "C1")).await?);
    assert!(!queue::admit(&p.app, &click("button:regen:v1:t1", "U1", &first)).await?);

    // Approval decisions, downloads and "stop reading" are still accepted and
    // are not charged.
    for key in [
        "button:00000000-0000-4000-8000-000000000001",
        "button:download:v1:t1",
    ] {
        assert!(queue::admit(&p.app, &click(key, "U1", &first)).await?);
    }
    assert!(
        queue::admit(
            &p.app,
            &follow_up(4, "U2", &first, "stop reading this channel")
        )
        .await?
    );
    assert_eq!(charged_open(&p).await?, 1);

    // Text Stop fences the running request at the limit.
    assert!(queue::admit(&p.app, &follow_up(5, "U1", &first, "stop")).await?);
    assert!(
        queue::complete(&p.app, &running, "late reply")
            .await
            .is_err()
    );
    assert_eq!(charged_open(&p).await?, 0);

    // Native Stop does too, and the freed place can be used again.
    let next = ask(6, "U1", "C1");
    assert!(queue::admit(&p.app, &next).await?);
    assert!(!queue::admit(&p.app, &ask(7, "U1", "C1")).await?);
    // Native Stop targets a request a worker has already picked up.
    while p.take(Stage::Read).await?.ts != next.ts {}
    let stopped = queue::native_stop(
        &p.app,
        "T1",
        1,
        "C1",
        &next.root,
        "U1",
        "EvStop",
        "300.000008",
    )
    .await?;
    assert!(stopped);
    assert_eq!(charged_open(&p).await?, 0);
    assert!(queue::admit(&p.app, &ask(9, "U1", "C1")).await?);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn background_runs_are_not_charged_and_spent_runs_free_their_place(db: PgPool) -> Result<()> {
    let p = limited(db, 1, 1).await?;
    assert!(queue::admit(&p.app, &ask(1, "U1", "C1")).await?);
    // Rows inserted outside admission (wakes, watches, edits) carry no charge.
    sqlx::query(
        "INSERT INTO queue_runs(id,team_id,generation,channel,root,scope_revision,actor,ts,text,
            cutoff,model_revision,model,tools,org,project,project_id,environment,scheduled)
         SELECT gen_random_uuid(),team_id,generation,channel,root,scope_revision,actor,'wake:1','',
            cutoff,model_revision,model,tools,org,project,project_id,environment,true FROM queue_runs",
    )
    .execute(&p.app.db)
    .await?;
    assert_eq!(charged_open(&p).await?, 1);
    assert!(!queue::admit(&p.app, &ask(2, "U1", "C1")).await?);
    // A run that used up its attempts can never be claimed again, so it must
    // not hold the budget until it expires.
    sqlx::query("UPDATE queue_runs SET attempts=5 WHERE budgeted")
        .execute(&p.app.db)
        .await?;
    assert!(queue::admit(&p.app, &ask(3, "U1", "C1")).await?);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn claims_are_shared_between_channels_and_members(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    second_channel(&p).await?;
    let app = &p.app;
    // One channel has the older and deeper backlog.
    for n in 1..=3 {
        assert!(queue::admit(app, &ask(n, "U1", "C1")).await?);
    }
    assert!(queue::admit(app, &ask(4, "U2", "C3")).await?);
    let mut held = Vec::new();
    for expected in ["C1", "C3", "C1", "C1"] {
        let job = p.take(Stage::Read).await?;
        assert_eq!(job.channel, expected);
        held.push(job);
    }
    assert!(queue::claim(app).await?.is_none());
    // A finished read's delivery goes ahead of every waiting read.
    assert!(queue::admit(app, &ask(5, "U1", "C1")).await?);
    queue::complete(app, &held[0], "done").await?;
    let delivery = p.take(Stage::Send).await?;
    assert_eq!(delivery.id, held[0].id);
    for job in held.drain(1..) {
        queue::cancel(app, &job).await?;
    }
    queue::cancel(app, &p.take(Stage::Read).await?).await?;

    // With nothing in progress the channel served longest ago goes first,
    // even though the other channel's requests are older.
    for (n, channel) in [(6, "C1"), (7, "C1"), (8, "C3"), (9, "C3")] {
        assert!(queue::admit(app, &ask(n, "U1", channel)).await?);
    }
    for expected in ["C3", "C1", "C3", "C1"] {
        let job = p.take(Stage::Read).await?;
        assert_eq!(job.channel, expected);
        queue::cancel(app, &job).await?;
    }

    // Inside one channel a second member does not wait behind the first
    // member's whole backlog.
    for (n, actor) in [(10, "U1"), (11, "U1"), (12, "U1"), (13, "U2")] {
        assert!(queue::admit(app, &ask(n, actor, "C3")).await?);
    }
    let mut order = Vec::new();
    for _ in 0..4 {
        order.push(p.take(Stage::Read).await?.actor);
    }
    // The first member was served a moment ago, the second long before.
    assert_eq!(order, ["U2", "U1", "U1", "U1"]);
    Ok(())
}

async fn get(app: &App, headers: &HeaderMap, path: &str) -> Result<(StatusCode, Value)> {
    let mut request = Request::builder()
        .method(Method::GET)
        .uri(path)
        .body(Body::empty())?;
    request.headers_mut().extend(headers.clone());
    let response = web::router(app.clone()).oneshot(request).await?;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await?;
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn queue_view_is_admin_only_and_holds_no_content(db: PgPool) -> Result<()> {
    let p = limited(db, 2, 2).await?;
    let path = "/api/workspace/queue";
    assert!(queue::admit(&p.app, &ask(1, "U1", "C1")).await?);
    let running = p.take(Stage::Read).await?;
    assert!(queue::admit(&p.app, &ask(2, "U2", "C1")).await?);
    assert!(!queue::admit(&p.app, &ask(3, "U2", "C1")).await?);
    queue::complete(&p.app, &running, "private-answer").await?;
    let delivery = p.take(Stage::Send).await?;

    // Members and signed-out visitors learn nothing, not even the shape.
    let member = auth::test_headers(&p.app, "U2").await;
    let (status, body) = get(&p.app, &member, path).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body.as_object().map(|o| o.len()), Some(1), "{body}");
    let (status, body) = get(&p.app, &HeaderMap::new(), path).await?;
    assert!(status.is_client_error(), "{status}");
    assert!(body.get("runs").is_none());

    let admin = auth::test_headers(&p.app, "U1").await;
    let (status, view) = get(&p.app, &admin, path).await?;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(
        view["limits"],
        json!({"member_open_runs":2,"channel_open_runs":2})
    );
    let totals = &view["totals"];
    assert_eq!(
        (&totals["running"], &totals["queued"], &totals["charged"]),
        (&json!(1), &json!(1), &json!(2))
    );
    assert_eq!(totals["refused_last_hour"], 1);
    assert_eq!(
        totals["refused_by_reason"],
        json!({"actor_budget":0,"channel_budget":1})
    );
    assert_eq!(view["channels"].as_array().unwrap().len(), 1);
    let channel = &view["channels"][0];
    assert_eq!(channel["channel"], "C1");
    assert!(channel["name"].is_string());
    assert_eq!(
        (&channel["running"], &channel["queued"]),
        (&json!(1), &json!(1))
    );
    assert_eq!(channel["refused_last_hour"], 1);
    assert!(
        channel["oldest_queued_ms"]
            .as_i64()
            .is_some_and(|ms| ms >= 0)
    );
    let runs = view["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0]["id"], json!(delivery.id));
    assert_eq!(
        (&runs[0]["state"], &runs[0]["stage"], &runs[0]["actor"]),
        (&json!("running"), &json!("send"), &json!("U1"))
    );
    assert_eq!(
        (&runs[1]["state"], &runs[1]["stage"], &runs[1]["actor"]),
        (&json!("queued"), &json!("read"), &json!("U2"))
    );
    assert_eq!(runs[1]["kind"], "mention");
    assert_eq!(runs[1]["attempts"], 0);
    assert_eq!(view["truncated"], false);
    // Only identifiers, counts and timings.
    let mut keys: Vec<&str> = runs[0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "actor",
            "age_ms",
            "attempts",
            "channel",
            "charged",
            "id",
            "kind",
            "reference",
            "stage",
            "state"
        ]
    );
    assert!(!view.to_string().contains("private-"));
    Ok(())
}
