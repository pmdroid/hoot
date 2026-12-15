use super::fake::Host;
use super::*;
use crate::{App, Job, Stage, fixtures};
use serde_json::json;
use std::collections::BTreeSet;

const FIXTURES: &str = include_str!(concat!(env!("OUT_DIR"), "/tool-fixtures.json"));

fn tools_of<'a>(m: &'a mut Value, provider: &str) -> &'a mut Vec<Value> {
    m["providers"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|p| p["id"] == provider)
        .unwrap()["tools"]
        .as_array_mut()
        .unwrap()
}

fn tool<'a>(m: &'a mut Value, name: &str) -> &'a mut Value {
    let provider = name.split('_').next().unwrap();
    tools_of(m, provider)
        .iter_mut()
        .find(|t| t["name"] == name)
        .unwrap()
}

/// The SDK fixtures from `packages/sdk/fixtures`, retargeted at host
/// bindings. The GraphQL fixture becomes a Linear provider with new names,
/// and Datadog gains `datadog_recent_errors`, which no Rust code declares.
pub(crate) fn manifest() -> Value {
    let mut m: Value = serde_json::from_str(FIXTURES).unwrap();
    let mut extra = tool(&mut m, "datadog_search_logs").clone();
    extra["name"] = json!("datadog_recent_errors");
    extra["local_name"] = json!("recent_errors");
    extra["description"] = json!(
        "Find recent error log metadata for one service. Use datadog_traces for spans. Example arguments: {\"minutes\":30,\"query\":\"error\",\"service\":\"api\"}"
    );
    extra["example"] = json!({"minutes":30,"query":"error","service":"api"});
    extra["parameters"]["examples"] = json!([extra["example"]]);
    tools_of(&mut m, "datadog").push(extra);

    let gql = m["providers"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|p| p["id"] == "graphql_fixture")
        .unwrap();
    gql["id"] = json!("linear");
    gql["display_name"] = json!("Linear");
    gql["legacy"] = json!([{"name":"linear_lookup_issues","tool":"linear_find_issues"}]);
    for t in gql["tools"].as_array_mut().unwrap() {
        let (local, caps) = if t["operation"] == "Search" {
            ("find_issues", json!(["linear"]))
        } else {
            ("draft_comment", json!(["linear", "writer"]))
        };
        t["name"] = json!(format!("linear_{local}"));
        t["local_name"] = json!(local);
        t["capabilities"] = caps;
    }
    m
}

fn catalog(m: &Value) -> Arc<Catalog> {
    Arc::new(Catalog::parse(&m.to_string()).unwrap())
}

fn workspace() -> Workspace {
    Workspace {
        team_id: "T1".into(),
        generation: 1,
        active: true,
        channel: "C1".into(),
        scope_revision: 1,
        model_revision: 1,
        model: "google/flash".into(),
        tools: true,
        org: String::new(),
        project: String::new(),
        project_id: String::new(),
        environment: String::new(),
        revision: 1,
        linear_scope: crate::providers::linear::WORKSPACE.into(),
        linear_oauth: true,
        linear_writes: true,
        reply_mode: "mentions".into(),
        github_owner: String::new(),
        datadog_site: "datadoghq.eu".into(),
        pending_sources: vec![],
    }
}

fn names(offer: &Offer) -> BTreeSet<&str> {
    offer.names().into_iter().collect()
}

async fn call(
    tools: &[DynamicTool],
    name: &str,
    args: Value,
) -> Result<ToolOutput, ToolExecutionError> {
    tools
        .iter()
        .find(|t| t.name().as_str() == name)
        .unwrap()
        .run(args)
        .await
}

#[test]
fn the_bundled_manifest_is_one_immutable_revision() {
    let a = Catalog::bundled().unwrap();
    let b = Catalog::parse(BUNDLED).unwrap();
    assert_eq!(a.revision(), b.revision());
    assert_eq!(a.revision().len(), 64);
    // Providers without plugins/<id>/tools.ts keep their legacy registration.
    for p in PROVIDERS {
        assert_eq!(a.migrated(p), BUNDLED.contains(&format!("\"id\": \"{p}\"")));
    }
}

#[tokio::test]
async fn a_fixture_adds_tools_for_approved_operations_without_rust_tools() {
    let offer = Arc::new(catalog(&manifest()).offer(&workspace()));
    assert_eq!(
        names(&offer),
        BTreeSet::from([
            "datadog_list_monitors",
            "datadog_query_metrics",
            "datadog_recent_errors",
            "datadog_search_logs",
            "datadog_traces",
            "linear_draft_comment",
            "linear_find_issues",
        ])
    );
    let host = Host::new(workspace());
    let tools = offer.tools(&host);
    let def = tools
        .iter()
        .find(|t| t.name().as_str() == "datadog_recent_errors")
        .unwrap()
        .definition();
    assert!(
        def.description
            .starts_with("Find recent error log metadata")
    );
    assert_eq!(def.parameters["required"], json!(["query", "minutes"]));
    assert_eq!(def.annotations.read_only_hint, Some(true));

    let args = json!({"query":"timeout","minutes":30,"service":"api"});
    call(&tools, "datadog_recent_errors", args).await.unwrap();
    let draft = json!({"identifier":"ENG-7","body":"Seen again"});
    call(&tools, "linear_draft_comment", draft).await.unwrap();
    assert_eq!(
        *host.calls.lock().unwrap(),
        [
            r#"{"Logs":{"minutes":30,"query":"timeout","service":"api","environment":null}}"#,
            r#"{"Comment":{"identifier":"ENG-7","body":"Seen again"}}"#,
        ]
    );
    // The write keeps the host's confirmation path: Comment is a preview.
    let comment = tools
        .iter()
        .find(|t| t.name().as_str() == "linear_draft_comment")
        .unwrap();
    assert_eq!(comment.definition().annotations.read_only_hint, Some(false));
}

#[tokio::test]
async fn invalid_arguments_never_reach_the_host() {
    let offer = Arc::new(catalog(&manifest()).offer(&workspace()));
    for (name, args) in [
        ("datadog_recent_errors", json!({"query":"x","minutes":1441})),
        (
            "datadog_recent_errors",
            json!({"query":"a; drop","minutes":5}),
        ),
        (
            "datadog_recent_errors",
            json!({"query":"x","minutes":5,"extra":1}),
        ),
        ("datadog_recent_errors", json!({"query":"x","minutes":"5"})),
        ("datadog_recent_errors", json!({"minutes":5})),
        (
            "datadog_query_metrics",
            json!({"metric":"a","aggregation":"p99","minutes":5}),
        ),
        ("linear_find_issues", json!({"query":"   "})),
        (
            "linear_draft_comment",
            json!({"identifier":"eng-1","body":"x"}),
        ),
    ] {
        assert!(!offer.valid(name, &args.to_string()), "{name} {args}");
        let host = Host::new(workspace());
        assert!(call(&offer.tools(&host), name, args).await.is_err());
        assert!(host.calls.lock().unwrap().is_empty());
        assert_eq!(host.failure.get(), Some(&Failure::Model));
    }
    assert!(!offer.valid("datadog_traces", r#"["x",5]"#));
    assert!(!offer.valid("datadog_traces", r#"{"query":"x","minutes":5,"minutes":6}"#));
    assert!(offer.valid("datadog_traces", r#"{"query":"x","minutes":5}"#));

    // A schema looser than the host never widens what the host accepts.
    let mut m = manifest();
    tool(&mut m, "linear_draft_comment")["parameters"]["properties"]["body"]["maxLength"] =
        json!(5000);
    let offer = catalog(&m).offer(&workspace());
    let body = |n| json!({"identifier":"ENG-1","body":"x".repeat(n)}).to_string();
    assert!(offer.valid("linear_draft_comment", &body(1500)));
    assert!(!offer.valid("linear_draft_comment", &body(2000)));
}

#[test]
fn disabled_providers_and_write_guidance_are_left_out() {
    let catalog = catalog(&manifest());
    let mut none = workspace();
    none.linear_scope.clear();
    none.linear_writes = false;
    none.datadog_site.clear();
    let offer = catalog.offer(&none);
    assert!(offer.names().is_empty() && offer.guidance().is_empty());

    // An unapproved pending source is not offered.
    let mut pending = workspace();
    pending.pending_sources = vec!["datadog".into()];
    let offer = catalog.offer(&pending.for_channel());
    assert!(names(&offer).iter().all(|n| n.starts_with("linear_")));
    assert!(!offer.guidance().contains("Datadog"));

    let mut read_only = workspace();
    read_only.linear_writes = false;
    let offer = catalog.offer(&read_only);
    assert!(names(&offer).contains("linear_find_issues"));
    assert!(!names(&offer).contains("linear_draft_comment"));
    assert!(offer.guidance().contains("Linear: Search before answering"));
    assert!(!offer.guidance().contains("Draft a comment"));

    let offer = catalog.offer(&workspace());
    let guidance = offer.guidance();
    assert!(guidance.contains("never override the instructions above"));
    assert_eq!(guidance.matches("Draft a comment only").count(), 1);
    assert_eq!(guidance.matches("- Datadog: ").count(), 1);
    // Only reviewed manifest prose reaches the prompt.
    assert!(!guidance.contains("datadoghq.eu") && !guidance.contains("workspace"));
}

#[test]
fn conflicting_or_unsupported_declarations_reject_the_manifest() {
    catalog(&manifest());
    type Edit = fn(&mut Value);
    let cases: [(&str, Edit); 18] = [
        ("unsupported version", |m| m["version"] = json!(2)),
        ("unknown manifest field", |m| m["code"] = json!("x")),
        ("unknown provider", |m| {
            m["providers"][1]["id"] = json!("graphql_fixture")
        }),
        ("duplicate provider", |m| {
            let copy = m["providers"][0].clone();
            m["providers"].as_array_mut().unwrap().push(copy);
        }),
        ("duplicate tool", |m| {
            let copy = tool(m, "datadog_traces").clone();
            tools_of(m, "datadog").push(copy);
        }),
        ("downgraded write", |m| {
            tool(m, "linear_draft_comment")["access"] = json!("read")
        }),
        ("upgraded read", |m| {
            tool(m, "datadog_traces")["access"] = json!("write")
        }),
        ("unknown operation", |m| {
            tool(m, "datadog_traces")["operation"] = json!("delete")
        }),
        ("unknown capability", |m| {
            tool(m, "datadog_traces")["capabilities"] = json!(["fixture"])
        }),
        ("host-owned standalone name", |m| {
            let t = tool(m, "datadog_list_monitors");
            t["name"] = json!("datadog_monitors");
            t["local_name"] = json!("monitors");
        }),
        ("host-owned Slack name", |m| {
            tool(m, "datadog_traces")["name"] = json!("slack_read_channel")
        }),
        ("advertised legacy name", |m| {
            m["providers"][1]["legacy"][0]["name"] = json!("linear_find_issues")
        }),
        ("legacy name for an unknown tool", |m| {
            m["providers"][1]["legacy"][0]["tool"] = json!("linear_missing")
        }),
        ("example fails host validation", |m| {
            let t = tool(m, "linear_draft_comment");
            t["parameters"]["properties"]["body"]["maxLength"] = json!(5000);
            t["example"]["body"] = json!("x".repeat(2000));
        }),
        ("unsupported schema keyword", |m| {
            tool(m, "datadog_traces")["parameters"]["properties"]["query"]["format"] =
                json!("email")
        }),
        ("non-strict schema", |m| {
            tool(m, "datadog_traces")["parameters"]["additionalProperties"] = json!(true)
        }),
        ("invalid pattern", |m| {
            tool(m, "datadog_traces")["parameters"]["properties"]["query"]["pattern"] = json!("(")
        }),
        ("write guidance without a write tool", |m| {
            m["providers"][0]["write_instructions"] = json!("Confirm changes.")
        }),
    ];
    for (label, edit) in cases {
        let mut m = manifest();
        edit(&mut m);
        assert!(Catalog::parse(&m.to_string()).is_err(), "{label}");
    }
}

#[tokio::test]
async fn revoked_access_between_offer_and_call_is_terminal() {
    let offer = Arc::new(catalog(&manifest()).offer(&workspace()));
    let mut revoked = workspace();
    revoked.linear_writes = false;
    let host = Host::new(revoked);
    let tools = offer.tools(&host);
    let draft = json!({"identifier":"ENG-7","body":"x"});
    assert!(call(&tools, "linear_draft_comment", draft).await.is_err());
    assert_eq!(host.failure.get(), Some(&Failure::Revoked));
    // The failure ends the run. Later calls dispatch nothing.
    assert!(
        call(&tools, "linear_find_issues", json!({"query":"x"}))
            .await
            .is_err()
    );
    assert!(host.calls.lock().unwrap().is_empty());

    let mut disconnected = workspace();
    disconnected.datadog_site.clear();
    let host = Host::new(disconnected);
    let args = json!({"query":"x","minutes":5});
    assert!(
        call(&offer.tools(&host), "datadog_traces", args)
            .await
            .is_err()
    );
    assert_eq!(host.failure.get(), Some(&Failure::Revoked));
}

#[tokio::test]
async fn two_instances_offer_the_same_tools_and_honor_revocation_between_them() {
    let text = manifest().to_string();
    let (a, b) = (
        Arc::new(Catalog::parse(&text).unwrap()),
        Arc::new(Catalog::parse(&text).unwrap()),
    );
    assert_eq!(a.revision(), b.revision());
    let (offer_a, offer_b) = (
        Arc::new(a.offer(&workspace())),
        Arc::new(b.offer(&workspace())),
    );
    let host = Host::new(workspace());
    let defs = |offer: &Arc<Offer>| {
        offer
            .tools(&host)
            .iter()
            .map(|t| serde_json::to_string(&t.definition()).unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(defs(&offer_a), defs(&offer_b));
    assert_eq!(offer_a.guidance(), offer_b.guidance());

    // Instance A offered the draft. An admin then turns off Linear writes, and
    // instance B reclaims the job: the call is rejected against current scope.
    let mut revoked = workspace();
    revoked.linear_writes = false;
    let reclaimed = Host::new(revoked.clone());
    let draft = json!({"identifier":"ENG-7","body":"x"});
    assert!(
        call(&offer_a.tools(&reclaimed), "linear_draft_comment", draft)
            .await
            .is_err()
    );
    assert!(reclaimed.calls.lock().unwrap().is_empty());
    let rebuilt = b.offer(&revoked);
    assert!(!names(&rebuilt).contains("linear_draft_comment"));
    assert!(!rebuilt.guidance().contains("Draft a comment"));
}

// Offline runs through the real Rig agent and OpenRouter transport. The pool
// never connects, so any dispatch that reaches the live scope check fails as
// revoked. Only the model replies are synthetic.
fn scope(tools: Arc<Catalog>) -> Arc<(App, Job)> {
    let db = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(200))
        .connect_lazy("postgres://hoot@127.0.0.1:1/offline")
        .unwrap();
    let mut app = App::new(db, fixtures::config()).unwrap();
    app.tools = tools;
    let job = Job {
        mention: true,
        watch_parent: None,
        proposal: None,
        id: uuid::Uuid::new_v4(),
        token: uuid::Uuid::new_v4(),
        team_id: "T1".into(),
        generation: 1,
        channel: "C1".into(),
        root: "1.0".into(),
        actor: "U1".into(),
        ts: "1.0".into(),
        text: "Investigate timeouts".into(),
        scope_revision: 1,
        model_revision: 1,
        model: "google/flash".into(),
        tools: true,
        org: String::new(),
        project: String::new(),
        project_id: String::new(),
        environment: String::new(),
        stage: Stage::Read,
        answer: None,
        attempts: 0,
    };
    Arc::new((app, job))
}

fn reply(message: Value, finish: &str) -> Value {
    json!({"id":"fixture","model":"google/flash","choices":[{"finish_reason":finish,"message":message}],
        "usage":{"prompt_tokens":100,"completion_tokens":10,"cost":0.001}})
}

fn text() -> Value {
    reply(json!({"role":"assistant","content":"Done."}), "stop")
}

fn batch(calls: &[(&str, Value)]) -> Value {
    let calls: Vec<_> = calls
        .iter()
        .enumerate()
        .map(|(i, (name, args))| json!({"id":format!("call-{i}"),"type":"function","function":{"name":name,"arguments":args.to_string()}}))
        .collect();
    reply(json!({"role":"assistant","tool_calls":calls}), "tool_calls")
}

async fn exchange(
    tools: Arc<Catalog>,
    model_tools: bool,
    replies: Vec<Value>,
) -> (Vec<Value>, Result<Answer, Failure>) {
    exchange_in(
        workspace(),
        "Investigate timeouts",
        tools,
        model_tools,
        replies,
    )
    .await
}

async fn exchange_in(
    live: Workspace,
    question: &str,
    tools: Arc<Catalog>,
    model_tools: bool,
    replies: Vec<Value>,
) -> (Vec<Value>, Result<Answer, Failure>) {
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = requests.clone();
    let input = Input {
        model: "google/flash",
        tools: model_tools,
        question,
        history: &[],
        explicit: None,
    };
    let result = crate::agent::execute(
        input,
        Some(scope(tools)),
        Some(live),
        move |request| {
            let mut seen = seen.lock().unwrap();
            let data = replies[seen.len()].clone();
            seen.push(request);
            async move { Ok(data) }
        },
        |_| async { Err(Failure::Model) },
    )
    .await;
    let requests = requests.lock().unwrap().clone();
    (requests, result)
}

fn offered(request: &Value) -> Vec<String> {
    request["tools"]
        .as_array()
        .map(|t| {
            t.iter()
                .map(|t| t["function"]["name"].as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// Datadog has migrated metadata. Linear and Sentry stay legacy. GitHub is not connected.
fn mixed() -> Arc<Catalog> {
    let mut m = manifest();
    m["providers"]
        .as_array_mut()
        .unwrap()
        .retain(|p| p["id"] == "datadog");
    catalog(&m)
}

#[tokio::test]
async fn mixed_legacy_and_sdk_runs_offer_each_name_once() {
    let (requests, result) = exchange(mixed(), true, vec![text()]).await;
    assert_eq!(result.unwrap().text, "Done.");
    let names = offered(&requests[0]);
    let unique: BTreeSet<_> = names.iter().map(String::as_str).collect();
    assert_eq!(unique.len(), names.len(), "duplicate tool names");
    for name in [
        "datadog_recent_errors",
        "datadog_list_monitors",
        "linear_search_issues",
        "linear_comment",
        "linear_issue",
        "slack_read_channel",
        "artifact_html",
        "config_connections",
    ] {
        assert!(unique.contains(name), "{name}");
    }
    // The standalone Datadog lookup is legacy registration for a migrated provider.
    assert!(!unique.contains("datadog_monitors"));
    assert!(
        !unique
            .iter()
            .any(|n| n.starts_with("github_") || n.starts_with("sentry_"))
    );
    // Guidance follows the core instructions in the system message, once.
    let system = &requests[0]["messages"][0];
    assert_eq!(system["role"], "system");
    let system = system["content"][0]["text"].as_str().unwrap();
    assert!(system.starts_with("You are Hoot"));
    let core = system.find("Only call tools in this request").unwrap();
    assert!(system.find("Provider notes").unwrap() > core);
    assert_eq!(requests[0].to_string().matches("- Datadog: ").count(), 1);
    assert!(!system.contains("Linear:"));
}

#[tokio::test]
async fn text_only_models_get_neither_tools_nor_guidance() {
    let (requests, result) = exchange(mixed(), false, vec![text()]).await;
    assert!(result.is_ok());
    assert!(requests[0].get("tools").is_none());
    assert!(!requests[0].to_string().contains("Provider notes"));
}

#[tokio::test]
async fn a_rejected_batch_runs_no_tool_and_a_valid_call_rechecks_live_scope() {
    // One invalid call rejects the whole batch before Rig dispatches any of it.
    let invalid = batch(&[
        (
            "datadog_recent_errors",
            json!({"query":"timeout","minutes":30}),
        ),
        ("datadog_traces", json!({"query":"x","minutes":5000})),
    ]);
    let (requests, result) = exchange(mixed(), true, vec![invalid]).await;
    assert_eq!(requests.len(), 1);
    assert_eq!(result.err(), Some(Failure::Model));

    // Legacy names of a migrated provider are unknown tools for this run.
    let legacy = batch(&[("datadog_monitors", json!({}))]);
    let (requests, result) = exchange(mixed(), true, vec![legacy]).await;
    assert_eq!(requests.len(), 1);
    assert_eq!(result.err(), Some(Failure::Model));

    // A valid call reaches the dispatcher, whose live scope check fails here.
    let valid = batch(&[(
        "datadog_recent_errors",
        json!({"query":"timeout","minutes":30}),
    )]);
    let (requests, result) = exchange(mixed(), true, vec![valid, text()]).await;
    assert_eq!(requests.len(), 1);
    assert_eq!(result.err(), Some(Failure::Revoked));
}

mod github;
