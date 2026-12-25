use super::*;
use crate::notes::{Change, Scope};
use uuid::Uuid;

pub(super) async fn seed(p: &Pilot, markdown: &str) -> Result<(Uuid, i64)> {
    let scope = Scope::channel(&p.app, "C1").unwrap();
    let mut tx = p.app.db.begin().await?;
    let doc = scope.read(&p.app, &mut tx).await.unwrap();
    let saved = scope
        .change(&p.app, &mut tx, doc.revision, Change::Replace(markdown))
        .await
        .unwrap();
    tx.commit().await?;
    Ok(scope.pin(saved.revision))
}

pub(super) async fn another_thread(p: &Pilot, n: u32) -> Result<Job> {
    let mut event = question(n, "U2", "Where does Goembed live?");
    event.root = event.ts.clone();
    event.mention = true;
    assert!(queue::admit(&p.app, &event).await?);
    p.take(Stage::Read).await
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn plain_memory_recheck_blocks_delivery_of_outdated_document(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    seed(&p, "Goembed lives in sample-api.").await?;
    let read = another_thread(&p, 1).await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Goembed lives in sample-api."));
    worker::process(&p.app, &read).await?;
    let mut replica = p.app.clone();
    replica.db = PgPool::connect_with((*p.app.db.connect_options()).clone()).await?;
    assert_eq!(
        crate::notes::job_document(&replica, &read).await.err(),
        Some(crate::notes::Error::Denied)
    );
    let stale: Vec<(Uuid, i64)> = sqlx::query_scalar::<_, sqlx::types::Json<Vec<(Uuid, i64)>>>(
        "SELECT recalled FROM queue_runs WHERE id=$1",
    )
    .bind(read.id)
    .fetch_one(&p.app.db)
    .await?
    .0;
    assert_eq!(stale.len(), 1);
    seed(&p, "Goembed has moved.").await?;
    p.step(Stage::Send).await?;
    assert!(p.slack.sent.lock().unwrap().is_empty());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn smart_scope_and_storage_failure(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    seed(&p, "Goembed lives in sample-api.").await?;
    p.post(
        "/api/settings/activate",
        json!({"channel":"C3","revision":workspace(&p.app).await?.revision}),
    )
    .await?;
    let mut other = question(1, "U2", "Where is Goembed?");
    other.channel = "C3".into();
    p.providers.choices.lock().unwrap().extend([
        smart_reply("Unknown"),
        smart_reply("SILENT"),
        smart_reply("No live result."),
    ]);
    assert!(queue::admit(&p.app, &other).await?);
    p.step(Stage::Read).await?;
    p.step(Stage::Send).await?;
    sqlx::query("UPDATE channel_settings SET reply_mode='smart' WHERE channel='C1'")
        .execute(&p.app.db)
        .await?;
    assert!(queue::admit(&p.app, &question(2, "U2", "Where is Goembed?")).await?);
    p.step(Stage::Read).await?;
    sqlx::query("ALTER TABLE memory_documents RENAME TO unavailable_memory")
        .execute(&p.app.db)
        .await?;
    p.ask(3, "U2", "Where is Goembed?").await?;
    let prompts = p.providers.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 3);
    assert!(!prompts[0].to_string().contains("sample-api"));
    assert!(prompts[1].to_string().contains("sample-api"));
    assert!(prompts[1]["tools"].is_null());
    assert!(!prompts[2].to_string().contains("sample-api"));
    assert_eq!(p.slack.sent.lock().unwrap().len(), 2);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn smart_clarification_and_short_reply(db: PgPool) -> Result<()> {
    // A write-capable plugin lets the router clarify instead of staying silent.
    let (p, _, _) = super::http::fixture_from(Pilot::fresh(db.clone()).await?, db).await?;
    sqlx::query("UPDATE channel_settings SET reply_mode='smart'")
        .execute(&p.app.db)
        .await?;
    for n in [1, 5] {
        if n == 5 {
            seed(&p, "Goembed lives in sample-api.").await?;
        }
        // Ambiguous wording exercises CLARIFY rather than the direct send shortcut.
        let mut event = question(
            n,
            "U2",
            "Maybe an email with my best Christmas wishes for Goembed?",
        );
        event.root = event.ts.clone();
        event.mention = false;
        p.providers.choices.lock().unwrap().extend([
            smart_reply("CLARIFY"),
            smart_reply("I can draft the Christmas greeting."),
        ]);
        assert!(queue::admit(&p.app, &event).await?);
        p.step(Stage::Read).await?;
        p.step(Stage::Send).await?;
        let row: (bool, i64, bool) = sqlx::query_as(
            "SELECT handoff_evidence,(SELECT count(*) FROM thread_turns WHERE run_id=r.id),
            recalled<>'[]' FROM queue_runs r WHERE ts=$1",
        )
        .bind(&event.ts)
        .fetch_one(&p.app.db)
        .await?;
        assert_eq!(row, (false, 1, n >= 5));
        let mut follow = question(n + 1, "U2", "you do it");
        follow.root = event.root;
        follow.ts = format!("300.{n:06}");
        assert!(queue::admit(&p.app, &follow).await?);
        p.step(Stage::Read).await?;
        p.step(Stage::Send).await?;
        let mut prompts = p.providers.prompts.lock().unwrap();
        assert_eq!(prompts.len(), 2);
        assert!(prompts[0]["tools"].is_null());
        assert!(prompts[1]["tools"].is_array());
        let messages = prompts[1]["messages"].to_string();
        assert!(
            messages.contains("you do it")
                && messages.contains("Christmas wishes")
                && messages.contains("Want me to take this one?")
                && messages.contains("Hoot")
        );
        prompts.clear();
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn channel_memory_turns_stay_in_the_thread_after_an_edit(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    seed(&p, "Checkout is in EU West.").await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("First confirmed answer."));
    p.ask(1, "U1", "Where is checkout?").await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Second confirmed answer."));
    p.ask(2, "U2", "What did they ask?").await?;
    {
        let prompts = p.providers.prompts.lock().unwrap();
        let request = prompts.last().unwrap();
        assert!(super::asked(request).starts_with("U2 at "));
        assert_eq!(
            super::earlier(request),
            [
                "U1 at 100.000001: Where is checkout?",
                "First confirmed answer."
            ]
        );
    }
    let mut next = question(3, "U3", "What happened?");
    next.mention = true;
    next.ts = "400.000003".into();
    assert!(queue::admit(&p.app, &next).await?);
    let job = p.take(Stage::Read).await?;
    let page = queue::history::read(&p.app, &job, None, 1, Some(1)).await?;
    assert_eq!(page.root.unwrap().actor, "U1");
    assert_eq!(page.turns.last().unwrap().1.actor, "U2");
    seed(&p, "Checkout moved.").await?;
    assert_eq!(queue::history(&p.app, &job).await?.len(), 2);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn the_thread_keeps_what_a_turn_read_until_someone_asks_to_forget(db: PgPool) -> Result<()> {
    let (p, _, requests) = super::http::fixture(db).await?;
    seed(&p, "# Team\nDeploys on Tuesdays.\nUses Redis.").await?;
    p.providers.choices.lock().unwrap().extend([
        batch(&[("http_fixture_detail", json!({"project":"p1","id":"r1"}))]),
        smart_reply("I checked the record."),
    ]);
    p.ask(1, "U1", "Check record r1").await?;
    let reads = requests.lock().unwrap().len();
    let (kept, waiting): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM thread_turns),
                (SELECT count(*) FROM queue_runs WHERE exchange IS NOT NULL)",
    )
    .fetch_one(&p.app.db)
    .await?;
    assert_eq!((kept, waiting), (1, 0));

    let last = || p.providers.prompts.lock().unwrap().last().unwrap().clone();
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Done."));
    p.ask(2, "U2", "What did we find?").await?;
    let wire = last();
    let messages = wire["messages"].as_array().unwrap();
    let call = messages
        .iter()
        .find(|m| m["tool_calls"][0]["id"] == "past_0_0")
        .unwrap();
    assert_eq!(
        call["tool_calls"][0]["function"]["name"],
        "http_fixture_detail"
    );
    assert!(messages.iter().any(|m| m["tool_call_id"] == "past_0_0"));
    assert_eq!(requests.lock().unwrap().len(), reads);
    seed(&p, "Record r1 is checked.").await?;
    // The edit is saved and the thread is still there.
    let reply = |text: &str| {
        p.providers
            .choices
            .lock()
            .unwrap()
            .push_back(smart_reply(text))
    };
    reply("Still here.");
    p.ask(4, "U1", "What did we check?").await?;
    let wire = last();
    assert!(wire.to_string().contains("Record r1 is checked."));
    let texts = super::earlier(&wire);
    assert!(
        texts
            .iter()
            .any(|text| text.starts_with("I checked the record.")),
        "{texts:?}"
    );

    // A thread that uses MEMORY.md is summarized like any other.
    let summarized: bool =
        sqlx::query_scalar("SELECT bool_or(summary_run IS NOT NULL) FROM queue_threads")
            .fetch_one(&p.app.db)
            .await?;
    assert!(summarized);

    let mut db = p.app.db.acquire().await?;
    queue::history::forget_channel(&p.app, &mut db, "C1").await?;
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM thread_turns")
        .fetch_one(&p.app.db)
        .await?;
    assert_eq!(left, 0);
    Ok(())
}
