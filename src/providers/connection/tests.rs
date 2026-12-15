use super::*;
use crate::tools::issue_key;
const WORKSPACE: &str = "workspace";
use crate::tools::{Create, Directory, IssueSearch, Project};
use axum::{Json, Router, extract::State, http::HeaderMap, routing::post};
use std::sync::{Arc, Mutex};
const ONE: &str = "11111111-2222-4333-8444-555555555555";
const TWO: &str = "22222222-2222-4333-8444-555555555555";
const TEAM: &str = "33333333-2222-4333-8444-555555555555";

fn project(id: &str, name: &str) -> Value {
    json!({"id":id,"name":name,"status":{"name":"In progress"},"teams":{"nodes":[{"id":TEAM,"key":"ENG"}],"pageInfo":{"hasNextPage":false}}})
}
fn issue() -> Value {
    json!({"id":TWO,"identifier":"ENG-42","title":"Fix timeout","state":{"name":"Done"},"project":project(ONE,"Checkout"),"team":{"key":"ENG","id":TEAM},"url":"https://linear.app/hoot/issue/ENG-42/title","description":"private"})
}
fn create() -> Create {
    Create {
        project: Some("Checkout".into()),
        team: None,
        title: "Timeout".into(),
        description: Some("Fix".into()),
    }
}
fn projects(nodes: Vec<Value>) -> Value {
    json!({"projects":{"nodes":nodes,"pageInfo":{"hasNextPage":false}}})
}

#[test]
fn credentials_and_identifiers_are_checked_before_invocation() {
    assert_eq!(
        credentials("reader:writer").unwrap(),
        ("reader", Some("writer"))
    );
    for bad in [":writer", "reader:reader", "reader:", "a:b:c"] {
        assert!(credentials(bad).is_err());
    }
    for bad in [
        "ENG-1/2",
        "ENG-0",
        "ENG--1",
        "ENG-42 OR true",
        "ENG-999999999999",
    ] {
        assert!(issue_key(bad).is_err());
    }
}

#[tokio::test]
async fn bundled_plugin_checks_issue_scope_and_redacts_private_fields() -> Result<()> {
    let input = |id: &str, i: Value| json!({"operation":"issue","args":{"identifier":id},"results":[{"issue":i}]});
    let row = crate::plugins::run(
        &crate::broker::bundled_source("linear").unwrap(),
        input("ENG-42", issue()),
    )
    .await?;
    assert_eq!(row["done"]["link"], "https://linear.app/hoot/issue/ENG-42");
    assert_eq!(row["done"]["data"]["project"], "Checkout");
    assert!(!row.to_string().contains("private"));
    let mut bad = issue();
    bad["team"]["key"] = json!("QA");
    assert!(
        crate::plugins::run(
            &crate::broker::bundled_source("linear").unwrap(),
            input("ENG-42", bad)
        )
        .await
        .is_err()
    );
    Ok(())
}

type Calls = Arc<Mutex<Vec<(String, Value)>>>;
async fn stub(
    State(calls): State<Calls>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    let key = headers["authorization"].to_str().unwrap();
    calls.lock().unwrap().push((key.to_string(), body.clone()));
    let query = body["query"].as_str().unwrap();
    let data = if query.contains("HootAccess") {
        json!({"organization":{"id":if key=="foreign"{TWO}else{ONE}},"teams":{"nodes":[]},"projects":{"nodes":[]}})
    } else if query.contains("HootProjects") {
        if body["variables"]["after"] == "next" {
            projects(vec![project(TWO, "Backend")])
        } else {
            json!({"projects":{"nodes":[project(ONE,"Checkout")],"pageInfo":{"hasNextPage":true,"endCursor":"next"}}})
        }
    } else if query.contains("HootOpen") {
        let mut i = issue();
        i["project"] = Value::Null;
        i["state"] = json!({"name":"Todo","type":"unstarted"});
        json!({"issues":{"nodes":[i],"pageInfo":{"hasNextPage":true,"endCursor":"next"}}})
    } else if query.contains("HootTeam") {
        json!({"teams":{"nodes":[{"id":TEAM,"key":"ENG","name":"Engineering"}],"pageInfo":{"hasNextPage":false}}})
    } else if query.contains("HootProject") {
        projects(vec![project(ONE, "Checkout")])
    } else if query.contains("HootSearch") {
        let mut other = issue();
        other["project"] = project(TWO, "Backend");
        let mut rows = vec![issue()];
        if body["variables"]["filter"]["project"].is_null() {
            rows.push(other)
        }
        json!({"issues":{"nodes":rows,"pageInfo":{"hasNextPage":false}}})
    } else if query.contains("HootIssue") {
        json!({"issue":issue()})
    } else if query.contains("issueCreate") {
        let mut i = issue();
        if body["variables"]["input"].get("projectId").is_none() {
            i["project"] = Value::Null;
        }
        json!({"issueCreate":{"issue":i,"success":true}})
    } else {
        return Json(json!({"errors":[{"message":"private"}]}));
    };
    Json(json!({"data":data}))
}

#[tokio::test]
async fn live_directory_search_and_confirmed_creation_use_server_ids() -> Result<()> {
    let _guard = crate::providers::apps::LOG_TEST.lock().await;
    logs_distinguish_empty_and_partial_without_request_or_response_content().await?;
    let calls = Calls::default();
    let router = Router::new()
        .route("/", post(stub))
        .with_state(calls.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut client = crate::providers::new(reqwest::Client::builder().no_proxy().build()?);
    client.graphql_endpoint = Some(format!("http://{}", listener.local_addr()?));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let key = "reader:writer";
    assert!(
        read(&client, "reader:foreign", WORKSPACE, None)
            .await
            .is_err()
    );
    assert!(read(&client, key, "project", None).await.is_err());
    read(&client, key, WORKSPACE, None).await?;
    read(&client, "Bearer example", WORKSPACE, Some("ENG-42")).await?;
    let mut d = Directory {
        query: None,
        after: None,
    };
    let page = query(&client, key, WORKSPACE, &Action::Projects(d.clone()), None).await?;
    assert_eq!(page.data["next_cursor"], "next");
    d.after = Some("next".into());
    let page = query(&client, key, WORKSPACE, &Action::Projects(d.clone()), None).await?;
    assert_eq!(page.data["projects"][0]["name"], "Backend");
    d.after = None;
    let teams = query(&client, key, WORKSPACE, &Action::Teams(d), None).await?;
    assert_eq!(teams.data["teams"][0]["key"], "ENG");
    let details = query(
        &client,
        key,
        WORKSPACE,
        &Action::GetProject(Project {
            project: ONE.into(),
        }),
        None,
    )
    .await?;
    assert_eq!(details.data["name"], "Checkout");
    for (project, count) in [(None, 2), (Some("Checkout".into()), 1)] {
        let action = Action::Search(IssueSearch {
            project,
            query: "timeout".into(),
        });
        let rows = query(&client, key, WORKSPACE, &action, None).await?;
        assert_eq!(rows.data["issues"].as_array().unwrap().len(), count);
    }
    let open = |team: &str| {
        Action::OpenIssues(crate::tools::OpenIssues {
            team: Some(team.into()),
            after: Some("cursor".into()),
        })
    };
    let page = query(&client, key, WORKSPACE, &open("ENG"), None)
        .await?
        .data;
    assert_eq!(page["issues"][0]["identifier"], "ENG-42");
    assert!(page["issues"][0]["project"].is_null());
    assert_eq!(page["next_cursor"], "next");
    assert!(
        query(&client, key, WORKSPACE, &open("QA"), None)
            .await
            .is_err()
    );
    let team_only = Action::Create(Create {
        project: None,
        team: Some("ENG".into()),
        ..create()
    });
    let destination = query(&client, key, WORKSPACE, &team_only, None).await?.data;
    assert_eq!(destination["team_id"], TEAM);
    query(&client, key, WORKSPACE, &team_only, Some(&destination)).await?;
    {
        let log = calls.lock().unwrap();
        let input = &log.last().unwrap().1["variables"]["input"];
        assert_eq!(input["teamId"], TEAM);
        assert!(input.get("projectId").is_none());
        assert!(log.iter().any(|(_, b)| b["variables"]["after"] == "cursor"
            && b["variables"]["filter"]["team"]["key"]["eq"] == "ENG"
            && b["variables"]["filter"]["state"]["type"]["in"]
                == json!(["triage", "backlog", "unstarted", "started"])));
    }
    let a = Action::Create(create());
    let target = query(&client, key, WORKSPACE, &a, None).await?.data;
    assert!(
        query(&client, "reader", WORKSPACE, &a, Some(&target))
            .await
            .is_err()
    );
    query(&client, key, WORKSPACE, &a, Some(&target)).await?;
    let log = calls.lock().unwrap();
    let (writer, body) = log.last().unwrap();
    assert_eq!(writer, "writer");
    assert_eq!(body["variables"]["input"]["projectId"], ONE);
    assert_eq!(body["variables"]["input"]["teamId"], TEAM);
    assert!(
        log.iter()
            .any(|(k, b)| k == "Bearer example" && b["variables"]["id"] == "ENG-42")
    );
    assert!(
        log.iter()
            .any(|(_, b)| b["variables"]["filter"]["name"]["eqIgnoreCase"] == "Checkout")
    );
    assert!(
        log.iter()
            .any(|(_, b)| b["variables"]["filter"]["id"]["eq"] == ONE)
    );
    server.abort();
    Ok(())
}

// Run before the other HTTP cases so they cannot race registration of the same tracing callsite.
// A Linear projects lookup through the bundled plugin: zero projects, HTTP
// 200 with GraphQL errors (with and without data), and HTTP rejections are
// all distinct. Planted secrets in the credential, the query and vendor
// errors never reach the log.
async fn logs_distinguish_empty_and_partial_without_request_or_response_content() -> Result<()> {
    let (log, _guard) = crate::telemetry::capture::Capture::start();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut client = crate::providers::new(reqwest::Client::builder().no_proxy().build()?);
    client.graphql_endpoint = Some(format!("http://{}", listener.local_addr()?));
    let replies = Arc::new(Mutex::new(vec![
        (401, json!({"errors":[{"message":"private-unauthorized"}]})),
        (400, json!({"errors":[{"message":"private-bad-request"}]})),
        (
            200,
            json!({"errors":[{"message":"private-forbidden","extensions":{"code":"FORBIDDEN"}}]}),
        ),
        (
            200,
            json!({"data":projects(vec![]),"errors":[{"message":"private-error"}]}),
        ),
        (200, json!({"data":projects(vec![])})),
    ]));
    let queue = replies.clone();
    let router = Router::new().route(
        "/",
        post(move || {
            let (status, body) = queue.lock().unwrap().pop().unwrap();
            async move { (reqwest::StatusCode::from_u16(status).unwrap(), Json(body)) }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let ask = Action::Projects(Directory {
        query: Some("private-filter".into()),
        after: None,
    });
    let mut ok = Vec::new();
    for _ in 0..5 {
        let r = query(&client, "Bearer private-secret", WORKSPACE, &ask, None).await;
        ok.push(r.is_ok());
    }
    server.abort();
    assert_eq!(ok, [true, false, false, false, false]);
    let lines = log.lines("provider.request");
    assert_eq!(lines.len(), 5, "{:?}", log.events());
    let expect = [
        &["outcome=empty", "count=0", "empty=true"][..],
        &["outcome=error", "reason=graphql_partial"],
        &["outcome=error", "reason=graphql_errors"],
        &["outcome=error", "reason=http_rejected", "status=400"],
        &[
            "outcome=error",
            "reason=unauthorized",
            "status=401",
            "hint=",
        ],
    ];
    for (line, fields) in lines.iter().zip(expect) {
        assert!(
            line.contains("provider=linear") && line.contains("operation=projects"),
            "{line}"
        );
        for field in fields {
            assert!(line.contains(field), "{field} missing in {line}");
        }
    }
    // An error never reports a count or an empty flag.
    assert!(
        lines[1..]
            .iter()
            .all(|l| !l.contains("empty=") && !l.contains("count="))
    );
    log.assert_safe(&["private-", "Bearer"]);
    Ok(())
}

#[tokio::test]
async fn temporary_graphql_errors_retry_reads_but_never_confirmed_writes() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let _guard = crate::providers::apps::LOG_TEST.lock().await;
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    let router = Router::new().route(
        "/",
        post(move || {
            let n = calls.fetch_add(1, Ordering::Relaxed);
            async move {
                if n == 1 {
                    Json(json!({"data":projects(vec![])}))
                } else {
                    Json(json!({"errors":[{"extensions":{"code":"RATELIMITED"}}]}))
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut client = crate::providers::new(reqwest::Client::builder().no_proxy().build()?);
    client.graphql_endpoint = Some(format!("http://{}", listener.local_addr()?));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let key = "reader:writer";
    query(
        &client,
        key,
        WORKSPACE,
        &Action::Projects(Directory {
            query: None,
            after: None,
        }),
        None,
    )
    .await?;
    let target = json!({"team":"ENG","team_id":TEAM,"project":ONE});
    assert!(
        query(
            &client,
            key,
            WORKSPACE,
            &Action::Create(create()),
            Some(&target)
        )
        .await
        .is_err()
    );
    server.abort();
    assert_eq!(count.load(Ordering::Relaxed), 3);
    Ok(())
}
