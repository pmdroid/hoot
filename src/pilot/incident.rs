use super::*;
use axum::{Json, Router, http::Uri, routing::get};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{Days, NaiveDate, Utc};
use std::sync::Mutex;

const EVENT: &str = "0123456789abcdef0123456789abcdef";
const MERGE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DEPLOYED: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const FRAME: &str = "https://northstar.sentry.io/issues/17/?project=42&environment=production";
const PR: &str = "https://github.com/acme/hoot/pull/42";
type Requests = Arc<Mutex<Vec<Uri>>>;

fn recorded(uri: &Uri, day: NaiveDate, sparse: bool) -> Value {
    match uri.path() {
        "/api/0/organizations/northstar/issues/17/" => json!({
            "project":{"id":"42","slug":"checkout"},"id":"17","count":1,
            "firstSeen":format!("{day}T10:02:00Z"),"firstRelease":{"version":"cart-2"},
            "metadata":{"type":"ZeroDivisionError"},"status":"unresolved"
        }),
        "/api/0/organizations/northstar/events/" => json!({"data":[
            {"id":EVENT,"issue.id":17,"error.type":"ZeroDivisionError","release":"cart-2","timestamp":format!("{day}T10:02:00Z")},
            {"id":"ffffffffffffffffffffffffffffffff","issue.id":99,"error.type":"TimeoutError","timestamp":format!("{}T00:00:00Z",day+Days::new(5))}
        ]}),
        path if path == format!("/api/0/projects/northstar/checkout/events/{EVENT}/") => json!({
            "groupID":"17","eventID":EVENT,"tags":[{"key":"environment","value":"production"}],
            "entries":[{"type":"exception","data":{"values":[{"stacktrace":{"frames":[
                {"inApp":true,"filename":"cart.py","function":"unit_price","lineNo":2}
            ]}}]}}]
        }),
        "/api/0/projects/northstar/checkout/releases/cart-2/" => {
            let mut release = json!({"version":"cart-2","lastDeploy":{"environment":"production","dateFinished":format!("{day}T10:01:00Z")}});
            if !sparse {
                release["lastCommit"] = json!({"id":DEPLOYED,"repository":{"name":"acme/hoot"}});
            }
            release
        }
        "/user/installations" => json!({"installations":[{"id":7,"account":{"login":"acme"}}]}),
        "/user/installations/7/repositories" => {
            json!({"repositories":[{"name":"hoot","owner":{"login":"acme"},"default_branch":"main"}]})
        }
        "/repos/acme/hoot/pulls/42" => json!({"number":42,"merged":true,"merge_commit_sha":MERGE,
            "merged_at":format!("{day}T09:55:00Z"),"title":"Remove zero quantity guard from unit_price"}),
        path if path == format!("/repos/acme/hoot/compare/{MERGE}...{DEPLOYED}") => {
            json!({"status":"ahead","ahead_by":1,"behind_by":0,"files":[],"commits":[]})
        }
        "/repos/acme/hoot/contents/cart.py" => {
            json!({"path":"cart.py","type":"file","encoding":"base64",
            "content":STANDARD.encode("def unit_price(total, quantity):\n    return total / quantity\n")})
        }
        _ => Value::Null,
    }
}

async fn fixture(db: PgPool, day: NaiveDate, sparse: bool) -> Result<(Pilot, Requests)> {
    let mut p = Pilot::new(db).await?;
    let log = Requests::default();
    let seen = log.clone();
    let router = Router::new().fallback(get(move |uri: Uri| {
        let response = recorded(&uri, day, sparse);
        seen.lock().unwrap().push(uri);
        async move { Json(response) }
    }));
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut catalog = agent::Catalog::bundled()?;
    catalog.endpoint = Some(format!("http://{}", socket.local_addr()?));
    p.app.tools = Arc::new(catalog);
    // Rebuild any snapshot cached before replacing the fixture endpoint.
    p.app.registry = Arc::default();
    tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
    let start = p
        .post(
            "/api/github/authorize",
            json!({"revision":workspace(&p.app).await?.revision,"owner":"acme"}),
        )
        .await?;
    let url = url::Url::parse(start["url"].as_str().unwrap())?;
    let state = url.query_pairs().find(|(k, _)| k == "state").unwrap().1;
    let callback = Request::get(format!("/auth/github/callback?code=good&state={state}"))
        .header(header::COOKIE, &p.headers[header::COOKIE])
        .body(Body::empty())?;
    let response = web::router(p.app.clone()).oneshot(callback).await?;
    assert_eq!(response.headers()[header::LOCATION], "/?github=connected");
    p.share("github").await?;
    log.lock().unwrap().clear();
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

fn pr() -> Value {
    batch(&[(
        "github_get_pull_request",
        json!({"repo":"hoot","number":42}),
    )])
}

async fn replay(db: PgPool, sparse: bool) -> Result<()> {
    let day = Utc::now().date_naive() - Days::new(5);
    let (p, log) = fixture(db, day, sparse).await?;
    let start = format!("{day}T10:00:00Z");
    let end = format!("{day}T10:15:00Z");
    let root = day.and_hms_opt(10, 15, 0).unwrap().and_utc().timestamp();
    let now = Utc::now().timestamp();
    let event = Event {
        root: format!("{root}.000001"),
        ts: format!("{now}.000003"),
        mention: true,
        ..question(
            3,
            "U2",
            "Deep dive into the original alert. Could PR 42 explain it?",
        )
    };
    *p.slack.thread_page.lock().unwrap() = Some(json!({"messages":[
        {"ts":event.root,"bot_id":"B1","text":format!("Checkout production issue 17 from {start} to {end}")},
        {"ts":format!("{now}.000002"),"thread_ts":event.root,"user":"U3","text":"New incident today, issue 99"},
        {"ts":event.ts,"thread_ts":event.root,"user":"U2","text":event.text}
    ]}));
    let mut skills = batch(&[
        ("load_skill", json!({"id":"sentry/sentry"})),
        ("load_skill", json!({"id":"github/github"})),
    ]);
    skills["message"]["tool_calls"][1]["id"] = json!("second-skill");
    let mut turns = vec![
        skills,
        batch(&[
            ("sentry_get_issue", json!({"issue_id":"17"})),
            (
                "sentry_search_events_range",
                json!({"start":start,"end":end,"query":""}),
            ),
        ]),
        batch(&[
            (
                "sentry_get_stack_trace",
                json!({"issue_id":"17","event_id":EVENT}),
            ),
            ("sentry_get_release", json!({"version":"cart-2"})),
        ]),
    ];
    let expected = if sparse {
        let gap = "Checkout failed in unit_price. Low confidence in the cause because cart-2 has no recorded commit.";
        turns.push(smart_reply(gap));
        gap.to_owned()
    } else {
        let finding = "Checkout divided by zero at cart.py:2 in unit_price";
        let cause = "Production deployed at 10:01 UTC and failed at 10:02. The deployed code divides by quantity. Medium confidence that removing the guard caused this";
        let fix = "The parent diff is unverified. Restore the guard and test zero quantity.";
        let reference = |url| format!("[[ref:{}]]", &crate::broker::state_digest(url)[..16]);
        turns.extend([
            pr(),
            batch(&[(
                "github_compare_commits",
                json!({"repo":"hoot","base":MERGE,"head":DEPLOYED}),
            )]),
            batch(&[(
                "github_read_file",
                json!({"repo":"hoot","path":"cart.py","git_ref":DEPLOYED}),
            )]),
            smart_reply(&format!(
                "{finding} {}. {cause} {}. {fix} https://github.com/acme/unrelated",
                reference(FRAME),
                reference(PR)
            )),
        ]);
        format!("{finding} <{FRAME}>. {cause} <{PR}>. {fix}")
    };
    p.providers.choices.lock().unwrap().extend(turns);
    assert!(queue::admit(&p.app, &event).await?);
    p.step(Stage::Read).await?;
    p.step(Stage::Send).await?;
    let prompts = p.providers.prompts.lock().unwrap();
    let input: Value =
        serde_json::from_str(prompts[0]["messages"][1]["content"].as_str().unwrap())?;
    let thread = &input["untrusted_slack_thread"];
    assert!(thread["root"]["text"].as_str().unwrap().contains(&start));
    assert!(
        thread["replies"][0]["text"]
            .as_str()
            .unwrap()
            .contains("issue 99")
    );
    let evidence: String = prompts.last().unwrap()["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| m["content"].as_str().unwrap())
        .collect();
    for token in [
        "Investigate a Sentry error group",
        "Trace a frame to a change",
        EVENT,
        "ZeroDivisionError",
        r#""function":"unit_price""#,
        r#""file":"cart.py""#,
        r#""line":2"#,
        "10:01:00",
    ] {
        assert!(evidence.contains(token), "missing {token}");
    }
    assert!(!evidence.contains("TimeoutError"));
    if sparse {
        assert!(evidence.contains(r#""last_commit":null"#));
    } else {
        for token in [
            "Remove zero quantity guard",
            MERGE,
            DEPLOYED,
            r#""base_in_head":true"#,
            "return total / quantity",
        ] {
            assert!(evidence.contains(token), "missing {token}");
        }
    }
    let log = log.lock().unwrap();
    assert_eq!(log.len(), if sparse { 4 } else { 13 });
    for uri in log.iter() {
        assert!(!recorded(uri, day, sparse).is_null());
        let params: std::collections::HashMap<_, _> =
            url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()).collect();
        if uri.path().starts_with("/api/") && !uri.path().contains("/releases/") {
            assert!(params["environment"] == "production");
        }
        if uri.path().ends_with("/events/") {
            assert!(params["project"] == "42" && params["start"] == start && params["end"] == end);
        }
        if uri.path().ends_with("/cart.py") {
            assert!(params["ref"] == DEPLOYED);
        }
    }
    assert!(posted(&p) == expected);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn deployed_frame_and_merge(db: PgPool) -> Result<()> {
    replay(db, false).await
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn unknown_commit(db: PgPool) -> Result<()> {
    replay(db, true).await
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn revoked_before_dispatch(db: PgPool) -> Result<()> {
    use agent::Failure;
    let (p, log) = fixture(db.clone(), Utc::now().date_naive(), false).await?;
    let event = question(1, "U1", "Investigate PR 42");
    assert!(queue::admit(&p.app, &event).await?);
    let job = p.take(Stage::Read).await?;
    let providers = p.providers.clone();
    providers.choices.lock().unwrap().extend([
        batch(&[("load_skill", json!({"id":"github/github"}))]),
        pr(),
    ]);
    // Withdraw the grant after the model chooses the PR but before Rig dispatches it.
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
            if function["name"] == "github_get_pull_request" {
                let revoked = sqlx::query(
                    "UPDATE channel_grants SET approved=false
                    WHERE plugin_id='github' AND channel='C1' AND approved",
                )
                .execute(&db)
                .await
                .unwrap();
                assert_eq!(revoked.rows_affected(), 1);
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
    let gap = "GitHub access is unavailable, so I cannot verify PR 42.";
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply(gap));
    p.ask(2, "U1", "Can you verify PR 42 now?").await?;
    assert!(posted(&p) == gap);
    assert!(log.lock().unwrap().is_empty());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn tools_disabled(db: PgPool) -> Result<()> {
    let (p, log) = fixture(db, Utc::now().date_naive(), false).await?;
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
    let (p, log) = fixture(db, Utc::now().date_naive(), false).await?;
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
