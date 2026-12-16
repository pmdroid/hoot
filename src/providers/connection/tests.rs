use super::*;
use crate::tools::issue_key;
const WORKSPACE: &str = "workspace";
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
async fn query(
    client: &crate::providers::Client,
    key: &str,
    op: &str,
    input: Value,
    target: Option<&Value>,
) -> Result<Summary> {
    let (reader, writer) = credentials(key)?;
    let key = if target.is_some() {
        writer.context("writer")?
    } else {
        reader
    };
    invoke(client, key, op, json!({"input":input,"target":target})).await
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

fn mcp_envelope(value: Value) -> Value {
    json!({"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":value.to_string()}]}})
}

fn mcp_issue() -> Value {
    json!({"id":"ENG-42","uuid":TWO,"title":"Fix timeout","status":"Done","statusType":"completed",
        "team":"Engineering","teamId":TEAM,"project":"Checkout","projectId":ONE,
        "url":"https://linear.app/hoot/issue/ENG-42/title","attachments":[]})
}

fn mcp_project(uuid: &str, name: &str) -> Value {
    json!({"id":"P-PAS-184","uuid":uuid,"name":name,"status":{"name":"In progress"},
        "teams":[{"id":TEAM,"key":"ENG"}],"startDate":null,"targetDate":null})
}

#[tokio::test]
async fn bundled_plugin_checks_issue_scope_and_redacts_private_fields() -> Result<()> {
    let input = |id: &str, row: Value| json!({"operation":"issue","args":{"identifier":id},"results":[mcp_envelope(row)]});
    let row = crate::plugins::run(
        &crate::broker::bundled_source("linear").unwrap(),
        input("ENG-42", mcp_issue()),
    )
    .await?;
    assert_eq!(row["done"]["link"], "https://linear.app/hoot/issue/ENG-42");
    assert_eq!(row["done"]["data"]["project"], "Checkout");
    assert!(!row.to_string().contains("private"));
    let mut bad = mcp_issue();
    bad["id"] = json!("OPS-42");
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
    if let Some(method) = body["method"].as_str() {
        if method == "server/discover" {
            return Json(json!({"jsonrpc":"2.0","id":body["id"],"result":{
                "resultType":"complete","capabilities":{"tools":{}},"ttlMs":60000,
                "cacheScope":"public","acceptedVersion":"2026-07-28",
                "supportedVersions":["2026-07-28","2025-11-25"]}}));
        }
        assert_eq!(method, "tools/call");
        let name = body["params"]["name"].as_str().unwrap();
        let args = &body["params"]["arguments"];
        let value = match name {
            "get_issue" => {
                assert_eq!(args["id"], "ENG-42");
                mcp_issue()
            }
            "list_projects" => {
                if args["cursor"] == "next" {
                    json!({"projects":[mcp_project(TWO,"Backend")],"hasNextPage":false})
                } else {
                    json!({"projects":[mcp_project(ONE,"Checkout")],"hasNextPage":true,"cursor":"next"})
                }
            }
            "list_teams" => {
                json!({"teams":[{"id":TEAM,"key":"ENG","name":"Engineering"}],"hasNextPage":false})
            }
            "get_project" => mcp_project(ONE, "Checkout"),
            _ => panic!("unexpected MCP tool {name}"),
        };
        return Json(json!({"jsonrpc":"2.0","id":body["id"],"result":{
            "content":[{"type":"text","text":value.to_string()}]}}));
    }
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
    let id = json!({"identifier":"ENG-42"});
    query(&client, "Bearer example", "issue", id, None).await?;
    let page = query(&client, key, "Projects", json!({}), None).await?;
    assert_eq!(page.data["next_cursor"], "next");
    let page = query(&client, key, "Projects", json!({"after":"next"}), None).await?;
    assert_eq!(page.data["projects"][0]["name"], "Backend");
    let teams = query(&client, key, "Teams", json!({}), None).await?;
    assert_eq!(teams.data["teams"][0]["key"], "ENG");
    let details = query(&client, key, "GetProject", json!({"project":ONE}), None).await?;
    assert_eq!(details.data["name"], "Checkout");
    for (project, count) in [(None, 2), (Some("Checkout"), 1)] {
        let args = json!({"project":project,"query":"timeout"});
        let rows = query(&client, key, "Search", args, None).await?;
        assert_eq!(rows.data["issues"].as_array().unwrap().len(), count);
    }
    let open = |team: &str| json!({"team":team,"after":"cursor"});
    let page = query(&client, key, "OpenIssues", open("ENG"), None)
        .await?
        .data;
    assert_eq!(page["issues"][0]["identifier"], "ENG-42");
    assert!(page["issues"][0]["project"].is_null());
    assert_eq!(page["next_cursor"], "next");
    assert!(
        query(&client, key, "OpenIssues", open("QA"), None)
            .await
            .is_err()
    );
    let team = json!({"team":"ENG","title":"Timeout"});
    let destination = query(&client, key, "Create", team.clone(), None)
        .await?
        .data;
    assert_eq!(destination["team_id"], TEAM);
    query(&client, key, "Create", team, Some(&destination)).await?;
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
    let a = json!({"project":"Checkout","title":"Timeout","description":"Fix"});
    let target = query(&client, key, "Create", a.clone(), None).await?.data;
    assert!(
        query(&client, "reader", "Create", a.clone(), Some(&target))
            .await
            .is_err()
    );
    query(&client, key, "Create", a.clone(), Some(&target)).await?;
    let log = calls.lock().unwrap();
    let (writer, body) = log.last().unwrap();
    assert_eq!(writer, "writer");
    assert_eq!(body["variables"]["input"]["projectId"], ONE);
    assert_eq!(body["variables"]["input"]["teamId"], TEAM);
    assert!(log.iter().any(|(k, b)| {
        k == "Bearer example"
            && b["params"]["name"] == "get_issue"
            && b["params"]["arguments"]["id"] == "ENG-42"
    }));
    assert!(
        log.iter()
            .any(|(_, b)| b["variables"]["filter"]["name"]["eqIgnoreCase"] == "Checkout")
    );
    assert!(log.iter().any(|(_, b)| {
        b["params"]["name"] == "get_project" && b["params"]["arguments"]["query"] == ONE
    }));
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
            json!({"data":{"issues":{"nodes":[],"pageInfo":{"hasNextPage":false}}},"errors":[{"message":"private-error"}]}),
        ),
        (
            200,
            json!({"data":{"issues":{"nodes":[],"pageInfo":{"hasNextPage":false}}}}),
        ),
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
    let ask = json!({"team":"ENG"});
    let mut ok = Vec::new();
    for _ in 0..5 {
        let key = "Bearer private-secret";
        let r = query(&client, key, "OpenIssues", ask.clone(), None).await;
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
            line.contains("provider=linear") && line.contains("operation=open_issues"),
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
                    Json(json!({"data":{"issues":{"nodes":[],"pageInfo":{"hasNextPage":false}}}}))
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
    query(&client, key, "OpenIssues", json!({"team":"ENG"}), None).await?;
    let target = json!({"team":"ENG","team_id":TEAM,"project":ONE});
    assert!(
        query(
            &client,
            key,
            "Create",
            json!({"title":"Timeout","project":"Checkout"}),
            Some(&target)
        )
        .await
        .is_err()
    );
    server.abort();
    assert_eq!(count.load(Ordering::Relaxed), 3);
    Ok(())
}
