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

#[test]
fn plain_memory_tool_arguments_have_no_address_or_entry_fields() {
    assert!(agent::valid_arguments("memory_read", "{}"));
    assert!(agent::valid_arguments(
        "memory_write",
        r#"{"revision":0,"markdown":""}"#
    ));
    assert!(agent::valid_arguments(
        "memory_append",
        r#"{"revision":1,"markdown":"New rule"}"#
    ));
    assert!(agent::valid_arguments(
        "memory_edit",
        r#"{"revision":1,"old":"x","new":""}"#
    ));
    assert!(!agent::valid_arguments(
        "memory_append",
        r#"{"revision":0,"markdown":""}"#
    ));
    for invalid in [
        r#"{"channel":"C3"}"#,
        r#"{"scope":"workspace"}"#,
        r#"{"id":"11111111-1111-4111-8111-111111111111"}"#,
        r#"{"revision":1}"#,
        "[]",
    ] {
        assert!(!agent::valid_arguments("memory_read", invalid), "{invalid}");
    }
    for retired in [
        "memory_save",
        "memory_list",
        "memory_search",
        "memory_delete",
        "memory_history",
    ] {
        assert!(!agent::valid_arguments(retired, "{}"));
    }
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn plain_memory_job_tools_save_only_what_the_requester_approves(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    seed(&p, "# Checkout\nUses Redis.").await?;
    p.providers.choices.lock().unwrap().extend([
        batch(&[("memory_read", json!({}))]),
        batch(&[(
            "memory_edit",
            json!({"revision":1,"old":"Redis","new":"Postgres"}),
        )]),
        smart_reply("I updated MEMORY.md."),
    ]);
    let draft = p
        .ask(1, "U1", "Edit MEMORY.md: replace Redis with Postgres.")
        .await?;
    {
        let prompts = p.providers.prompts.lock().unwrap();
        assert_eq!(prompts.len(), 3);
        for request in prompts.iter().take(2) {
            let tools = request["tools"].as_array().unwrap();
            assert!(tools.iter().any(|t| t["function"]["name"] == "memory_edit"));
        }
        assert!(prompts[1].to_string().contains("Uses Redis."));
        assert!(prompts[1].to_string().contains(crate::recall::QUOTED));
        // The model is told its change is only a draft.
        assert!(prompts[2].to_string().contains("Nothing has been saved."));
    }
    // The requester sees the exact lines, and nothing is written yet.
    let card = p.slack.sent.lock().unwrap().last().unwrap().3.clone();
    assert!(card.starts_with("Proposed action\nChange this channel’s MEMORY.md."));
    assert!(card.contains("\n- Uses Redis.\n+ Uses Postgres.\nOnly you can approve"));
    let scope = Scope::channel(&p.app, "C1").unwrap();
    let read = || async {
        let mut conn = p.app.db.acquire().await?;
        anyhow::Ok(scope.read(&p.app, &mut conn).await.unwrap())
    };
    assert_eq!(read().await?.markdown, "# Checkout\nUses Redis.");
    let proposal: Value = sqlx::query_scalar("SELECT proposal FROM queue_runs WHERE id=$1")
        .bind(draft)
        .fetch_one(&p.app.db)
        .await?;
    assert_eq!(proposal["action"]["Memory"]["revision"], 1);
    assert!(!proposal.to_string().contains("Postgres"));
    // Someone else cannot approve it.
    p.ask(2, "U2", &format!("confirm {draft}")).await?;
    assert_eq!(read().await?.revision, 1);
    p.ask(3, "U1", &format!("confirm {draft}")).await?;
    assert!(
        p.slack.updates.lock().unwrap().last().unwrap()["text"]
            .as_str()
            .unwrap()
            .starts_with("✅ MEMORY.md updated\nApproved by `@U1`")
    );
    let doc = read().await?;
    assert_eq!(doc.markdown, "# Checkout\nUses Postgres.");
    assert_eq!(doc.revision, 2);
    // The dashboard shows who approved the change and how it was made.
    let mut request = Request::get("/api/channels/C1/memory-changes").body(Body::empty())?;
    request.headers_mut().extend(p.headers.clone());
    let response = web::router(p.app.clone()).oneshot(request).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let history: Value = serde_json::from_slice(&to_bytes(response.into_body(), 64 * 1024).await?)?;
    assert_eq!(history["channel"], "C1");
    let changes = history["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 1, "{history}");
    assert_eq!(changes[0]["revision"], 2);
    assert_eq!(changes[0]["actor"], "U1");
    assert_eq!(changes[0]["source"], "approved_draft");
    assert_eq!(changes[0]["kind"], "edit");
    assert_eq!(changes[0]["bytes_before"], 22);
    assert_eq!(changes[0]["bytes_after"], 25);
    assert!(changes[0]["at"].is_string());
    assert!(!history.to_string().contains("Postgres"));
    p.providers.prompts.lock().unwrap().clear();
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Uses Postgres."));
    p.ask(4, "U2", "What is checkout using now?").await?;
    let prompts = p.providers.prompts.lock().unwrap();
    let prompt = prompts.last().unwrap();
    let wire = prompt["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|m| {
            let text = m["content"].as_str()?;
            crate::recall::is_envelope(text).then(|| serde_json::from_str::<Value>(text).unwrap())
        })
        .unwrap();
    assert_eq!(wire["markdown"], doc.markdown);
    Ok(())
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
    for (n, simulate_old_worker) in [(1, false), (3, true), (5, false), (7, true)] {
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
        if simulate_old_worker {
            sqlx::query("DELETE FROM thread_turns WHERE root=$1")
                .bind(&event.root)
                .execute(&p.app.db)
                .await?;
        }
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
                && messages.contains("Would you like me to take action")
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
        let input = super::asked(request);
        assert_eq!(input["current_speaker"], "U2");
        assert_eq!(input["untrusted_slack_thread"]["root"]["author"], "U1");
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

    // Another person follows up. The model sees the call and its result, and
    // an ordinary phrase is enough to draft a memory change from the thread.
    let last = || p.providers.prompts.lock().unwrap().last().unwrap().clone();
    p.providers.choices.lock().unwrap().extend([
        batch(&[("memory_read", json!({}))]),
        batch(&[(
            "memory_edit",
            json!({"revision":1,"old":"Uses Redis.","new":"Record r1 is checked."}),
        )]),
        smart_reply("Please approve the change."),
    ]);
    let draft = p.ask(2, "U2", "save what we found above to memory").await?;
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
    let card = p.slack.sent.lock().unwrap().last().unwrap().3.clone();
    assert!(card.contains("+ Record r1 is checked.") && !card.contains("also clears"));
    p.ask(3, "U2", &format!("confirm {draft}")).await?;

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

    // Forgetting says so on the card and clears every thread of the channel.
    p.providers.choices.lock().unwrap().extend([
        batch(&[("memory_read", json!({}))]),
        batch(&[(
            "memory_edit",
            json!({"revision":2,"old":"Deploys on Tuesdays.\n","new":"","forget":true}),
        )]),
        smart_reply("Please approve the change."),
    ]);
    let draft = p.ask(5, "U1", "Forget when we deploy.").await?;
    let card = p.slack.sent.lock().unwrap().last().unwrap().3.clone();
    assert!(
        card.contains("Approving also clears what Hoot remembers of the threads"),
        "{card}"
    );
    p.ask(6, "U1", &format!("confirm {draft}")).await?;
    let updated = p.slack.updates.lock().unwrap().last().unwrap()["text"].clone();
    assert!(
        updated
            .as_str()
            .unwrap()
            .starts_with("✅ MEMORY.md updated"),
        "{updated}"
    );
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM thread_turns")
        .fetch_one(&p.app.db)
        .await?;
    assert_eq!(left, 0);
    reply("I don't know.");
    p.ask(7, "U1", "What did we check?").await?;
    let wire = last().to_string();
    assert!(!wire.contains("I checked the record.") && !wire.contains("Tuesdays"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_drafted_memory_change_is_refused_once_the_document_moved_on(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    seed(&p, "Deploys happen on Tuesdays.").await?;
    p.providers.choices.lock().unwrap().extend([
        batch(&[("memory_read", json!({}))]),
        batch(&[
            (
                "memory_append",
                json!({"revision":1,"markdown":"Releases need two reviews."}),
            ),
            (
                "memory_write",
                json!({"revision":1,"markdown":"A second change in the same turn."}),
            ),
        ]),
        smart_reply("Please approve the change."),
    ]);
    let draft = p
        .ask(1, "U1", "Remember that releases need two reviews.")
        .await?;
    let card = p.slack.sent.lock().unwrap().last().unwrap().3.clone();
    assert!(
        card.contains("\n+ Releases need two reviews.\nOnly you can approve"),
        "{card}"
    );
    // One card carries one change. The second was not drafted.
    assert!(!card.contains("second change"));
    assert!(
        p.providers.prompts.lock().unwrap()[2]
            .to_string()
            .contains("another_change_pending")
    );
    // Someone edits the document before the requester approves.
    seed(&p, "Deploys happen on Wednesdays.").await?;
    p.ask(2, "U1", &format!("confirm {draft}")).await?;
    assert!(
        p.slack.updates.lock().unwrap().last().unwrap()["text"]
            .as_str()
            .unwrap()
            .starts_with("Access or the proposal changed.")
    );
    let scope = Scope::channel(&p.app, "C1").unwrap();
    let mut conn = p.app.db.acquire().await?;
    let doc = scope.read(&p.app, &mut conn).await.unwrap();
    assert_eq!(doc.markdown, "Deploys happen on Wednesdays.");
    assert_eq!(doc.revision, 2);
    let recorded: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_changes")
        .fetch_one(&p.app.db)
        .await?;
    assert_eq!(recorded, 0);
    // A scheduled or watch run can neither draft nor approve a change.
    let mut job = another_thread(&p, 3).await?;
    job.text = "Remember that every write is approved.".into();
    for scheduled in [true, false] {
        job.scheduled = scheduled;
        job.watch_parent = (!scheduled).then(Uuid::new_v4);
        assert!(!crate::notes::can_write_job(&job));
        let change = Change::Append("Every write is approved.");
        assert!(matches!(
            crate::notes::draft::preview(&p.app, &job, 2, change, false).await,
            Err(crate::notes::Error::Denied)
        ));
        let target: Value =
            sqlx::query_scalar("SELECT proposal->'target' FROM queue_runs WHERE id=$1")
                .bind(draft)
                .fetch_one(&p.app.db)
                .await?;
        assert_eq!(
            crate::notes::draft::confirm(&p.app, &job, &target)
                .await
                .err(),
            Some(crate::notes::Error::Denied)
        );
    }
    Ok(())
}
