//! Requested visuals end to end: Rig tools, queue, Slack delivery and buttons.
use super::*;
use crate::visuals::tests::{RULECHECK, payload};
use std::sync::atomic::AtomicBool;

const ASK: &str = "Draw a diagram of the Rulecheck pipeline";

/// The team policy, with a switch that revokes the Upload operation.
struct Switchable {
    deny_upload: Arc<AtomicBool>,
}
impl crate::AccessPolicy for Switchable {
    fn decide(&self, w: &Workspace, r: &AccessRequest<'_>) -> Decision {
        let mut d = crate::TeamPolicy.decide(w, r);
        if r.operation == Operation::Upload && self.deny_upload.load(Ordering::Relaxed) {
            d.allowed = false;
            d.reason = "target";
        }
        d
    }
}

fn draw(caption: &str) -> [Value; 2] {
    [
        batch(&[
            ("artifact_create_html", json!({"html":RULECHECK})),
            ("artifact_render_png", json!({})),
        ]),
        smart_reply(caption),
    ]
}

fn click(kind: &str, handle: &str, user: &str, message: &str, trigger: &str) -> Value {
    let mut p = payload(kind, handle, user, message);
    p["trigger_id"] = json!(trigger);
    json!({"type":"interactive","envelope_id":format!("env-{trigger}"),"payload":p})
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
}

fn handle_of(body: &Value) -> String {
    body["blocks"][3]["elements"][0]["value"]
        .as_str()
        .unwrap()
        .into()
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn requested_diagram_posts_one_threaded_png_with_working_buttons(db: PgPool) -> Result<()> {
    let mut p = Pilot::new(db).await?;
    let deny_upload = Arc::new(AtomicBool::new(false));
    p.app.policy = Arc::new(Switchable {
        deny_upload: deny_upload.clone(),
    });
    p.connected().await?;

    // 1. One render, one private upload and one threaded post. The first
    // post's outcome is uncertain and is reconciled without a second post.
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend(draw("Here is the Rulecheck pipeline."));
    let mut event = question(1, "U1", ASK);
    event.mention = true;
    assert!(queue::admit(&p.app, &event).await?);
    p.step(Stage::Read).await?;
    p.slack.lost.store(true, Ordering::Relaxed);
    p.step(Stage::Send).await?;
    sqlx::query("UPDATE queue_runs SET ready_at=now()")
        .execute(&p.app.db)
        .await?;
    p.step(Stage::Reconcile).await?;
    p.idle().await?;
    assert_eq!(p.renderer.calls.load(Ordering::Relaxed), 1);
    assert_eq!(p.slack.files.lock().unwrap().len(), 1);
    let posts = p.posted();
    assert_eq!(posts.len(), 1);
    let first = &posts[0];
    assert_eq!(first["thread_ts"], "100.000001");
    assert_eq!(first["channel"], "C1");
    assert_eq!(
        first["blocks"][1]["alt_text"],
        "Rulecheck pipeline. 4 sections: Load rules, Scan repository, Cross-file checks, Report."
    );
    assert_eq!(
        first["blocks"][0]["text"]["text"],
        "Here is the Rulecheck pipeline."
    );
    assert!(!crate::artifacts::has_markup(&first.to_string()));
    let (proposal, answer, stage): (Option<Value>, String, String) =
        sqlx::query_as("SELECT proposal, answer, stage FROM queue_runs WHERE ts='100.000001'")
            .fetch_one(&p.app.db)
            .await?;
    assert!(proposal.is_none());
    assert_eq!(answer, "Here is the Rulecheck pipeline.");
    assert_eq!(stage, "sent");
    // Only sealed bytes at rest.
    let (source, png): (Vec<u8>, Vec<u8>) =
        sqlx::query_as("SELECT source, png FROM visual_artifacts")
            .fetch_one(&p.app.db)
            .await?;
    assert!(!source.windows(9).any(|w| w == b"Rulecheck"));
    assert!(!png.starts_with(b"\x89PNG"));
    let first_handle = handle_of(first);
    let message = "200.000001";
    {
        let sent = p.slack.sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert!(!sent.iter().any(|s| s.3.contains("Proposed action")));
    }

    // 2. Download HTML: a private file for the requester, no thread post.
    slack::commit(
        &p.app,
        &click(
            crate::visuals::DOWNLOAD,
            &first_handle,
            "U1",
            message,
            "1.1.a",
        ),
    )
    .await?;
    slack::commit(
        &p.app,
        &click(
            crate::visuals::DOWNLOAD,
            &first_handle,
            "U1",
            message,
            "1.1.a",
        ),
    )
    .await?;
    p.step(Stage::Read).await?;
    p.idle().await?;
    {
        let direct = p.slack.direct.lock().unwrap();
        assert_eq!(direct.len(), 1);
        assert_eq!(direct[0].0, "U1");
        assert_eq!(direct[0].1, "visual-v1.html");
        let doc = std::str::from_utf8(&direct[0].2)?;
        assert!(doc.contains("default-src 'none'") && doc.contains(RULECHECK));
    }
    assert_eq!(p.slack.sent.lock().unwrap().len(), 1);

    // 3. Someone else, another message and another thread are refused.
    slack::commit(
        &p.app,
        &click(
            crate::visuals::DOWNLOAD,
            &first_handle,
            "U2",
            message,
            "2.1.a",
        ),
    )
    .await?;
    slack::commit(
        &p.app,
        &click(
            crate::visuals::REGENERATE,
            &first_handle,
            "U2",
            message,
            "2.1.b",
        ),
    )
    .await?;
    slack::commit(
        &p.app,
        &click(
            crate::visuals::DOWNLOAD,
            &first_handle,
            "U1",
            "999.000001",
            "2.1.c",
        ),
    )
    .await?;
    let mut other_thread = click(
        crate::visuals::DOWNLOAD,
        &first_handle,
        "U1",
        message,
        "2.1.d",
    );
    other_thread["payload"]["container"]["thread_ts"] = json!("300.000001");
    slack::commit(&p.app, &other_thread).await?;
    p.idle().await?;
    let mut notices = p.notices(4).await;
    notices.sort();
    assert!(notices[0].starts_with("Only the person who asked"));
    assert!(notices[1].starts_with("Only the person who asked"));
    assert_eq!(notices[2], "That button doesn’t belong to this thread.");
    assert_eq!(notices[3], "That button doesn’t belong to this thread.");

    // 4. Regenerate: a new version from the original request, same thread.
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend(draw("Version two of the pipeline."));
    let regen = click(
        crate::visuals::REGENERATE,
        &first_handle,
        "U1",
        message,
        "3.1.a",
    );
    slack::commit(&p.app, &regen).await?;
    slack::commit(&p.app, &regen).await?; // Slack redelivery
    p.step(Stage::Read).await?;
    p.step(Stage::Send).await?;
    p.idle().await?;
    assert_eq!(p.renderer.calls.load(Ordering::Relaxed), 2);
    let posts = p.posted();
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[1]["thread_ts"], "100.000001");
    assert_eq!(
        posts[1]["blocks"][2]["elements"][0]["text"],
        "Version 2 · PNG rendered from static HTML"
    );
    let second_handle = handle_of(&posts[1]);
    assert_ne!(second_handle, first_handle);
    let prompt = p
        .providers
        .prompts
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .to_string();
    assert!(prompt.contains(ASK));
    assert!(!prompt.contains("visual regenerate"));
    let versions: Vec<(i32, bool)> =
        sqlx::query_as("SELECT version, parent IS NOT NULL FROM visual_artifacts ORDER BY version")
            .fetch_all(&p.app.db)
            .await?;
    assert_eq!(versions, [(1, false), (2, true)]);
    // A second click on the older version is stale, not a third version.
    slack::commit(
        &p.app,
        &click(
            crate::visuals::REGENERATE,
            &first_handle,
            "U1",
            message,
            "3.1.b",
        ),
    )
    .await?;
    p.idle().await?;
    assert!(p.notices(5).await[4].starts_with("A newer version"));

    // 5. Revocation: membership, then the upload permission itself.
    let second_message = "200.000002";
    p.slack.external.store(true, Ordering::Relaxed);
    slack::commit(
        &p.app,
        &click(
            crate::visuals::REGENERATE,
            &second_handle,
            "U1",
            second_message,
            "4.1.a",
        ),
    )
    .await?;
    p.idle().await?;
    p.slack.external.store(false, Ordering::Relaxed);
    deny_upload.store(true, Ordering::Relaxed);
    slack::commit(
        &p.app,
        &click(
            crate::visuals::DOWNLOAD,
            &second_handle,
            "U1",
            second_message,
            "4.1.b",
        ),
    )
    .await?;
    sqlx::query("UPDATE queue_runs SET ready_at=now()")
        .execute(&p.app.db)
        .await?;
    if let Some(job) = queue::claim(&p.app).await? {
        worker::process(&p.app, &job).await?;
    }
    p.idle().await?;
    deny_upload.store(false, Ordering::Relaxed);
    assert_eq!(p.slack.direct.lock().unwrap().len(), 1);

    // 6. Missing files:write explains the problem instead of posting.
    p.slack.missing_files_scope.store(true, Ordering::Relaxed);
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend(draw("Rulecheck checks files against rules."));
    p.mention(2, "U1", ASK).await?;
    p.slack.missing_files_scope.store(false, Ordering::Relaxed);
    assert_eq!(p.posted().len(), 2);
    let missing = p.slack.sent.lock().unwrap().last().unwrap().3.clone();
    assert!(missing.contains("files:write"));
    assert!(missing.contains("Rulecheck checks files against rules."));
    assert!(missing.contains("```\n[Load rules]"));
    assert!(!crate::artifacts::has_markup(&missing));

    // 7. Renderer failure: a short explanation and no markup.
    p.renderer.fail.store(true, Ordering::Relaxed);
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend(draw("Rulecheck reports violations in CI."));
    p.mention(3, "U1", ASK).await?;
    p.renderer.fail.store(false, Ordering::Relaxed);
    let failed = p.slack.sent.lock().unwrap().last().unwrap().3.clone();
    assert!(failed.contains(crate::visuals::RENDER_FAILED));
    assert!(failed.contains("Rulecheck reports violations in CI."));
    assert!(failed.contains("[Load rules]\n  ↓\n[Scan repository]"));
    assert!(!crate::artifacts::has_markup(&failed));
    assert_eq!(p.posted().len(), 2);

    // 8. External mutations keep their approval.
    p.providers.choices.lock().unwrap().push_back(batch(&[(
        "linear_add_comment",
        json!({"identifier":"ENG-42","body":"Diagram posted"}),
    )]));
    p.mention(4, "U1", "Comment on ENG-42 that the diagram is posted")
        .await?;
    let last = p.slack.sent.lock().unwrap().last().unwrap().clone();
    assert!(last.3.starts_with("Proposed action"));
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT proposal IS NOT NULL FROM queue_runs WHERE id=$1")
            .bind(last.0)
            .fetch_one(&p.app.db)
            .await?
    );
    assert!(!p.providers.calls.lock().unwrap().iter().any(|c| c.1));

    // 9. Changed grants and expiry make every button stale.
    sqlx::query("UPDATE channel_settings SET scope_revision=scope_revision+1")
        .execute(&p.app.db)
        .await?;
    slack::commit(
        &p.app,
        &click(
            crate::visuals::DOWNLOAD,
            &second_handle,
            "U1",
            second_message,
            "5.1.a",
        ),
    )
    .await?;
    p.idle().await?;
    assert!(p.notices(6).await[5].starts_with("This visual expired"));
    // Four renders in total: two versions, the scope test and the failure.
    assert_eq!(p.renderer.calls.load(Ordering::Relaxed), 4);
    assert_eq!(p.slack.direct.lock().unwrap().len(), 1);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn ambient_posts_and_tool_data_never_render(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    sqlx::query("UPDATE workspace SET reply_mode='all'")
        .execute(&p.app.db)
        .await?;
    fixtures::activate_channel(&p.app).await;
    // A new root post that doesn't mention Hoot, even if it names a diagram.
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend(draw("Not rendered."));
    let mut ambient = question(1, "U1", ASK);
    ambient.mention = false;
    assert!(queue::admit(&p.app, &ambient).await?);
    p.step(Stage::Read).await?;
    p.step(Stage::Send).await?;
    // A mention without a visual request, steered by tool data.
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend(draw("Not rendered either."));
    p.mention(2, "U1", "Summarize the latest checkout errors")
        .await?;
    assert_eq!(p.renderer.calls.load(Ordering::Relaxed), 0);
    assert!(p.posted().is_empty());
    assert!(p.slack.files.lock().unwrap().is_empty());
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM visual_artifacts")
        .fetch_one(&p.app.db)
        .await?;
    assert_eq!(count, 0);
    // Model replies are posted as text and never carry the fragment.
    for post in p.slack.sent.lock().unwrap().iter() {
        assert!(!crate::artifacts::has_markup(&post.3));
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn explain_rulecheck_inline_then_render_one_corrected_png(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    p.renderer.fail.store(true, Ordering::Relaxed);
    p.slack.missing_files_scope.store(true, Ordering::Relaxed);
    let flow = "Rulecheck checks repository conventions.\n\n```\n[Rules] → [Scan] → [Report]\n```";
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply(flow));
    p.mention(1, "U1", "explain how Rulecheck works with a diagram")
        .await?;
    assert_eq!(p.renderer.calls.load(Ordering::Relaxed), 0);
    assert!(p.slack.files.lock().unwrap().is_empty());
    assert!(p.slack.sent.lock().unwrap()[0].3.contains(flow));

    p.renderer.fail.store(false, Ordering::Relaxed);
    p.slack.missing_files_scope.store(false, Ordering::Relaxed);
    assert!(!crate::agent::valid_arguments(
        "artifact_create_html",
        r#"{"html":"<svg>private</svg>"}"#
    ));
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend(draw("Rulecheck checks repository conventions."));
    p.mention(2, "U1", "Render the Rulecheck diagram as a PNG")
        .await?;
    assert_eq!(p.renderer.calls.load(Ordering::Relaxed), 1);
    assert_eq!(p.slack.files.lock().unwrap().len(), 1);
    assert_eq!(p.posted().len(), 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM queue_runs WHERE proposal IS NOT NULL")
            .fetch_one(&p.app.db)
            .await?,
        0
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn corrected_html_renders_only_the_valid_batch(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    let mut bad = batch(&[
        ("artifact_create_html", json!({"html":"<img>PLANTED-HTML"})),
        ("artifact_render_png", json!({})),
    ]);
    bad["message"]["tool_calls"][0]["id"] = json!("bad-html");
    bad["message"]["tool_calls"][1]["id"] = json!("bad-render");
    let [corrected, caption] = draw("Pipeline");
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend([bad, corrected, caption]);
    p.mention(1, "U1", "Render the Rulecheck diagram as a PNG")
        .await?;
    assert_eq!(p.renderer.calls.load(Ordering::Relaxed), 1);
    assert_eq!(p.posted().len(), 1);
    let prompts = p.providers.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 3);
    assert!(prompts[1].to_string().contains("unsupported_tag"));
    assert!(
        !prompts
            .iter()
            .any(|r| r.to_string().contains("PLANTED-HTML"))
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_mock_page_gets_layout_facts_and_posts_only_its_corrected_render(
    db: PgPool,
) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    *p.renderer.measures.lock().unwrap() = Some((600, 2000));
    let alt = "Sign-up screen with a heading, two fields and a button.";
    let rows = (1..=12)
        .map(|id| {
            format!(
                "<article class=\"sample\"><h2>Form section {id}</h2><label>Example field {id}</label><p>Helper copy for one synthetic account. This example has no network or external data.</p><button>Save example section {id}</button></article>"
            )
        })
        .collect::<String>();
    let html = format!(
        "<main class=\"card\"><h1>Sign up</h1><label>Email</label><p class=\"go\">Continue</p>{rows}</main>"
    );
    assert!(html.len() > 2_400);
    let page = |css: &str| {
        batch(&[
            (
                "artifact_create_html",
                json!({
                    "html":html,
                    "css":css,
                    "screen":"phone",
                    "alt":alt,
                }),
            ),
            ("artifact_render_png", json!({})),
        ])
    };
    let mut first = page(".card{width:600px;padding:16px}");
    first["message"]["tool_calls"][0]["id"] = json!("first-page");
    first["message"]["tool_calls"][1]["id"] = json!("first-render");
    let fixed = page(".card{padding:16px}@media (max-width:400px){.go{width:100%}}");
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend([first, fixed, smart_reply("Here is the sign-up screen.")]);
    p.mention(
        1,
        "U1",
        "Make me an HTML mock of a phone sign-up screen",
    )
    .await?;

    // Two renders, one upload and one post: only the corrected page is shown.
    assert_eq!(p.renderer.calls.load(Ordering::Relaxed), 2);
    assert_eq!(p.slack.files.lock().unwrap().len(), 1);
    let posts = p.posted();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0]["blocks"][1]["alt_text"], alt);
    assert!(!crate::artifacts::has_markup(&posts[0].to_string()));
    {
        // The model saw the layout facts of the first render, never the page.
        let prompts = p.providers.prompts.lock().unwrap();
        assert_eq!(prompts.len(), 3);
        let seen = prompts[1].to_string();
        assert!(seen.contains("overflows_sideways"));
        assert!(seen.contains("390x844"));
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM visual_artifacts")
            .fetch_one(&p.app.db)
            .await?,
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM queue_runs WHERE proposal IS NOT NULL")
            .fetch_one(&p.app.db)
            .await?,
        0
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn an_unrendered_html_mock_never_pastes_source_into_slack(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.connected().await?;
    let raw = "```html\n<main>Mock placeholder</main>\n```";
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend([smart_reply(raw), smart_reply(raw)]);
    p.mention(1, "U1", "Make me an HTML mock of the issues screen")
        .await?;
    p.mention(2, "U1", "Show me the code for my HTML mock")
        .await?;

    assert_eq!(p.renderer.calls.load(Ordering::Relaxed), 0);
    assert!(p.posted().is_empty());
    assert!(p.slack.files.lock().unwrap().is_empty());
    let sent = p.slack.sent.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert!(sent[0].3.contains(crate::visuals::MOCK_NOT_RENDERED));
    assert!(!sent[0].3.contains("Mock placeholder"));
    assert!(!sent[0].3.contains("```"));
    assert!(sent[1].3.contains("Mock placeholder"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_channel_without_the_mockups_permission_gets_the_text_diagram(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    sqlx::query("UPDATE channel_settings SET mockups=false WHERE channel='C1'")
        .execute(&p.app.db)
        .await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend(draw("Rulecheck checks files against rules."));
    p.mention(1, "U1", ASK).await?;
    assert_eq!(p.renderer.calls.load(Ordering::Relaxed), 0);
    assert!(p.posted().is_empty());
    assert!(p.slack.files.lock().unwrap().is_empty());
    let reply = p.slack.sent.lock().unwrap().last().unwrap().3.clone();
    assert!(reply.contains(crate::visuals::MOCKUPS_OFF));
    assert!(!reply.contains(crate::visuals::RENDER_FAILED));
    assert!(reply.contains("Rulecheck checks files against rules."));
    assert!(reply.contains("[Load rules]\n  ↓\n[Scan repository]"));
    assert!(!crate::artifacts::has_markup(&reply));
    let decisions: Vec<(String, String)> =
        sqlx::query_as("SELECT action,reason FROM audit_log WHERE operation='Mockup' ORDER BY id")
            .fetch_all(&p.app.db)
            .await?;
    assert_eq!(decisions, [("access.deny".into(), "mockups_off".into())]);

    // An admin turns the permission on and the next request renders.
    sqlx::query("UPDATE channel_settings SET mockups=true WHERE channel='C1'")
        .execute(&p.app.db)
        .await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend(draw("Here is the Rulecheck pipeline."));
    p.mention(2, "U1", ASK).await?;
    assert_eq!(p.renderer.calls.load(Ordering::Relaxed), 1);
    assert_eq!(p.posted().len(), 1);
    let decisions: Vec<(String, String)> =
        sqlx::query_as("SELECT action,reason FROM audit_log WHERE operation='Mockup' ORDER BY id")
            .fetch_all(&p.app.db)
            .await?;
    assert_eq!(decisions[1], ("access.allow".into(), "mockups_on".into()));
    assert_eq!(decisions.len(), 2);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn clipped_html_mock_posts_the_png_instead_of_the_partial_markup(db: PgPool) -> Result<()> {
    let mut p = Pilot::new(db).await?;
    p.connected().await?;
    let mut config = fixtures::config();
    config.limits = crate::limits::Policy::load(|key| match key {
        "HOOT_REQUEST_MICRO_USD" => Some("3600000".into()),
        "HOOT_RUN_MICRO_USD" => Some("36720000".into()),
        _ => None,
    })?;
    p.app.config = Arc::new(config);
    let mut clipped = smart_reply("<main>Unfinished mock source</main>");
    clipped["finish_reason"] = json!("length");
    let create = batch(&[(
        "artifact_create_html",
        json!({"html":"<main><h1>Issues</h1><p>Ready for review</p></main>",
               "screen":"desktop","alt":"Issues overview with a ready item."}),
    )]);
    p.providers.choices.lock().unwrap().extend([
        clipped, create, batch(&[("artifact_render_png", json!({}))]),
        smart_reply("Here is the issues screen."),
    ]);
    p.mention(1, "U1", "Make me an HTML mock of the issues screen").await?;
    assert_eq!(p.renderer.calls.load(Ordering::Relaxed), 1);
    assert_eq!(p.slack.files.lock().unwrap().len(), 1);
    let posts = p.posted();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0]["blocks"][1]["alt_text"], "Issues overview with a ready item.");
    assert!(!crate::artifacts::has_markup(&posts[0].to_string()));
    let prompts = p.providers.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 4);
    assert_eq!(prompts[1]["tool_choice"]["function"]["name"], "artifact_create_html");
    assert_eq!(prompts[0]["tools"], prompts[1]["tools"]);
    assert!(prompts[1]["max_tokens"].as_u64() > prompts[0]["max_tokens"].as_u64());
    assert!(!prompts[1].to_string().contains("Unfinished mock source"));
    Ok(())
}
