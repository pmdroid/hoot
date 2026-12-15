use super::*;
use crate::queue::history;

async fn list(p: &Pilot) -> Result<Value> {
    let mut req = Request::get("/api/projects").body(Body::empty())?;
    req.headers_mut().extend(p.headers.clone());
    let response = web::router(p.app.clone()).oneshot(req).await?;
    assert_eq!(response.status(), StatusCode::OK);
    Ok(serde_json::from_slice(
        &to_bytes(response.into_body(), 65536).await?,
    )?)
}

async fn propose(p: &Pilot, n: u32, actor: &str, text: &str, args: Value) -> Result<uuid::Uuid> {
    p.providers.choices.lock().unwrap().extend([
        batch(&[("thread_project", args)]),
        smart_reply("Draft only"),
    ]);
    p.ask(n, actor, text).await
}

async fn start(p: &Pilot) -> Result<()> {
    let id = propose(
        p,
        1,
        "U1",
        "Hoot, let’s keep this thread as our checkout migration project",
        json!({"change":"start","text":"Checkout migration"}),
    )
    .await?;
    assert_eq!(list(p).await?, json!([]));
    let preview: String = sqlx::query_scalar("SELECT answer FROM queue_runs WHERE id=$1")
        .bind(id)
        .fetch_one(&p.app.db)
        .await?;
    assert!(
        preview.contains("24 hours")
            && preview.contains("Checkout migration")
            && preview.contains("C1"),
        "{preview}"
    );
    p.ask(2, "U2", &format!("confirm {id}")).await?;
    assert_eq!(list(p).await?, json!([]));
    p.ask(3, "U1", &format!("confirm {id}")).await?;
    let first = list(p).await?;
    assert_eq!(first[0]["state"], "active", "{first}");
    p.ask(4, "U1", &format!("confirm {id}")).await?;
    assert_eq!(list(p).await?, first);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn project_membership_and_concurrent_edits(db: PgPool) -> Result<()> {
    let mut p = Pilot::fresh(db).await?;
    Arc::get_mut(&mut p.app.config).unwrap().threads.days = 3;
    start(&p).await?;
    sqlx::query("UPDATE queue_threads SET active_until=now()-interval '25 hours',project_started=project_started-interval '25 hours',project_until=project_until-interval '25 hours'").execute(&p.app.db).await?;
    history::prepare(&p.app).await?;
    let mut sibling = question(5, "U2", "status");
    sibling.root = "99.000001".into();
    assert!(!queue::admit(&p.app, &sibling).await?);
    assert!(queue::admit(&p.app, &question(6, "U2", "status")).await?);
    let read = p.take(Stage::Read).await?;
    let page = history::read(&p.app, &read, None, 5, Some(1)).await?;
    assert_eq!(page.project.unwrap()["board"]["goal"], "Checkout migration");
    queue::cancel(&p.app, &read).await?;
    sqlx::query("UPDATE queue_threads SET muted=true")
        .execute(&p.app.db)
        .await?;
    assert!(!queue::admit(&p.app, &question(7, "U2", "status")).await?);
    sqlx::query("UPDATE queue_threads SET muted=false")
        .execute(&p.app.db)
        .await?;
    let a = propose(
        &p,
        8,
        "U2",
        "Add task canary",
        json!({"change":"task","text":"canary"}),
    )
    .await?;
    let b = propose(
        &p,
        9,
        "U1",
        "Add task deploy",
        json!({"change":"task","text":"deploy"}),
    )
    .await?;
    p.ask(10, "U2", &format!("confirm {a}")).await?;
    p.ask(11, "U1", &format!("confirm {b}")).await?;
    assert_eq!(
        list(&p).await?[0]["board"]["tasks"],
        json!([{"text":"canary","done":false}])
    );
    let complete = propose(
        &p,
        12,
        "U1",
        "Complete task one",
        json!({"change":"complete","number":1}),
    )
    .await?;
    p.ask(13, "U1", &format!("confirm {complete}")).await?;
    let state = list(&p).await?;
    assert_eq!(state[0]["board"]["tasks"][0]["done"], true);
    let end = json!({"version":state[0]["version"],"change":"end"});
    *p.slack.channel_members.lock().unwrap() =
        Some(vec![("C1".into(), "U2".into()), ("C3".into(), "U1".into())]);
    assert_eq!(list(&p).await?, json!([]));
    let mut req = Request::post("/api/projects")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(end.to_string()))?;
    req.headers_mut().extend(p.headers.clone());
    assert_eq!(
        web::router(p.app.clone()).oneshot(req).await?.status(),
        StatusCode::FORBIDDEN
    );
    assert!(queue::admit(&p.app, &question(14, "U1", "tasks")).await?);
    assert!(queue::claim(&p.app).await?.is_none());
    *p.slack.channel_members.lock().unwrap() = None;
    p.post("/api/projects", end).await?;
    assert_eq!(list(&p).await?[0]["state"], "ended");
    assert!(!queue::admit(&p.app, &question(15, "U2", "status")).await?);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn forget_project_fences_compaction(db: PgPool) -> Result<()> {
    let p = Pilot::fresh(db).await?;
    start(&p).await?;
    for n in 5..=6 {
        assert!(queue::admit(&p.app, &question(n, "U2", "canary")).await?);
        let read = p.take(Stage::Read).await?;
        queue::complete(&p.app, &read, "yes").await?;
        p.step(Stage::Send).await?;
    }
    let job = history::claim(&p.app).await?.unwrap();
    let page = history::read(&p.app, &job, None, 5, Some(1)).await?;
    p.post(
        "/api/projects",
        json!({"version":list(&p).await?[0]["version"],"change":"forget"}),
    )
    .await?;
    assert!(
        history::publish(&p.app, &job, &page, page.turns[0].0, 1, b"late")
            .await
            .is_err()
    );
    queue::cleanup(&p.app).await?;
    assert_eq!(list(&p).await?, json!([]));
    let mut e = question(7, "U2", "status");
    e.mention = true;
    assert!(queue::admit(&p.app, &e).await?);
    let read = p.take(Stage::Read).await?;
    let empty = history::read(&p.app, &read, None, 5, Some(1)).await?;
    assert!(empty.forgotten && empty.turns.is_empty() && empty.checkpoint.is_none());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn project_pause_resume_forget_and_reject_injection(db: PgPool) -> Result<()> {
    let p = Pilot::fresh(db).await?;
    start(&p).await?;
    for (n, op, state) in [
        (5, "pause", "paused"),
        (8, "resume", "active"),
        (11, "forget", ""),
    ] {
        let id = propose(
            &p,
            n,
            "U2",
            &format!("{op} this project"),
            json!({"change":op}),
        )
        .await?;
        p.ask(n + 1, "U2", &format!("confirm {id}")).await?;
        if state.is_empty() {
            assert_eq!(list(&p).await?, json!([]));
        } else {
            assert_eq!(list(&p).await?[0]["state"], state);
        }
        let admitted = queue::admit(&p.app, &question(n + 2, "U1", "status")).await?;
        assert_eq!(admitted, state == "active");
        if admitted {
            queue::cancel(&p.app, &p.take(Stage::Read).await?).await?;
        }
    }
    let before = p.slack.thread_reads.load(Ordering::Relaxed);
    let injected = propose(
        &p,
        14,
        "U1",
        "> Start a project for checkout",
        json!({"change":"start","text":"Checkout"}),
    )
    .await?;
    assert_eq!(before, p.slack.thread_reads.load(Ordering::Relaxed));
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT proposal IS NULL FROM queue_runs WHERE id=$1")
            .bind(injected)
            .fetch_one(&p.app.db)
            .await?
    );
    assert_eq!(list(&p).await?, json!([]));
    Ok(())
}
