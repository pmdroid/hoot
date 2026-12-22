use super::*;
use axum::{
    Json, Router,
    http::{StatusCode, Uri},
    routing::get,
};
use chrono::{Days, NaiveDate, Utc};
use std::collections::HashMap;
use std::sync::Mutex;

const HEAD: &str = "1111111111111111111111111111111111111111";
const FAILED: &str = "2222222222222222222222222222222222222222";
const RECOVERED: &str = "3333333333333333333333333333333333333333";
const EARLY: &str = "4444444444444444444444444444444444444444";
const REPO: &str = "monorepo";
type Requests = Arc<Mutex<Vec<Uri>>>;

#[derive(Clone, Copy)]
enum Case {
    History,
    ChecksOnly,
    DeniedPage,
    Busy,
    Clean,
    Empty,
    ThirdParty,
    Annotations,
}

fn run_row(id: u64, sha: &str, attempt: u64, conclusion: &str, at: &str, number: u64) -> Value {
    json!({
        "id": id,
        "workflow_id": 454547110u64,
        "name": "CI",
        "run_number": number,
        "run_attempt": attempt,
        "event": "push",
        "head_branch": "main",
        "head_sha": sha,
        "pull_requests": [],
        "status": "completed",
        "conclusion": conclusion,
        "created_at": at,
        "run_started_at": at,
        "updated_at": at,
        "html_url": format!("https://github.com/acme/monorepo/actions/runs/{id}")
    })
}

fn commit_row(sha: &str, day: NaiveDate, author: &str, committer: &str) -> Value {
    json!({
        "sha": sha,
        "parents": [{"sha": HEAD}],
        "commit": {
            "message": format!("Change {sha}\n"),
            "author": {"date": format!("{day}T{author}:00Z")},
            "committer": {"date": format!("{day}T{committer}:00Z")}
        },
        "author": {"login": "octo"}
    })
}

fn history_page_one(day: NaiveDate) -> Vec<Value> {
    let mut rows = vec![run_row(
        5001,
        RECOVERED,
        2,
        "success",
        &format!("{day}T10:30:00Z"),
        201,
    )];
    for i in 1..50u32 {
        rows.push(run_row(
            5100 + u64::from(i),
            HEAD,
            1,
            "success",
            &format!("{day}T09:{i:02}:00Z"),
            100 + u64::from(i),
        ));
    }
    rows
}

fn busy_page(day: NaiveDate, page: usize) -> Vec<Value> {
    (0..50u64)
        .map(|i| {
            run_row(
                page as u64 * 1000 + i + 1,
                HEAD,
                1,
                "success",
                &format!("{day}T01:{:02}:00Z", i % 60),
                1000 + page as u64 * 50 + i,
            )
        })
        .collect()
}

fn forbidden() -> (StatusCode, Value) {
    (
        StatusCode::FORBIDDEN,
        json!({"message":"Resource not accessible by integration"}),
    )
}

fn recorded(case: Case, uri: &Uri, day: NaiveDate) -> (StatusCode, Value) {
    let params: HashMap<String, String> =
        url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
            .into_owned()
            .collect();
    let get = |_path: &str, value: Value| (StatusCode::OK, value);
    let check = || {
        get(
            "/repos/acme/monorepo/commits/main/check-runs",
            json!({
                "total_count": 1,
                "check_runs": [{
                    "id": 9001,
                    "head_sha": HEAD,
                    "name": "build",
                    "app": {"slug": "github-actions"},
                    "status": "completed",
                    "conclusion": "success",
                    "started_at": format!("{day}T10:00:00Z"),
                    "completed_at": format!("{day}T10:01:00Z"),
                    "output": {"text": "hidden"}
                }]
            }),
        )
    };
    let pull = || {
        json!({
            "number": 42,
            "title": "Fix cart totals",
            "state": "closed",
            "user": {"login": "octo"},
            "updated_at": format!("{day}T09:30:00Z"),
            "body": "Fixes the failed build",
            "draft": false,
            "merged": true,
            "merge_commit_sha": "a".repeat(40),
            "merged_at": format!("{day}T09:45:00Z"),
            "head": {"sha": FAILED},
            "base": {"ref": "main"},
            "changed_files": 1
        })
    };
    match uri.path() {
        "/user/installations" => get(
            uri.path(),
            json!({"installations":[{"id":7,"account":{"login":"acme"}}]}),
        ),
        "/user/installations/7/repositories" => get(
            uri.path(),
            json!({"repositories":[{"name":REPO,"owner":{"login":"acme"},"default_branch":"main"}]}),
        ),
        "/repos/acme/monorepo/commits/main/check-runs" => check(),
        path if matches!(case, Case::ThirdParty)
            && path == format!("/repos/acme/monorepo/commits/{EARLY}/check-runs") =>
        {
            get(
                path,
                json!({
                    "total_count": 2,
                    "check_runs": [
                        {
                            "id": 7001u64,
                            "head_sha": EARLY,
                            "name": "build",
                            "app": {"slug": "github-actions"},
                            "status": "completed",
                            "conclusion": "failure",
                            "started_at": format!("{day}T08:00:00Z"),
                            "completed_at": format!("{day}T08:05:00Z"),
                            "output": {"text": "hidden"}
                        },
                        {
                            "id": 8001u64,
                            "head_sha": EARLY,
                            "name": "external-ci",
                            "app": {"slug": "third-party"},
                            "status": "completed",
                            "conclusion": "failure",
                            "started_at": format!("{day}T08:00:00Z"),
                            "completed_at": format!("{day}T08:03:00Z"),
                            "output": {"text": "hidden"}
                        }
                    ]
                }),
            )
        }
        "/repos/acme/monorepo/commits" => match case {
            Case::ThirdParty => {
                let sha = params.get("sha").map(String::as_str).unwrap_or_default();
                if sha == "main" && params.get("per_page").map(String::as_str) == Some("1") {
                    get(uri.path(), json!([commit_row(HEAD, day, "10:50", "10:50")]))
                } else {
                    get(
                        uri.path(),
                        json!([
                            commit_row(HEAD, day, "10:50", "10:50"),
                            commit_row(EARLY, day, "07:55", "08:00")
                        ]),
                    )
                }
            }
            _ => (
                StatusCode::NOT_FOUND,
                json!({"message":"unrecorded synthetic path"}),
            ),
        },
        "/repos/acme/monorepo/actions/runs" => match case {
            Case::ChecksOnly => forbidden(),
            Case::DeniedPage => {
                let page = params.get("page").map_or(1, |p| p.parse().unwrap_or(1));
                if page == 2 {
                    forbidden()
                } else {
                    get(
                        uri.path(),
                        json!({"total_count":51,"workflow_runs":history_page_one(day)}),
                    )
                }
            }
            Case::Busy => {
                let page = params.get("page").map_or(1, |p| p.parse().unwrap_or(1));
                get(
                    uri.path(),
                    json!({"total_count":1500,"workflow_runs":busy_page(day, page)}),
                )
            }
            Case::Clean => get(
                uri.path(),
                json!({"total_count":1,"workflow_runs":[run_row(6001, HEAD, 1, "success", &format!("{day}T11:00:00Z"), 7)]}),
            ),
            Case::Empty => get(uri.path(), json!({"total_count":0,"workflow_runs":[]})),
            Case::History => {
                let page = params.get("page").map_or(1, |p| p.parse().unwrap_or(1));
                if page == 1 {
                    get(
                        uri.path(),
                        json!({"total_count":51,"workflow_runs":history_page_one(day)}),
                    )
                } else {
                    get(
                        uri.path(),
                        json!({
                            "total_count": 51,
                            "workflow_runs": [run_row(5002, FAILED, 1, "failure", &format!("{day}T08:00:00Z"), 199)]
                        }),
                    )
                }
            }
            Case::ThirdParty => get(
                uri.path(),
                json!({
                    "total_count": 1,
                    "workflow_runs": [run_row(5100, EARLY, 1, "failure", &format!("{day}T08:00:00Z"), 300)]
                }),
            ),
            Case::Annotations => get(
                uri.path(),
                json!({
                    "total_count": 1,
                    "workflow_runs": [run_row(5200, HEAD, 1, "failure", &format!("{day}T12:00:00Z"), 400)]
                }),
            ),
        },
        "/repos/acme/monorepo/actions/runs/5001/attempts/1" => get(
            uri.path(),
            run_row(
                5001,
                RECOVERED,
                1,
                "failure",
                &format!("{day}T10:10:00Z"),
                201,
            ),
        ),
        "/repos/acme/monorepo/actions/runs/5001/attempts/1/jobs" => get(
            uri.path(),
            json!({
                "total_count": 2,
                "jobs": [
                    {
                        "id": 7001u64,
                        "run_id": 5001u64,
                        "run_attempt": 1,
                        "head_sha": RECOVERED,
                        "name": "build",
                        "status": "completed",
                        "conclusion": "failure",
                        "started_at": format!("{day}T10:10:00Z"),
                        "completed_at": format!("{day}T10:20:00Z"),
                        "html_url": "https://github.com/acme/monorepo/actions/runs/5001/job/7001",
                        "steps": [
                            {"number":4,"name":"Checkout","status":"completed","conclusion":"success","started_at":format!("{day}T10:10:00Z"),"completed_at":format!("{day}T10:11:00Z")},
                            {"number":5,"name":"Run tests","status":"completed","conclusion":"failure","started_at":format!("{day}T10:11:00Z"),"completed_at":format!("{day}T10:20:00Z")}
                        ]
                    },
                    {
                        "id": 7002u64,
                        "run_id": 5001u64,
                        "run_attempt": 1,
                        "head_sha": RECOVERED,
                        "name": "lint",
                        "status": "completed",
                        "conclusion": "success",
                        "started_at": format!("{day}T10:10:00Z"),
                        "completed_at": format!("{day}T10:12:00Z"),
                        "html_url": "https://github.com/acme/monorepo/actions/runs/5001/job/7002",
                        "steps": []
                    }
                ]
            }),
        ),
        "/repos/acme/monorepo/actions/runs/5200/attempts/1/jobs" => get(
            uri.path(),
            json!({
                "total_count": 1,
                "jobs": [{
                    "id": 7001u64,
                    "run_id": 5200u64,
                    "run_attempt": 1,
                    "head_sha": HEAD,
                    "name": "integration",
                    "status": "completed",
                    "conclusion": "failure",
                    "started_at": format!("{day}T12:00:00Z"),
                    "completed_at": format!("{day}T12:05:00Z"),
                    "html_url": "https://github.com/acme/monorepo/actions/runs/5200/job/7001",
                    "steps": [
                        {"number":2,"name":"Checkout","status":"completed","conclusion":"success"},
                        {"number":3,"name":"Integration tests","status":"completed","conclusion":"failure"}
                    ]
                }]
            }),
        ),
        "/repos/acme/monorepo/check-runs/7001/annotations" => get(
            uri.path(),
            json!([
                {
                    "path": "src/lib.rs",
                    "start_line": 10,
                    "end_line": 10,
                    "annotation_level": "failure",
                    "title": "Integration test failed",
                    "message": "Assertion failed with token ghp_PLANTEDSECRETMARKER1234567890abcdef and https://example.com/cb?token=PLANTEDSECRETMARKER2 contact PLANTEDSECRETMARKER3@example.com",
                    "raw_details": "PLANTEDSECRETMARKER4 raw details"
                },
                {
                    "path": "deploy/.env.production",
                    "start_line": 1,
                    "end_line": 1,
                    "annotation_level": "warning",
                    "title": "Secret file warning",
                    "message": "No details",
                    "raw_details": "PLANTED"
                }
            ]),
        ),
        "/repos/acme/monorepo/actions/runs/5100/attempts/1/jobs" => get(
            uri.path(),
            json!({
                "total_count": 1,
                "jobs": [{
                    "id": 7001u64,
                    "run_id": 5100u64,
                    "run_attempt": 1,
                    "head_sha": EARLY,
                    "name": "build",
                    "status": "completed",
                    "conclusion": "failure",
                    "started_at": format!("{day}T08:00:00Z"),
                    "completed_at": format!("{day}T08:05:00Z"),
                    "html_url": "https://github.com/acme/monorepo/actions/runs/5100/job/7001",
                    "steps": [{"number":2,"name":"Compile","status":"completed","conclusion":"failure"}]
                }]
            }),
        ),
        path if path.ends_with("/statuses")
            && path.starts_with("/repos/acme/monorepo/commits/") =>
        {
            forbidden()
        }
        path if path == format!("/repos/acme/monorepo/commits/{FAILED}") => get(
            path,
            json!({
                "sha": FAILED,
                "parents": [{"sha": HEAD}],
                "commit": {"message": "Fix cart totals\n", "committer": {"date": format!("{day}T09:20:00Z")}},
                "files": [{"filename":"cart.rs","status":"modified","changes":2,"patch":"hidden"}]
            }),
        ),
        "/repos/acme/monorepo/pulls" => get(uri.path(), json!([pull()])),
        "/repos/acme/monorepo/pulls/42" => get(uri.path(), pull()),
        _ if uri.path().starts_with("/repos/acme/monorepo/actions/") => forbidden(),
        _ => (
            StatusCode::NOT_FOUND,
            json!({"message":"unrecorded synthetic path"}),
        ),
    }
}

async fn fixture(db: PgPool, case: Case, day: NaiveDate) -> Result<(Pilot, Requests)> {
    let mut p = Pilot::new(db).await?;
    let log = Requests::default();
    let seen = log.clone();
    let router = Router::new().fallback(get(move |uri: Uri| {
        let response = recorded(case, &uri, day);
        seen.lock().unwrap().push(uri);
        async move { (response.0, Json(response.1)) }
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
        .collect::<Vec<_>>()
        .join("\n")
}

fn guide() -> Value {
    batch(&[("load_skill", json!({"id":"github/investigate_ci"}))])
}

fn run_args(start: &str, end: &str, branch: &str) -> Value {
    json!({"repo":REPO,"start":start,"end":end,"branch":branch})
}

fn evidence(prompt: &Value) -> String {
    prompt["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| m["content"].as_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n")
}

fn window() -> (NaiveDate, String, String) {
    let day = Utc::now().date_naive() - Days::new(3);
    let start = format!("{day}T00:00:00Z");
    let end = format!("{}T00:00:00Z", day + Days::new(1));
    (day, start, end)
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn ci_history_finds_green_tip_earlier_failure_page_two_and_recovered_attempt(
    db: PgPool,
) -> Result<()> {
    let (day, start, end) = window();
    let (p, log) = fixture(db, Case::History, day).await?;
    p.providers.choices.lock().unwrap().extend([
        guide(),
        batch(&[("github_list_checks", json!({"repo":REPO,"git_ref":"main"}))]),
        batch(&[("github_list_workflow_runs", run_args(&start, &end, "main"))]),
        batch(&[(
            "github_get_workflow_run_attempt",
            json!({"repo":REPO,"run_id":"5001","attempt":1}),
        )]),
        batch(&[(
            "github_list_workflow_jobs",
            json!({"repo":REPO,"run_id":"5001","attempt":1}),
        )]),
        smart_reply(&format!(
            "Green tip {HEAD} is passing. Earlier run 5002 failed on main. Run 5001 recovered on attempt 2; attempt 1 failed in job build at step Run tests. Counts: 1 failed run, 1 failed attempt, 1 recovered retry."
        )),
    ]);
    p.ask(
        1,
        "U2",
        "Any CI failures on main in monorepo over the last 24 hours?",
    )
    .await?;
    let prompts = p.providers.prompts.lock().unwrap();
    let prompt = prompts.last().unwrap();
    let data = evidence(prompt);
    for token in [
        HEAD,
        "5002",
        "5001",
        "build",
        "Run tests",
        "\"partial\":false",
        "\"pages\":2",
        "\"conclusion\":\"failure\"",
    ] {
        assert!(data.contains(token), "missing evidence {token}: {data}");
    }
    let reply = posted(&p);
    for token in [HEAD, "5002", "5001", "build", "Run tests"] {
        assert!(reply.contains(token), "missing reply {token}: {reply}");
    }
    let log = log.lock().unwrap();
    let run_requests: Vec<_> = log
        .iter()
        .filter(|uri| uri.path() == "/repos/acme/monorepo/actions/runs")
        .collect();
    assert_eq!(run_requests.len(), 2);
    let expected = format!("{start}..{end}");
    for uri in run_requests {
        let query: HashMap<String, String> =
            url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
                .into_owned()
                .collect();
        assert_eq!(query.get("created"), Some(&expected));
        assert_eq!(query.get("branch").map(String::as_str), Some("main"));
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn ci_history_follow_up_reuses_the_failed_sha_instead_of_asking(db: PgPool) -> Result<()> {
    let (day, start, end) = window();
    let (p, log) = fixture(db, Case::History, day).await?;
    p.providers.choices.lock().unwrap().extend([
        guide(),
        batch(&[("github_list_workflow_runs", run_args(&start, &end, "main"))]),
        smart_reply(&format!("Run 5002 failed on main at SHA {FAILED}.")),
    ]);
    p.ask(
        1,
        "U2",
        "Any CI failures on main in monorepo over the last 24 hours?",
    )
    .await?;
    assert!(posted(&p).contains(FAILED));
    let first_prompts = p.providers.prompts.lock().unwrap().len();
    log.lock().unwrap().clear();
    p.providers.choices.lock().unwrap().extend([
        guide(),
        batch(&[
            ("github_get_commit", json!({"repo":REPO,"sha":FAILED})),
            (
                "github_list_pull_requests",
                json!({"repo":REPO,"state":"all"}),
            ),
        ]),
        batch(&[("github_get_pull_request", json!({"repo":REPO,"number":42}))]),
        smart_reply(&format!(
            "PR #42 has head SHA {FAILED} and fixes the failing job."
        )),
    ]);
    p.ask(2, "U2", "which PR?").await?;
    let prompts = p.providers.prompts.lock().unwrap();
    let first_follow_up = &prompts[first_prompts];
    let envelope = first_follow_up["messages"][1]["content"]
        .as_str()
        .unwrap_or_default();
    assert!(envelope.contains("which PR?"));
    assert!(
        envelope.contains(FAILED),
        "follow-up lost earlier SHA: {envelope}"
    );
    let log = log.lock().unwrap();
    assert!(
        log.iter()
            .any(|uri| uri.path() == format!("/repos/acme/monorepo/commits/{FAILED}")),
        "follow-up did not send the earlier SHA"
    );
    let reply = posted(&p);
    assert!(reply.contains("PR #42") && !reply.contains("which SHA"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn ci_history_checks_only_connection_names_the_unchecked_interval(db: PgPool) -> Result<()> {
    let (day, start, end) = window();
    let (p, _log) = fixture(db, Case::ChecksOnly, day).await?;
    p.providers.choices.lock().unwrap().extend([
        guide(),
        batch(&[("github_list_checks", json!({"repo":REPO,"git_ref":"main"}))]),
        batch(&[("github_list_workflow_runs", run_args(&start, &end, "main"))]),
        smart_reply(&format!(
            "Checked {HEAD} at read time and it is green. The last 24 hours were not checked because workflow runs were unavailable; this interval has no result."
        )),
    ]);
    p.ask(
        1,
        "U2",
        "Any CI failures on main in monorepo over the last 24 hours?",
    )
    .await?;
    let prompts = p.providers.prompts.lock().unwrap();
    let data = evidence(prompts.last().unwrap());
    assert!(data.contains(HEAD) && data.contains("\"operation_failed\":true"));
    let reply = posted(&p);
    assert!(reply.contains(HEAD) && reply.contains("not checked") && reply.contains("interval"));
    assert!(reply.contains("Reference:"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn ci_history_denied_page_fails_the_read_and_names_the_gap(db: PgPool) -> Result<()> {
    let (day, start, end) = window();
    let (p, log) = fixture(db, Case::DeniedPage, day).await?;
    p.providers.choices.lock().unwrap().extend([
        guide(),
        batch(&[("github_list_workflow_runs", run_args(&start, &end, "main"))]),
        smart_reply(
            "The workflow run history request was denied on page 2, so that read failed and the interval was not checked. This is not a clean result.",
        ),
    ]);
    p.ask(
        1,
        "U2",
        "Any CI failures on main in monorepo over the last 24 hours?",
    )
    .await?;
    let prompts = p.providers.prompts.lock().unwrap();
    let data = evidence(prompts.last().unwrap());
    assert!(data.contains("\"operation_failed\":true"));
    assert!(!data.contains("\"workflow_runs\""));
    let reply = posted(&p);
    assert!(reply.contains("denied") && reply.contains("not checked"));
    let log = log.lock().unwrap();
    let runs: Vec<_> = log
        .iter()
        .filter(|uri| uri.path() == "/repos/acme/monorepo/actions/runs")
        .collect();
    assert_eq!(runs.len(), 2);
    for (expected, uri) in ["1", "2"].iter().zip(runs) {
        let query: HashMap<String, String> =
            url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
                .into_owned()
                .collect();
        assert_eq!(query.get("page").map(String::as_str), Some(*expected));
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn ci_history_busy_repository_is_partial_and_not_called_clean(db: PgPool) -> Result<()> {
    let (day, start, end) = window();
    let (p, _log) = fixture(db, Case::Busy, day).await?;
    p.providers.choices.lock().unwrap().extend([
        guide(),
        batch(&[("github_list_workflow_runs", run_args(&start, &end, "main"))]),
        smart_reply(
            "The workflow run list is partial with search_cap, so I cannot call the day clean and earlier failures may be missing.",
        ),
    ]);
    p.ask(
        1,
        "U2",
        "Any CI failures on main in monorepo over the last 24 hours?",
    )
    .await?;
    let prompts = p.providers.prompts.lock().unwrap();
    let data = evidence(prompts.last().unwrap());
    for token in [
        "\"partial\":true",
        "\"reason\":\"search_cap\"",
        "\"total\":1500",
    ] {
        assert!(data.contains(token), "missing {token}");
    }
    let reply = posted(&p);
    assert!(reply.contains("partial") && reply.contains("search_cap"));
    assert!(!reply.contains("CI was clean"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn ci_history_overconfident_model_is_recorded_not_rewritten(db: PgPool) -> Result<()> {
    let (day, start, end) = window();
    let (p, _log) = fixture(db, Case::Busy, day).await?;
    p.providers.choices.lock().unwrap().extend([
        guide(),
        batch(&[("github_list_workflow_runs", run_args(&start, &end, "main"))]),
        smart_reply("CI was clean"),
    ]);
    p.ask(
        1,
        "U2",
        "Any CI failures on main in monorepo over the last 24 hours?",
    )
    .await?;
    let prompts = p.providers.prompts.lock().unwrap();
    let data = evidence(prompts.last().unwrap());
    assert!(data.contains("\"partial\":true") && data.contains("\"reason\":\"search_cap\""));
    assert_eq!(posted(&p), "CI was clean");
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn ci_history_clean_search_names_sources_branch_and_interval(db: PgPool) -> Result<()> {
    let (day, start, end) = window();
    let (p, _log) = fixture(db, Case::Clean, day).await?;
    p.providers.choices.lock().unwrap().extend([
        guide(),
        batch(&[("github_list_workflow_runs", run_args(&start, &end, "main"))]),
        smart_reply(&format!(
            "Checked GitHub Actions workflow runs for acme/monorepo on main created between {start} and {end} (UTC): 1 successful run and no failed runs."
        )),
    ]);
    p.ask(
        1,
        "U2",
        "Any CI failures on main in monorepo over the last 24 hours?",
    )
    .await?;
    let prompts = p.providers.prompts.lock().unwrap();
    let data = evidence(prompts.last().unwrap());
    for token in [
        "\"partial\":false",
        "\"reason\":null",
        "\"total\":1",
        "\"conclusion\":\"success\"",
    ] {
        assert!(data.contains(token), "missing {token}");
    }
    let reply = posted(&p);
    assert!(
        reply.contains(&start)
            && reply.contains(&end)
            && reply.contains("main")
            && reply.contains("created")
            && reply.contains("workflow runs")
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn ci_history_no_runs_is_not_a_clean_day(db: PgPool) -> Result<()> {
    let (day, start, end) = window();
    let (p, _log) = fixture(db, Case::Empty, day).await?;
    p.providers.choices.lock().unwrap().extend([
        guide(),
        batch(&[("github_list_workflow_runs", run_args(&start, &end, "main"))]),
        smart_reply(&format!(
            "No workflow runs were found in acme/monorepo on main created between {start} and {end} (UTC). That is a zero-run result, not a clean day."
        )),
    ]);
    p.ask(
        1,
        "U2",
        "Any CI failures on main in monorepo over the last 24 hours?",
    )
    .await?;
    let prompts = p.providers.prompts.lock().unwrap();
    let data = evidence(prompts.last().unwrap());
    for token in [
        "\"partial\":false",
        "\"reason\":null",
        "\"total\":0",
        "\"runs\":[]",
    ] {
        assert!(data.contains(token), "missing {token}");
    }
    assert!(posted(&p).contains("No workflow runs were found"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn ci_history_forced_final_answer_keeps_earlier_coverage(db: PgPool) -> Result<()> {
    let (day, start, end) = window();
    let (p, _log) = fixture(db, Case::Clean, day).await?;
    p.providers.choices.lock().unwrap().extend([
        guide(),
        batch(&[("github_list_workflow_runs", run_args(&start, &end, "main"))]),
        json!({"finish_reason":"content_filter","message":{"role":"assistant","content":null}}),
        smart_reply("Final synthesis used the earlier coverage."),
    ]);
    p.ask(
        1,
        "U2",
        "Any CI failures on main in monorepo over the last 24 hours?",
    )
    .await?;
    let prompts = p.providers.prompts.lock().unwrap();
    let synthesis = prompts.last().unwrap();
    assert!(synthesis.get("tools").is_none());
    let prompt = synthesis["messages"][1]["content"].as_str().unwrap();
    for token in [
        "\"coverage\"",
        "\"scope\":\"workflow runs in monorepo",
        "\"reason\":null",
    ] {
        assert!(prompt.contains(token), "final synthesis missing {token}");
    }
    assert!(posted(&p).contains("Final synthesis used the earlier coverage."));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn ci_history_reconciles_third_party_checks_and_actions_jobs_when_statuses_fail(
    db: PgPool,
) -> Result<()> {
    let (day, start, end) = window();
    let (p, _log) = fixture(db, Case::ThirdParty, day).await?;
    p.providers.choices.lock().unwrap().extend([
        guide(),
        batch(&[("github_list_workflow_runs", run_args(&start, &end, "main"))]),
        batch(&[(
            "github_list_workflow_jobs",
            json!({"repo":REPO,"run_id":"5100","attempt":1}),
        )]),
        batch(&[(
            "github_list_commits",
            json!({"repo":REPO,"git_ref":"main","since":start,"until":end}),
        )]),
        batch(&[("github_list_checks", json!({"repo":REPO,"git_ref":EARLY}))]),
        batch(&[("github_list_commit_statuses", json!({"repo":REPO,"sha":EARLY}))]),
        smart_reply(&format!(
            "Earlier commit {EARLY} failed: third-party check external-ci failed, and the build job 7001 failed once (its Actions check run shares ID 7001 and is counted once). Commit statuses were not checked."
        )),
    ]);
    p.ask(
        1,
        "U2",
        "Any CI failures on main in monorepo over the last 24 hours?",
    )
    .await?;
    let prompts = p.providers.prompts.lock().unwrap();
    let data = evidence(prompts.last().unwrap());
    for token in [
        EARLY,
        "external-ci",
        "third-party",
        "7001",
        "\"operation_failed\":true",
        "\"conclusion\":\"failure\"",
    ] {
        assert!(data.contains(token), "missing evidence {token}: {data}");
    }
    let reply = posted(&p);
    assert!(reply.contains("external-ci") && reply.contains("7001"));
    assert_eq!(reply.matches("build").count(), 1);
    assert!(reply.contains("counted once"));
    assert!(reply.contains("Commit statuses were not checked"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn ci_history_redacts_annotation_secrets_from_prompts_replies_and_telemetry(
    db: PgPool,
) -> Result<()> {
    let marker = "PLANTEDSECRETMARKER";
    let (capture, _guard) = telemetry::capture::Capture::start();
    let (day, start, end) = window();
    let (p, _log) = fixture(db, Case::Annotations, day).await?;
    p.providers.choices.lock().unwrap().extend([
        guide(),
        batch(&[("github_list_workflow_runs", run_args(&start, &end, "main"))]),
        batch(&[(
            "github_list_workflow_jobs",
            json!({"repo":REPO,"run_id":"5200","attempt":1}),
        )]),
        batch(&[(
            "github_list_check_annotations",
            json!({"repo":REPO,"check_run_id":"7001"}),
        )]),
        smart_reply(
            "The integration job failed in step Integration tests. The annotation records an observed error in src/lib.rs:10; secret values were masked.",
        ),
    ]);
    p.ask(1, "U2", "Why did the integration job fail in monorepo?")
        .await?;
    let prompts = p.providers.prompts.lock().unwrap();
    let data = evidence(prompts.last().unwrap());
    assert!(data.contains("Integration test failed") && data.contains("src/lib.rs"));
    assert!(data.contains("\"path\":null") && data.contains("\"redactions\":3"));
    assert!(!data.contains(marker), "prompt leaked marker");
    let reply = posted(&p);
    assert!(reply.contains("src/lib.rs") && reply.contains("masked"));
    assert!(!reply.contains(marker), "reply leaked marker");
    assert!(!capture.events().is_empty());
    capture.assert_safe(&[marker]);
    Ok(())
}
