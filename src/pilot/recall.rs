use super::*;
use crate::notes::{Change, Scope};
use crate::worker::{MEMORY_FORGOT, MEMORY_SAVED};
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
async fn plain_memory_job_tools_save_what_a_person_asks_for_without_a_card(
    db: PgPool,
) -> Result<()> {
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
    let run = p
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
        // The model gets the new revision, and the next request the new text.
        let last = prompts[2].to_string();
        assert!(last.contains(r#"\"revision\":2,\"saved\":true"#), "{last}");
        assert!(last.contains("Uses Postgres."));
    }
    // No card. The answer in the thread says that the document changed.
    let answer = p.slack.sent.lock().unwrap().last().unwrap().3.clone();
    assert!(
        answer.starts_with("I updated MEMORY.md.") && answer.ends_with(MEMORY_SAVED.trim_start()),
        "{answer}"
    );
    let proposal: Option<Value> = sqlx::query_scalar("SELECT proposal FROM queue_runs WHERE id=$1")
        .bind(run)
        .fetch_one(&p.app.db)
        .await?;
    assert!(proposal.is_none());
    let scope = Scope::channel(&p.app, "C1").unwrap();
    let read = || async {
        let mut conn = p.app.db.acquire().await?;
        anyhow::Ok(scope.read(&p.app, &mut conn).await.unwrap())
    };
    let doc = read().await?;
    assert_eq!(doc.markdown, "# Checkout\nUses Postgres.");
    assert_eq!(doc.revision, 2);
    // The dashboard shows who asked for the change and how it was made.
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
    assert_eq!(changes[0]["source"], "slack");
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

    // Another person follows up. The model sees the call and its result, and
    // an ordinary phrase is enough to save a memory change from the thread.
    let last = || p.providers.prompts.lock().unwrap().last().unwrap().clone();
    p.providers.choices.lock().unwrap().extend([
        batch(&[("memory_read", json!({}))]),
        batch(&[(
            "memory_edit",
            json!({"revision":1,"old":"Uses Redis.","new":"Record r1 is checked."}),
        )]),
        smart_reply("Done."),
    ]);
    p.ask(2, "U2", "save what we found above to memory").await?;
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
    let answer = p.slack.sent.lock().unwrap().last().unwrap().3.clone();
    assert_eq!(answer, format!("Done.{MEMORY_SAVED}"));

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

    // Forgetting says so in the answer and clears every thread of the channel.
    p.providers.choices.lock().unwrap().extend([
        batch(&[("memory_read", json!({}))]),
        batch(&[(
            "memory_edit",
            json!({"revision":2,"old":"Deploys on Tuesdays.\n","new":"","forget":true}),
        )]),
        smart_reply("Forgotten."),
    ]);
    p.ask(5, "U1", "Forget when we deploy.").await?;
    let answer = p.slack.sent.lock().unwrap().last().unwrap().3.clone();
    assert_eq!(answer, format!("Forgotten.{MEMORY_FORGOT}"));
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
async fn a_memory_change_needs_the_current_document_and_a_person(db: PgPool) -> Result<()> {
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
                json!({"revision":1,"markdown":"Written over the first change."}),
            ),
        ]),
        smart_reply("Saved."),
    ]);
    p.ask(1, "U1", "Remember that releases need two reviews.")
        .await?;
    // The second change was made from the text before the first one.
    assert!(
        p.providers.prompts.lock().unwrap()[2]
            .to_string()
            .contains("stale_revision_or_ambiguous_text")
    );
    let scope = Scope::channel(&p.app, "C1").unwrap();
    let mut conn = p.app.db.acquire().await?;
    let doc = scope.read(&p.app, &mut conn).await.unwrap();
    assert_eq!(
        doc.markdown,
        "Deploys happen on Tuesdays.\nReleases need two reviews."
    );
    assert_eq!(doc.revision, 2);
    // A scheduled, watch, native MCP or edited run changes nothing.
    let mut job = another_thread(&p, 3).await?;
    job.text = "Remember that every write is approved.".into();
    let restricted = [
        Job {
            scheduled: true,
            ..job.clone()
        },
        Job {
            watch_parent: Some(Uuid::new_v4()),
            ..job.clone()
        },
        Job {
            mcp_ticket: Some(Uuid::new_v4()),
            ..job.clone()
        },
        Job {
            edit_of: Some(Uuid::new_v4()),
            ..job.clone()
        },
    ];
    for job in restricted {
        assert!(!crate::notes::can_write_job(&job));
        let change = Change::Append("Every write is approved.");
        assert!(matches!(
            crate::notes::agent::save(&p.app, &job, 2, change, false).await,
            Err(crate::notes::Error::Denied)
        ));
    }
    p.slack.external.store(true, Ordering::Relaxed);
    let elsewhere = Job {
        audience: Default::default(),
        ..job
    };
    assert!(crate::notes::can_write_job(&elsewhere));
    let change = Change::Append("Every write is approved.");
    assert!(matches!(
        crate::notes::agent::save(&p.app, &elsewhere, 2, change, false).await,
        Err(crate::notes::Error::Denied)
    ));
    p.slack.external.store(false, Ordering::Relaxed);
    let recorded: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_changes")
        .fetch_one(&p.app.db)
        .await?;
    assert_eq!(recorded, 1);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_pet_detail_stays_in_the_thread_until_someone_asks_to_share_it(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    let answer = || p.slack.sent.lock().unwrap().last().unwrap().3.clone();
    let saves = || async {
        anyhow::Ok(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM memory_changes")
                .fetch_one(&p.app.db)
                .await?,
        )
    };
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Biscuit sounds lovely. I'll remember that."));
    p.ask(1, "U1", "Our dog Biscuit naps under my desk.")
        .await?;
    {
        let prompts = p.providers.prompts.lock().unwrap();
        let first = prompts[0].to_string();
        assert!(first.contains("Thread recall is this thread's earlier turns"));
        assert!(first.contains("without repeating the detail"));
        assert!(first.contains("everyone who uses Hoot in this channel can read it"));
    }
    assert!(answer().ends_with("Hoot didn’t change channel memory in this turn."));
    assert!(!answer().contains('✅'));
    assert_eq!(saves().await?, 0);

    p.providers.choices.lock().unwrap().push_back(smart_reply(
        "Should I add that to this channel's shared memory, which everyone here can read? A direct message to me keeps a private note instead.",
    ));
    p.ask(2, "U1", "Can you keep that about my dog?").await?;
    assert!(!answer().contains('✅'));
    assert_eq!(saves().await?, 0);

    p.providers.choices.lock().unwrap().extend([
        batch(&[("memory_read", json!({}))]),
        batch(&[(
            "memory_append",
            json!({"revision":0,"markdown":"Biscuit is the office dog."}),
        )]),
        smart_reply("Added."),
    ]);
    p.ask(
        3,
        "U1",
        "Yes, add Biscuit as the office dog to channel memory.",
    )
    .await?;
    assert_eq!(answer(), format!("Added.{MEMORY_SAVED}"));
    assert_eq!(saves().await?, 1);
    assert!(
        p.providers
            .prompts
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .to_string()
            .contains(r#"\"audience\":\"channel\""#)
    );

    p.providers.choices.lock().unwrap().extend([
        batch(&[(
            "memory_append",
            json!({"revision":0,"markdown":"Biscuit likes carrots."}),
        )]),
        smart_reply("Saved."),
    ]);
    p.ask(
        4,
        "U1",
        "Also add to channel memory that Biscuit likes carrots.",
    )
    .await?;
    assert!(answer().ends_with("Hoot didn’t change channel memory in this turn."));
    assert!(!answer().contains('✅'));
    assert_eq!(saves().await?, 1);

    let mut dm = super::question(5, "U2", "Remember that my dog Pepper is shy");
    dm.channel = "D1".into();
    let private = crate::notes::direct_message(&p.app, &dm).await?.unwrap();
    assert!(private.contains("Only you can read it"));
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Biscuit is the office dog."));
    p.ask(6, "U2", "Which dogs do we know about?").await?;
    assert!(
        !p.providers
            .prompts
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .to_string()
            .contains("Pepper")
    );
    for path in ["/api/memory/channels", "/api/channels/C1/memory-document"] {
        let mut request = Request::get(path).body(Body::empty())?;
        request.headers_mut().extend(p.headers.clone());
        let response = web::router(p.app.clone()).oneshot(request).await?;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 64 * 1024).await?;
        let body = String::from_utf8(body.to_vec())?;
        assert!(body.contains("C1") && !body.contains("Pepper"), "{body}");
    }
    Ok(())
}
