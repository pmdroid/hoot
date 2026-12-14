use super::*;
use crate::tools::{Comment, Create, Directory, IssueSearch, Project, Status};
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
fn issue_lookup_checks_team_key_url_and_omits_private_fields() {
    let mut i = issue();
    let row = issue_summary(&i, "ENG-42").unwrap();
    assert_eq!(row.link, "https://linear.app/hoot/issue/ENG-42");
    assert_eq!(row.data["project"], "Checkout");
    assert!(!row.data.to_string().contains("private"));
    i["project"] = Value::Null;
    assert!(issue_summary(&i, "ENG-42").unwrap().data["project"].is_null());
    assert!(issue_summary(&i, "ENG-43").is_err());
    i["team"]["key"] = json!("QA");
    assert!(issue_summary(&i, "ENG-42").is_err());
    i["team"]["key"] = json!("ENG");
    i["url"] = json!("https://example.org/hoot/issue/ENG-42");
    assert!(issue_summary(&i, "ENG-42").is_err());
    for malformed in [
        "ENG-1/2",
        "ENG-0",
        "ENG--1",
        "ENG-42 OR true",
        "ENG-999999999999",
    ] {
        assert!(issue_key(malformed).is_err())
    }
}
#[test]
fn destination_must_be_unique_even_on_a_partial_page() {
    let mut c = create();
    let mut result = projects(vec![project(ONE, "Checkout"), project(TWO, "Checkout")]);
    let resolve =
        |v: &Value, c: &Create| discovery::resolve(v, c.project.as_deref(), Some(c)).unwrap();
    assert!(resolve(&result, &c)["clarification"].is_string());
    result = projects(vec![project(ONE, "Checkout")]);
    result["projects"]["pageInfo"]["hasNextPage"] = json!(true);
    assert!(resolve(&result, &c)["clarification"].is_string());
    result["projects"]["pageInfo"]["hasNextPage"] = json!(false);
    assert_eq!(resolve(&result, &c)["team_id"], TEAM);
    result["projects"]["nodes"][0]["teams"]["nodes"]
        .as_array_mut()
        .unwrap()
        .push(json!({"key":"OPS","id":TWO}));
    assert!(resolve(&result, &c)["clarification"].is_string());
    c.team = Some("OPS".into());
    assert_eq!(resolve(&result, &c)["team_id"], TWO);
    c.team = Some("OTHER".into());
    assert!(resolve(&result, &c)["clarification"].is_string());
    assert!(resolve(&projects(vec![]), &c)["clarification"].is_string());
}
#[test]
fn credentials_and_mutations_stay_separate() {
    assert_eq!(
        credentials("reader:writer").unwrap(),
        ("reader", Some("writer"))
    );
    for bad in [":writer", "reader:reader", "reader:", "a:b:c"] {
        assert!(credentials(bad).is_err())
    }
    let target = json!({"project":ONE,"team_id":TEAM,"issue_id":"i","state_id":"s"});
    for (action, key, expected) in [
        (
            Action::Comment(Comment {
                identifier: "ENG-1".into(),
                body: "new body".into(),
            }),
            "commentCreate",
            json!({"input":{"issueId":"i","body":"new body"}}),
        ),
        (
            Action::Create(create()),
            "issueCreate",
            json!({"input":{"teamId":TEAM,"projectId":ONE,"title":"Timeout","description":"Fix"}}),
        ),
        (
            Action::Status(Status {
                identifier: "ENG-1".into(),
                status: "Done".into(),
            }),
            "issueUpdate",
            json!({"id":"i","input":{"stateId":"s"}}),
        ),
    ] {
        let (op, req) = mutation(&action, &target).unwrap();
        assert_eq!(op, key);
        assert_eq!(req["variables"], expected);
    }
    assert!(pull("https://github.com/owner/repo/pull/42"));
    assert!(!pull("https://github.com/owner/repo/pull/42?private"));
    assert!(!pull("https://example.org/owner/repo/pull/42"));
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
    client.linear_endpoint = Some(format!("http://{}", listener.local_addr()?));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let key = "reader:writer";
    assert!(
        read(&client, "reader:foreign", WORKSPACE, None)
            .await
            .is_err()
    );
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
async fn logs_distinguish_empty_and_partial_without_request_or_response_content() -> Result<()> {
    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let log = Capture::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    tracing::callsite::rebuild_interest_cache();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut client = crate::providers::new(reqwest::Client::builder().no_proxy().build()?);
    client.linear_endpoint = Some(format!("http://{}", listener.local_addr()?));
    let router = Router::new().route(
        "/",
        post(|Json(body): Json<Value>| async move {
            let mut res = json!({"data":projects(vec![])});
            if body["partial"] == true {
                res["errors"] = json!([{"message":"private-error"}]);
            }
            Json(res)
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    for partial in [false, true] {
        let r = graphql(
            &client,
            "Bearer private-secret",
            "projects",
            json!({"partial":partial,"query":"private-filter"}),
        )
        .await;
        assert_eq!(r.is_err(), partial);
    }
    server.abort();
    let output = String::from_utf8(log.0.lock().unwrap().clone())?;
    assert!(
        output.contains("ok=true") && output.contains("empty=true") && output.contains("ok=false")
    );
    assert!(!output.contains("private-"));
    Ok(())
}
