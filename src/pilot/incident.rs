//! Investigation turns that must stop or answer without any provider request.
//! The GitHub incident replays that used to live here went with the bundled
//! GitHub plugin; these cases use the pilot's Sentry connection.
use super::*;
use axum::{Json, Router, http::Uri, routing::get};
use std::sync::Mutex;

type Requests = Arc<Mutex<Vec<Uri>>>;

async fn fixture(db: PgPool) -> Result<(Pilot, Requests)> {
    let mut p = Pilot::new(db).await?;
    let log = Requests::default();
    let seen = log.clone();
    let router = Router::new().fallback(get(move |uri: Uri| {
        seen.lock().unwrap().push(uri);
        async move { Json(Value::Null) }
    }));
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut catalog = agent::Catalog::bundled()?;
    catalog.endpoint = Some(format!("http://{}", socket.local_addr()?));
    p.app.tools = Arc::new(catalog);
    tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
    Ok((p, log))
}

fn posted(p: &Pilot) -> String {
    p.slack
        .sent
        .lock()
        .unwrap()
        .iter()
        .map(|post| post.3.as_str())
        .collect()
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn revoked_before_dispatch(db: PgPool) -> Result<()> {
    use agent::Failure;
    let (p, log) = fixture(db.clone()).await?;
    // Linear and Datadog stay approved, so the channel still admits a fresh
    // question once the Sentry grant is withdrawn.
    p.connected().await?;
    let event = question(1, "U1", "Investigate Sentry issue 17");
    assert!(queue::admit(&p.app, &event).await?);
    let job = p.take(Stage::Read).await?;
    let providers = p.providers.clone();
    providers.choices.lock().unwrap().extend([
        batch(&[("load_skill", json!({"id":"sentry/sentry"}))]),
        batch(&[("sentry_get_issue", json!({"issue_id":"17"}))]),
    ]);
    // Withdraw the grant after the model chooses the read but before Rig dispatches it.
    let input = agent::Input {
        limits: crate::limits::Policy::default().resolve(&event.text),
        deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(60),
        model: &job.model,
        tools: true,
        history: None,
        question: &event.text,
        explicit: None,
    };
    let complete = move |request: Value| {
        let providers = providers.clone();
        let db = db.clone();
        async move {
            let reply = providers.chat("", &request).await.unwrap();
            let function = &reply["choices"][0]["message"]["tool_calls"][0]["function"];
            if function["name"] == "sentry_get_issue" {
                let revoked = sqlx::query(
                    "UPDATE channel_grants SET approved=false
                    WHERE plugin_id='sentry' AND channel='C1' AND approved",
                )
                .execute(&db)
                .await
                .unwrap();
                assert!(revoked.rows_affected() >= 1);
            }
            Ok(reply)
        }
    };
    let scope = Arc::new((p.app.clone(), job.clone()));
    let result = agent::run(input, Some(scope), complete, |_| async {
        Err(Failure::Model)
    })
    .await;
    assert!(matches!(result, Err(Failure::Revoked)));
    assert!(log.lock().unwrap().is_empty());
    assert!(p.providers.choices.lock().unwrap().is_empty());
    // Delivery also requires every pinned grant. Only a fresh turn can answer.
    queue::cancel(&p.app, &job).await?;
    let gap = "Sentry access is unavailable, so I cannot verify issue 17.";
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply(gap));
    p.ask(2, "U1", "Can you verify issue 17 now?").await?;
    assert!(posted(&p) == gap);
    assert!(log.lock().unwrap().is_empty());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn tools_disabled(db: PgPool) -> Result<()> {
    let (p, log) = fixture(db).await?;
    p.configure(json!({"provider":"openrouter","model":"other/chat"}))
        .await?;
    let gap = "Low confidence because I cannot check live evidence.";
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply(gap));
    p.ask(1, "U1", "Investigate the checkout incident").await?;
    let prompts = p.providers.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].get("tools").is_none());
    let system = prompts[0]["messages"][0].to_string();
    assert!(
        system.contains("No tools are available this turn")
            && system.contains("one-line rationale")
    );
    assert!(posted(&p) == gap && log.lock().unwrap().is_empty());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn quick_question(db: PgPool) -> Result<()> {
    let (p, log) = fixture(db).await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Four."));
    p.ask(1, "U1", "What is two plus two?").await?;
    let prompts = p.providers.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 1);
    assert!(
        prompts[0]["messages"][0]
            .to_string()
            .contains("Remaining budget: 10 tool calls")
    );
    assert!(posted(&p) == "Four." && log.lock().unwrap().is_empty());
    Ok(())
}
