//! Retired mockups end to end. No run is offered a page tool, a stale page
//! call never renders, a requested mockup is answered in text, and a version
//! saved before the upgrade stays downloadable without being rendered again.
use super::*;
use crate::visuals::tests::{RULECHECK, payload};

const ASK: &str = "Draw a diagram of the Rulecheck pipeline";
const PAGE_TOOLS: [&str; 3] = [
    "artifact_create_html",
    "artifact_render_png",
    "artifact_revise",
];

fn click(kind: &str, handle: &str, user: &str, message: &str, trigger: &str) -> Value {
    let mut p = payload(kind, handle, user, message);
    p["trigger_id"] = json!(trigger);
    json!({"type":"interactive","envelope_id":format!("env-{trigger}"),"payload":p})
}

fn offered(request: &Value, name: &str) -> bool {
    request["tools"]
        .as_array()
        .is_some_and(|tools| tools.iter().any(|t| t["function"]["name"] == name))
}

impl Pilot {
    async fn mention(&self, n: u32, actor: &str, text: &str) -> Result<()> {
        let mut event = question(n, actor, text);
        event.mention = true;
        assert!(queue::admit(&self.app, &event).await?);
        self.step(Stage::Read).await?;
        self.step(Stage::Send).await
    }
    fn posted(&self) -> Vec<Value> {
        self.slack
            .visuals
            .lock()
            .unwrap()
            .iter()
            .map(|v| v.2.clone())
            .collect()
    }
    async fn notices(&self, count: usize) -> Vec<String> {
        // Denials are acknowledged first and the notice follows.
        for _ in 0..100 {
            if self.slack.ephemerals.lock().unwrap().len() >= count {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let notices = self.slack.ephemerals.lock().unwrap();
        assert_eq!(notices.len(), count);
        notices.iter().map(|n| n.2.clone()).collect()
    }
    async fn idle(&self) -> Result<()> {
        assert!(queue::claim(&self.app).await?.is_none());
        Ok(())
    }
    fn never_offered_page_tools(&self) {
        let prompts = self.providers.prompts.lock().unwrap();
        assert!(!prompts.is_empty());
        for name in PAGE_TOOLS {
            assert!(!prompts.iter().any(|r| offered(r, name)), "{name}");
        }
    }
}

/// Store a mockup version the way Hoot saved one before mockups were
/// retired, for the run with `ts`. With `uploaded`, its PNG already reached
/// Slack. Returns the version's button handle.
async fn saved_mockup(p: &Pilot, ts: &str, uploaded: bool) -> Result<String> {
    let id = uuid::Uuid::new_v4();
    let handle = crate::visuals::handle();
    let source = json!({"request":ASK,"html":RULECHECK,"css":"","screen":"diagram"});
    let source = crate::visuals::seal(&p.app.config, id, "source", source.to_string().as_bytes())?;
    let png = crate::visuals::seal(&p.app.config, id, "png", b"\x89PNG\r\n\x1a\nmockup")?;
    let inserted = sqlx::query(
        "INSERT INTO visual_artifacts(id,handle,run_id,team_id,generation,channel,root,
           scope_revision,actor,version,key_id,source,png,title,caption,alt_text,file_id,kind)
         SELECT $1,$2,r.id,r.team_id,r.generation,r.channel,r.root,r.scope_revision,r.actor,
           1,$3,$4,$5,'Rulecheck pipeline','Here is the Rulecheck pipeline.',
           'Rulecheck pipeline. 4 sections: Load rules, Scan repository, Cross-file checks, Report.',
           $6,'mockup'
         FROM queue_runs r WHERE r.ts=$7",
    )
    .bind(id)
    .bind(&handle)
    .bind(&p.app.config.key_id)
    .bind(source)
    .bind(png)
    .bind(uploaded.then_some("F0MOCKUP"))
    .bind(ts)
    .execute(&p.app.db)
    .await?;
    assert_eq!(inserted.rows_affected(), 1);
    Ok(handle)
}

async fn versions(p: &Pilot) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT count(*) FROM visual_artifacts")
        .fetch_one(&p.app.db)
        .await?)
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn no_run_is_offered_page_tools_and_a_stale_page_call_never_renders(
    db: PgPool,
) -> Result<()> {
    let p = Pilot::new(db).await?;
    // A channel saved with the retired Mockups switch on gets nothing more.
    sqlx::query("UPDATE channel_settings SET mockups=true")
        .execute(&p.app.db)
        .await?;
    // A model replaying an older transcript still calls the page tools.
    p.providers.choices.lock().unwrap().extend([
        batch(&[
            ("artifact_create_html", json!({"html":RULECHECK})),
            ("artifact_render_png", json!({})),
        ]),
        smart_reply("Rulecheck loads rules, scans the repository and reports."),
    ]);
    p.mention(1, "U1", ASK).await?;
    p.never_offered_page_tools();
    assert!(p.posted().is_empty());
    assert!(p.slack.files.lock().unwrap().is_empty());
    assert_eq!(versions(&p).await?, 0);
    let sent = p.slack.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert!(!crate::artifacts::has_markup(&sent[0].3));
    // No mockup decision was made or recorded.
    let decisions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE operation='Mockup'")
            .fetch_one(&p.app.db)
            .await?;
    assert_eq!(decisions, 0);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_requested_mockup_is_answered_in_text_and_never_pastes_markup(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    let raw = "```html\n<main>Mock placeholder</main>\n```";
    let described = "The issues screen has a filter bar above a list of issues.";
    p.providers.choices.lock().unwrap().extend([
        smart_reply(raw),
        smart_reply(described),
        smart_reply(raw),
    ]);
    p.mention(1, "U1", "Make me an HTML mock of the issues screen")
        .await?;
    p.mention(2, "U1", "Mock up the issues screen").await?;
    p.mention(3, "U1", "Show me the code for my HTML mock")
        .await?;
    p.never_offered_page_tools();
    assert!(p.posted().is_empty());
    assert!(p.slack.files.lock().unwrap().is_empty());
    let sent = p.slack.sent.lock().unwrap();
    assert_eq!(sent.len(), 3);
    // Pasted markup for a mockup is replaced by the offer of a text version.
    assert_eq!(sent[0].3, crate::visuals::MOCKUPS_RETIRED);
    assert!(!sent[0].3.contains("Mock placeholder"));
    // A text answer to the same request is posted as written.
    assert_eq!(sent[1].3, described);
    // Asking for the source is not a mockup request.
    assert!(sent[2].3.contains("Mock placeholder"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn technical_answers_keep_inline_markup(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    let answers = [
        (
            "Why does React render twice?",
            "The `<div>` renders twice in development.",
        ),
        (
            "Why did our Docker image fail?",
            "The `<img>` source is missing.",
        ),
    ];
    for (i, (question, answer)) in answers.into_iter().enumerate() {
        p.providers
            .choices
            .lock()
            .unwrap()
            .push_back(smart_reply(answer));
        p.mention(i as u32 + 1, "U1", question).await?;
        assert_eq!(p.slack.sent.lock().unwrap()[i].3, answer);
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_mockup_saved_before_the_upgrade_stays_downloadable_and_is_never_rendered_again(
    db: PgPool,
) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Here is the Rulecheck pipeline."));
    p.mention(1, "U1", ASK).await?;
    let handle = saved_mockup(&p, "100.000001", true).await?;
    let message = "200.000001";
    let prompts = p.providers.prompts.lock().unwrap().len();

    // Download HTML: the same sanitized static file as before, privately.
    let download = click(crate::visuals::DOWNLOAD, &handle, "U1", message, "1.1.a");
    slack::commit(&p.app, &download).await?;
    slack::commit(&p.app, &download).await?; // Slack redelivery
    p.step(Stage::Read).await?;
    p.idle().await?;
    {
        let direct = p.slack.direct.lock().unwrap();
        assert_eq!(direct.len(), 1);
        assert_eq!(direct[0].0, "U1");
        assert_eq!(direct[0].1, "visual-v1.html");
        let doc = std::str::from_utf8(&direct[0].2)?;
        assert!(doc.contains("default-src 'none'") && doc.contains(RULECHECK));
        assert!(!doc.contains("<script"));
    }

    // Regenerate: told privately that the version cannot be rendered again.
    // No model request, no new version and nothing in the thread.
    slack::commit(
        &p.app,
        &click(crate::visuals::REGENERATE, &handle, "U1", message, "2.1.a"),
    )
    .await?;
    p.step(Stage::Read).await?;
    p.idle().await?;
    let notices = p.notices(1).await;
    assert!(notices[0].starts_with("Hoot no longer renders mockups"));
    assert_eq!(p.providers.prompts.lock().unwrap().len(), prompts);
    assert_eq!(versions(&p).await?, 1);
    assert!(p.posted().is_empty());
    assert_eq!(p.slack.sent.lock().unwrap().len(), 1);

    // The buttons still belong to the requester alone.
    slack::commit(
        &p.app,
        &click(crate::visuals::DOWNLOAD, &handle, "U2", message, "3.1.a"),
    )
    .await?;
    p.idle().await?;
    assert!(p.notices(2).await[1].starts_with("Only the person who asked"));

    // Changed grants make the version stale, as before.
    sqlx::query("UPDATE channel_settings SET scope_revision=scope_revision+1")
        .execute(&p.app.db)
        .await?;
    slack::commit(
        &p.app,
        &click(crate::visuals::DOWNLOAD, &handle, "U1", message, "4.1.a"),
    )
    .await?;
    p.idle().await?;
    assert!(p.notices(3).await[2].starts_with("This visual expired"));
    assert_eq!(p.slack.direct.lock().unwrap().len(), 1);
    Ok(())
}

// A run whose read stage saved a mockup before the upgrade, and whose send
// stage runs on the new binary, still posts the stored picture once. Nothing
// renders it again.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_mockup_pending_delivery_at_the_upgrade_is_posted_once(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Here is the Rulecheck pipeline."));
    let mut event = question(1, "U1", ASK);
    event.mention = true;
    assert!(queue::admit(&p.app, &event).await?);
    p.step(Stage::Read).await?;
    saved_mockup(&p, "100.000001", false).await?;
    p.step(Stage::Send).await?;
    p.idle().await?;
    assert_eq!(p.slack.files.lock().unwrap().len(), 1);
    let posts = p.posted();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0]["thread_ts"], "100.000001");
    assert_eq!(
        posts[0]["blocks"][1]["alt_text"],
        "Rulecheck pipeline. 4 sections: Load rules, Scan repository, Cross-file checks, Report."
    );
    assert!(!crate::artifacts::has_markup(&posts[0].to_string()));
    // The fake records the visual post's caption as the one message sent.
    assert_eq!(p.slack.sent.lock().unwrap().len(), 1);
    let stage: String = sqlx::query_scalar("SELECT stage FROM queue_runs WHERE ts='100.000001'")
        .fetch_one(&p.app.db)
        .await?;
    assert_eq!(stage, "sent");
    Ok(())
}

// Upgrades from every saved combination of the retired switches: none of
// them offers a retired tool or runs one, and ordinary answers still post.
// The columns stay in place, so an older release still reads them after a
// rollback.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn no_saved_combination_of_the_retired_switches_offers_a_retired_tool(
    db: PgPool,
) -> Result<()> {
    let p = Pilot::new(db).await?;
    let combinations = [(false, false), (true, false), (false, true), (true, true)];
    for (n, (checks, mockups)) in combinations.into_iter().enumerate() {
        sqlx::query("UPDATE channel_settings SET quick_checks=$1, mockups=$2")
            .bind(checks)
            .bind(mockups)
            .execute(&p.app.db)
            .await?;
        let asked = p.providers.prompts.lock().unwrap().len();
        let answer = format!("Answer {n}");
        p.providers.choices.lock().unwrap().extend([
            batch(&[
                (
                    "check_run",
                    json!({"script":"return 6 * 7","input":"{\"a\":1}"}),
                ),
                ("artifact_create_html", json!({"html":RULECHECK})),
            ]),
            smart_reply(&answer),
        ]);
        p.mention(n as u32 + 1, "U1", ASK).await?;
        let prompts = p.providers.prompts.lock().unwrap();
        for name in PAGE_TOOLS.into_iter().chain(["check_run"]) {
            assert!(
                !prompts[asked..].iter().any(|r| offered(r, name)),
                "{name} with quick_checks={checks} mockups={mockups}"
            );
        }
        drop(prompts);
        let sent = p.slack.sent.lock().unwrap();
        assert!(!crate::artifacts::has_markup(&sent.last().unwrap().3));
    }
    assert!(p.posted().is_empty());
    assert_eq!(versions(&p).await?, 0);
    let decisions: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE operation IN ('QuickCheck','Mockup')",
    )
    .fetch_one(&p.app.db)
    .await?;
    assert_eq!(decisions, 0);
    let saved: (bool, bool) =
        sqlx::query_as("SELECT quick_checks, mockups FROM channel_settings WHERE channel='C1'")
            .fetch_one(&p.app.db)
            .await?;
    assert_eq!(saved, (true, true));
    Ok(())
}
