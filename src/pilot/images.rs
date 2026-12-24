//! Image generation end to end: the tool, the channel permission, the price
//! and daily caps, storage, the thread post and the Regenerate button.
use super::*;
use crate::diag::{Class, Fault};
use crate::visuals::tests::payload;

const PROMPT: &str = "PRIVATE-PROMPT a friendly owl carrying a letter";

fn offers(request: &Value) -> bool {
    request["tools"].as_array().is_some_and(|tools| {
        tools
            .iter()
            .any(|t| t["function"]["name"] == crate::images::TOOL)
    })
}

fn picture(caption: &str) -> [Value; 2] {
    [
        batch(&[(
            crate::images::TOOL,
            json!({"prompt":PROMPT,"alt":"An owl in flight carrying a letter"}),
        )]),
        smart_reply(caption),
    ]
}

fn click(kind: &str, handle: &str, message: &str, trigger: &str) -> Value {
    let mut p = payload(kind, handle, "U1", message);
    p["trigger_id"] = json!(trigger);
    json!({"type":"interactive","envelope_id":format!("env-{trigger}"),"payload":p})
}

struct Seen {
    requests: usize,
    posts: usize,
}

impl Pilot {
    fn image_requests(&self) -> usize {
        self.providers.images.lock().unwrap().requests.len()
    }
    fn image_posts(&self) -> Vec<Value> {
        self.slack
            .visuals
            .lock()
            .unwrap()
            .iter()
            .map(|v| v.2.clone())
            .collect()
    }
    fn seen(&self) -> Seen {
        Seen {
            requests: self.image_requests(),
            posts: self.image_posts().len(),
        }
    }
    /// The last request to the chat model, which holds the tool's answer.
    fn told(&self) -> String {
        self.providers
            .prompts
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .to_string()
    }
    /// One message that asks for a picture, answered by one tool call.
    async fn draw(&self, n: u32, caption: &str) -> Result<uuid::Uuid> {
        self.providers
            .choices
            .lock()
            .unwrap()
            .extend(picture(caption));
        self.ask(n, "U1", "Draw a picture of an owl carrying a letter")
            .await
    }
    async fn image_decisions(&self, run: uuid::Uuid) -> Result<Vec<(String, String)>> {
        Ok(sqlx::query_as(
            "SELECT action,reason FROM audit_log WHERE run_id=$1 AND operation='ImageGeneration' ORDER BY id",
        )
        .bind(run)
        .fetch_all(&self.app.db)
        .await?)
    }
    async fn image_rows(&self) -> Result<Vec<(String, Option<i64>)>> {
        Ok(sqlx::query_as(
            "SELECT outcome,cost_micro_usd FROM image_generations ORDER BY created_at,outcome",
        )
        .fetch_all(&self.app.db)
        .await?)
    }
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn an_image_followup_can_add_cats_without_repeating_the_picture_request(
    db: PgPool,
) -> Result<()> {
    let p = Pilot::new(db).await?;
    sqlx::query("UPDATE workspace SET image_model='maker/painter'")
        .execute(&p.app.db)
        .await?;
    sqlx::query("UPDATE channel_settings SET image_generation=true WHERE channel='C1'")
        .execute(&p.app.db)
        .await?;
    {
        let mut images = p.providers.images.lock().unwrap();
        images.listed_micro_usd = Some(40_000);
        images.answers.extend([Ok(Some(38_000)), Ok(Some(38_000))]);
    }

    p.draw(1, "Here is the owl.").await?;
    let revision = "An owl carrying a letter with two cats nearby";
    p.providers.choices.lock().unwrap().extend([
        batch(&[(
            crate::images::TOOL,
            json!({"prompt":revision,"alt":"An owl and cats"}),
        )]),
        smart_reply("Here is the owl with cats."),
    ]);
    p.ask(2, "U1", "Add cats").await?;

    assert_eq!(p.image_requests(), 2);
    assert_eq!(p.image_posts().len(), 2);
    assert_eq!(p.providers.images.lock().unwrap().requests[1].2, revision);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn image_generation_follows_the_model_the_permission_and_the_caps(db: PgPool) -> Result<()> {
    let (log, _guard) = crate::telemetry::capture::Capture::start();
    let p = Pilot::new(db).await?;
    p.connected().await?;
    p.providers.images.lock().unwrap().listed_micro_usd = Some(40_000);

    // 1. No image model is picked: the tool is not offered at all.
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("I cannot make pictures here yet."));
    p.ask(1, "U1", "Draw a picture of an owl carrying a letter")
        .await?;
    let first = {
        let prompts = p.providers.prompts.lock().unwrap();
        assert!(!prompts.iter().any(offers));
        prompts.len()
    };

    // 2. A model is picked but the channel permission is off, as it is by
    // default. The call is refused and audited, and nothing is requested.
    sqlx::query("UPDATE workspace SET image_model='maker/painter'")
        .execute(&p.app.db)
        .await?;
    let run = p
        .draw(2, "Image generation is off in this channel.")
        .await?;
    assert!(
        p.providers.prompts.lock().unwrap()[first..]
            .iter()
            .any(offers)
    );
    assert!(p.told().contains("Image generation is off in this channel"));
    assert_eq!(
        p.image_decisions(run).await?,
        [("access.deny".into(), "images_off".into())]
    );
    assert_eq!(p.image_requests(), 0);
    assert!(p.image_posts().is_empty());
    assert!(p.image_rows().await?.is_empty());

    sqlx::query("UPDATE channel_settings SET image_generation=true WHERE channel='C1'")
        .execute(&p.app.db)
        .await?;
    let before = p.providers.prompts.lock().unwrap().len();
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Owls hunt at night."));
    p.ask(3, "U1", "When do owls hunt?").await?;
    assert!(
        p.providers.prompts.lock().unwrap()[before..]
            .iter()
            .any(offers)
    );
    assert_eq!(p.image_requests(), 0);

    p.providers
        .images
        .lock()
        .unwrap()
        .answers
        .push_back(Ok(Some(38_000)));
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend(picture("Here is the owl."));
    let before = p.providers.prompts.lock().unwrap().len();
    let run = p
        .ask(
            4,
            "U1",
            "Create me a Christmas postcard with an owl carrying a letter.",
        )
        .await?;
    {
        let prompts = p.providers.prompts.lock().unwrap();
        let planning = prompts[before..]
            .iter()
            .find(|prompt| offers(prompt))
            .unwrap();
        assert!(
            !planning["messages"]
                .to_string()
                .contains("Put compact HTML and CSS")
        );
    }
    {
        let images = p.providers.images.lock().unwrap();
        assert_eq!(images.requests.len(), 1);
        let (model, provider, prompt, timeout) = &images.requests[0];
        assert_eq!(
            (model.as_str(), provider.as_str()),
            ("maker/painter", "studio")
        );
        assert_eq!(prompt, PROMPT);
        assert!(*timeout <= std::time::Duration::from_secs(60));
        assert!(*timeout >= std::time::Duration::from_secs(10));
        // The price was read for this model before the request.
        assert_eq!(
            images.lookups.last().unwrap(),
            &("maker/painter".to_string(), PROMPT.len())
        );
    }
    let told = p.told();
    assert!(told.contains(r#"\"generated\":true"#), "{told}");
    assert_eq!(
        p.image_decisions(run).await?,
        [("access.allow".into(), "images_on".into())]
    );
    assert_eq!(p.image_rows().await?, [("made".into(), Some(38_000))]);
    let posts = p.image_posts();
    assert_eq!(posts.len(), 1);
    let post = &posts[0];
    assert_eq!(post["thread_ts"], "100.000001");
    assert_eq!(post["blocks"][0]["text"]["text"], "Here is the owl.");
    assert_eq!(
        post["blocks"][1]["alt_text"],
        "An owl in flight carrying a letter"
    );
    assert_eq!(
        post["blocks"][2]["elements"][0]["text"],
        "Version 1 · Generated image · Regenerate makes a new paid request"
    );
    let buttons = post["blocks"][3]["elements"].as_array().unwrap();
    assert_eq!(buttons.len(), 1);
    assert_eq!(buttons[0]["action_id"], crate::visuals::REGENERATE);
    assert!(!post.to_string().contains("PRIVATE-PROMPT"));
    {
        let files = p.slack.files.lock().unwrap();
        assert_eq!(files.len(), 1);
        assert!(files[0].2.starts_with(b"\x89PNG"));
    }
    // Only sealed bytes at rest, and the version is marked as an image.
    let (kind, source, png): (String, Vec<u8>, Vec<u8>) =
        sqlx::query_as("SELECT kind, source, png FROM visual_artifacts")
            .fetch_one(&p.app.db)
            .await?;
    assert_eq!(kind, "image");
    assert!(!source.windows(14).any(|w| w == b"PRIVATE-PROMPT"));
    assert!(!png.starts_with(b"\x89PNG"));
    let handle = buttons[0]["value"].as_str().unwrap().to_string();
    let message: String = sqlx::query_scalar("SELECT reply_ts FROM queue_runs WHERE id=$1")
        .bind(run)
        .fetch_one(&p.app.db)
        .await?;

    // 5. There is no HTML behind a generated image, so a forged Download
    // click is answered privately and posts nothing.
    slack::commit(
        &p.app,
        &click(crate::visuals::DOWNLOAD, &handle, &message, "5.1.a"),
    )
    .await?;
    p.step(Stage::Read).await?;
    for _ in 0..100 {
        if !p.slack.ephemerals.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    {
        let notices = p.slack.ephemerals.lock().unwrap();
        assert_eq!(notices.len(), 1);
        assert!(notices[0].2.contains("no HTML to download"));
    }
    assert!(p.slack.direct.lock().unwrap().is_empty());

    // 6. Regenerate by the requester runs the original request again. It is
    // a new paid request that counts against the caps and posts version 2.
    p.providers
        .images
        .lock()
        .unwrap()
        .answers
        .push_back(Ok(None));
    p.providers
        .choices
        .lock()
        .unwrap()
        .extend(picture("Here is another owl."));
    slack::commit(
        &p.app,
        &click(crate::visuals::REGENERATE, &handle, &message, "6.1.a"),
    )
    .await?;
    p.step(Stage::Read).await?;
    p.step(Stage::Send).await?;
    assert_eq!(p.image_requests(), 2);
    let posts = p.image_posts();
    assert_eq!(posts.len(), 2);
    assert_eq!(
        posts[1]["blocks"][2]["elements"][0]["text"],
        "Version 2 · Generated image · Regenerate makes a new paid request"
    );
    assert_eq!(
        p.image_rows().await?,
        [("made".into(), Some(38_000)), ("made".into(), None)]
    );
    let versions: Vec<(i32, String)> =
        sqlx::query_as("SELECT version, kind FROM visual_artifacts ORDER BY version")
            .fetch_all(&p.app.db)
            .await?;
    assert_eq!(versions, [(1, "image".into()), (2, "image".into())]);

    // 7. One image request per message. The provider fails, which bills
    // nothing, and a second call in the same message is refused unpaid.
    let seen = p.seen();
    p.providers
        .images
        .lock()
        .unwrap()
        .answers
        .push_back(Err(Fault::new(
            Class::Unavailable,
            "PLANTED-PROVIDER-WORDS",
        )
        .status(502)));
    p.providers.choices.lock().unwrap().extend([
        batch(&[(crate::images::TOOL, json!({"prompt":PROMPT}))]),
        json!({"finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":[
            {"id":"id_second","type":"function","function":{"name":crate::images::TOOL,
             "arguments":json!({"prompt":"a second owl"}).to_string()}}]}}),
        smart_reply("The image provider failed."),
    ]);
    // A longer run has rounds left to try again in.
    p.ask(7, "U1", "Draw a picture of an owl").await?;
    assert_eq!(p.image_requests(), seen.requests + 1);
    assert_eq!(p.image_posts().len(), seen.posts);
    let told = p.told();
    assert!(told.contains("is busy or failed"), "{told}");
    assert!(
        told.contains("already used its one image request"),
        "{told}"
    );
    assert!(!told.contains("PLANTED-PROVIDER-WORDS"));
    assert!(p.providers.choices.lock().unwrap().is_empty());

    // 8. One visual per message: no picture after a mockup was rendered.
    let seen = p.seen();
    p.providers.choices.lock().unwrap().extend([
        batch(&[
            (
                "artifact_create_html",
                json!({"html":crate::visuals::tests::RULECHECK}),
            ),
            ("artifact_render_png", json!({})),
            (crate::images::TOOL, json!({"prompt":PROMPT})),
        ]),
        smart_reply("Here is the diagram."),
    ]);
    p.ask(8, "U1", "Draw a diagram of the Rulecheck pipeline")
        .await?;
    assert_eq!(p.image_requests(), seen.requests);
    assert_eq!(p.image_posts().len(), seen.posts + 1);
    assert!(p.told().contains("one visual per message"));
    assert!(p.providers.choices.lock().unwrap().is_empty());

    // 9. The provider refuses the prompt: nothing is posted, the model gets
    // a fixed reason and never the provider's own words, and the refused
    // request does not count against the daily cap.
    let seen = p.seen();
    p.providers
        .images
        .lock()
        .unwrap()
        .answers
        .push_back(Err(
            Fault::new(Class::Rejected, "PLANTED-PROVIDER-WORDS").status(400)
        ));
    p.draw(9, "The image provider refused that request.")
        .await?;
    assert_eq!(p.image_requests(), seen.requests + 1);
    assert_eq!(p.image_posts().len(), seen.posts);
    let told = p.told();
    assert!(told.contains("The image provider refused this request"));
    assert!(!told.contains("PLANTED-PROVIDER-WORDS"));
    let refused: i64 =
        sqlx::query_scalar("SELECT count(*) FROM image_generations WHERE outcome='refused'")
            .fetch_one(&p.app.db)
            .await?;
    assert_eq!(refused, 1);

    // 10. A request that got no answer may still be billed, so it counts.
    let seen = p.seen();
    p.providers
        .images
        .lock()
        .unwrap()
        .answers
        .push_back(Err(Fault::new(Class::Timeout, "deadline")));
    p.draw(10, "The image provider did not answer in time.")
        .await?;
    assert_eq!(p.image_requests(), seen.requests + 1);
    assert_eq!(p.image_posts().len(), seen.posts);
    assert!(p.told().contains("did not answer in time"));
    let unknown: i64 =
        sqlx::query_scalar("SELECT count(*) FROM image_generations WHERE outcome='unknown'")
            .fetch_one(&p.app.db)
            .await?;
    assert_eq!(unknown, 1);

    // 11. A listed price above the cap, or no readable price, stops the
    // call before any request.
    let seen = p.seen();
    sqlx::query("UPDATE workspace SET image_model='maker/dear'")
        .execute(&p.app.db)
        .await?;
    let run = p.draw(11, "That model costs more than the cap.").await?;
    assert_eq!(
        p.image_decisions(run).await?,
        [("access.deny".into(), "over_price_cap".into())]
    );
    sqlx::query("UPDATE workspace SET image_model='maker/painter'")
        .execute(&p.app.db)
        .await?;
    p.providers.images.lock().unwrap().listed_micro_usd = None;
    let run = p.draw(12, "I could not read a price.").await?;
    assert_eq!(
        p.image_decisions(run).await?,
        [("access.deny".into(), "price_unlisted".into())]
    );
    p.providers.images.lock().unwrap().listed_micro_usd = Some(40_000);
    assert_eq!(p.image_requests(), seen.requests);

    // 12. The daily cap per channel: with twenty counted requests in the
    // last 24 hours, the next one is refused before any request.
    let counted: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM image_generations WHERE outcome IN ('started','made','unknown')",
    )
    .fetch_one(&p.app.db)
    .await?;
    assert_eq!(counted, 3);
    sqlx::query(
        "INSERT INTO image_generations(id,team_id,generation,channel,run_id,actor,model,listed_micro_usd,outcome)
         SELECT gen_random_uuid(),team_id,generation,channel,run_id,actor,model,listed_micro_usd,'made'
         FROM image_generations, generate_series(1,17) WHERE outcome='refused'",
    )
    .execute(&p.app.db)
    .await?;
    let run = p.draw(13, "This channel reached its daily limit.").await?;
    assert_eq!(
        p.image_decisions(run).await?,
        [("access.deny".into(), "over_daily_cap".into())]
    );
    assert!(p.told().contains("daily limit"));
    assert_eq!(p.image_requests(), seen.requests);
    // Requests older than 24 hours no longer count.
    sqlx::query("UPDATE image_generations SET created_at=now() - interval '25 hours'")
        .execute(&p.app.db)
        .await?;
    p.providers
        .images
        .lock()
        .unwrap()
        .answers
        .push_back(Ok(Some(120_000)));
    p.providers.choices.lock().unwrap().extend([
        batch(&[(crate::images::TOOL, json!({"prompt":PROMPT}))]),
        smart_reply("Here is today's owl."),
    ]);
    let run = p.ask(14, "U1", "Draw a picture of an owl").await?;
    assert_eq!(p.image_requests(), seen.requests + 1);
    // No alt text from the model: the fixed title describes the picture.
    assert_eq!(
        p.image_posts().last().unwrap()["blocks"][1]["alt_text"],
        "Generated image"
    );
    // The provider reported more than the cap after the fact. The picture
    // is already paid for and kept, and the audit log says so.
    assert_eq!(
        p.image_decisions(run).await?,
        [
            ("access.allow".into(), "images_on".into()),
            (
                "image.over_price_cap".into(),
                "reported_cost_over_cap".into()
            )
        ]
    );

    // Nothing the prompt or the provider said reached the logs.
    assert!(!log.lines("image.generate").is_empty());
    log.assert_safe(&[
        "PRIVATE-PROMPT",
        "PLANTED-PROVIDER-WORDS",
        "carrying a letter",
    ]);
    Ok(())
}

impl Pilot {
    async fn try_post(&self, path: &str, body: Value) -> Result<(StatusCode, Value)> {
        let mut req = Request::post(path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))?;
        req.headers_mut().extend(self.headers.clone());
        let response = web::router(self.app.clone()).oneshot(req).await?;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 64 * 1024).await?;
        let value: Value = serde_json::from_slice(&bytes)?;
        assert!(!value.to_string().contains("fixture-secret"));
        Ok((status, value))
    }
    async fn read(&self, path: &str) -> Result<Value> {
        let mut req = Request::get(path).body(Body::empty())?;
        req.headers_mut().extend(self.headers.clone());
        let response = web::router(self.app.clone()).oneshot(req).await?;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        Ok(serde_json::from_slice(
            &to_bytes(response.into_body(), 256 * 1024).await?,
        )?)
    }
    async fn pick_image_model(&self, model: Value) -> Result<(StatusCode, Value)> {
        let revision = workspace(&self.app).await?.revision;
        self.try_post(
            "/api/settings/image-model",
            json!({"revision":revision,"model":model}),
        )
        .await
    }
    async fn image_model(&self) -> Result<String> {
        Ok(sqlx::query_scalar("SELECT image_model FROM workspace")
            .fetch_one(&self.app.db)
            .await?)
    }
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn an_admin_picks_an_image_model_that_passes_the_free_price_check(db: PgPool) -> Result<()> {
    let p = Pilot::new(db).await?;
    p.providers.images.lock().unwrap().listed_micro_usd = Some(40_000);

    // Off until an admin picks a model. The settings name the two caps.
    let settings = p.read("/api/settings").await?;
    assert_eq!(settings["image_generation"]["model"], Value::Null);
    assert_eq!(settings["image_generation"]["price_cap_micro_usd"], 100_000);
    assert_eq!(settings["image_generation"]["per_channel_per_day"], 20);

    // The list holds only models that fit the fixed request.
    let listed = p.post("/api/image-models", json!({})).await?;
    let ids: Vec<&str> = listed["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["maker/painter", "maker/dear"]);

    // Not on the list, not a model id, over the price cap, or without a
    // price Hoot can read: each is refused and nothing is saved.
    for (model, problem) in [
        ("maker/unknown", "from the available list"),
        ("../v1/chat", "Invalid image model"),
        ("maker/dear", "above the price cap"),
    ] {
        let (status, body) = p.pick_image_model(json!(model)).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{model}: {body}");
        assert!(body.to_string().contains(problem), "{model}: {body}");
    }
    p.providers.images.lock().unwrap().listed_micro_usd = None;
    let (status, body) = p.pick_image_model(json!("maker/painter")).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.to_string().contains("no route with a price"), "{body}");
    assert_eq!(p.image_model().await?, "");
    p.providers.images.lock().unwrap().listed_micro_usd = Some(40_000);

    // A stale dashboard cannot overwrite a newer setting.
    let (status, _) = p
        .try_post(
            "/api/settings/image-model",
            json!({"revision":-1,"model":"maker/painter"}),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT);

    // Picking a model saves it, audits it and makes no paid request. The
    // price was checked for the longest prompt.
    let (status, saved) = p.pick_image_model(json!("maker/painter")).await?;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["image_generation"]["model"], "maker/painter");
    assert_eq!(p.image_model().await?, "maker/painter");
    assert_eq!(
        p.providers.images.lock().unwrap().lookups.last().unwrap(),
        &("maker/painter".to_string(), crate::images::MAX_PROMPT * 4)
    );
    assert!(p.providers.images.lock().unwrap().requests.is_empty());
    let audited: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE action='settings.image_model'")
            .fetch_one(&p.app.db)
            .await?;
    assert_eq!(audited, 1);
    // Channels show whether a model is picked, and stay off by default.
    let access = p.read("/api/channels/C1/access").await?;
    assert_eq!(access["image_generation"]["enabled"], false);
    assert_eq!(access["image_generation"]["available"], true);
    // An admin turns the channel permission on from the dashboard.
    let on = p
        .post(
            "/api/channels/C1/image-generation",
            json!({"revision":access["image_generation"]["revision"],"enabled":true}),
        )
        .await?;
    assert_eq!(on["enabled"], true);
    let (status, _) = p
        .try_post(
            "/api/channels/C1/image-generation",
            json!({"revision":access["image_generation"]["revision"],"enabled":false}),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT);

    // Clearing the model turns image generation off for the workspace.
    let (status, cleared) = p.pick_image_model(Value::Null).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cleared["image_generation"]["model"], Value::Null);
    assert_eq!(p.image_model().await?, "");
    Ok(())
}
