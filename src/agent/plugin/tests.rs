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
    let provider = m["providers"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["id"].as_str())
        .filter(|id| name.starts_with(&format!("{id}_")))
        .max_by_key(|id| id.len())
        .unwrap()
        .to_owned();
    tools_of(m, &provider)
        .iter_mut()
        .find(|t| t["name"] == name)
        .unwrap()
}

pub(crate) mod generic;

/// The SDK fixtures from `packages/sdk/fixtures`, retargeted at host
/// bindings. Datadog gains `datadog_recent_errors`, which no Rust code
/// declares. The GraphQL fixture keeps its SDK names. The generic memo
/// fixture is left out here; see [`generic`].
pub(crate) fn manifest() -> Value {
    let mut m: Value = serde_json::from_str(FIXTURES).unwrap();
    m["providers"]
        .as_array_mut()
        .unwrap()
        .retain(|p| p["id"] != "memo_fixture" && p["id"] != "http_fixture");
    let mut extra = tool(&mut m, "datadog_search_logs").clone();
    extra["name"] = json!("datadog_recent_errors");
    extra["local_name"] = json!("recent_errors");
    extra["description"] = json!(
        "Find recent error log metadata for one service. Use datadog_search_traces for spans. Example arguments: {\"minutes\":30,\"query\":\"error\",\"service\":\"api\"}"
    );
    extra["example"] = json!({"minutes":30,"query":"error","service":"api"});
    extra["parameters"]["examples"] = json!([extra["example"]]);
    tools_of(&mut m, "datadog").push(extra);
    // The SDK GraphQL fixture declares no output schemas, which the host
    // requires of a generic tool. Give each a small closed one.
    for t in tools_of(&mut m, "graphql_fixture") {
        let issue = json!({"type":"object","additionalProperties":false,
            "properties":{"identifier":{"type":"string","maxLength":40},"title":{"type":"string","maxLength":200}},
            "required":["identifier","title"]});
        t["output"] = if t["operation"] == "Search" {
            json!({"type":"object","additionalProperties":false,
                "properties":{"issues":{"type":"array","maxItems":10,"items":issue},"more":{"type":"boolean"}},
                "required":["issues","more"]})
        } else {
            // A byte budget like the host-typed comment bodies, so the
            // byte-limit checks below have something to enforce.
            t["parameters"]["properties"]["body"]["x-maxUtf8Bytes"] = json!(1500);
            json!({"type":"object","additionalProperties":false,
                "properties":{"identifier":{"type":"string","maxLength":40}},"required":["identifier"]})
        };
    }

    m
}

/// The offline grants for `w`, with the legacy Linear test switches
/// (`linear_scope`, `linear_writes`) granting the SDK GraphQL fixture.
pub(crate) fn granted(w: Workspace) -> Workspace {
    let mut w = fixtures::granted(w);
    for g in w.grants.0.iter_mut().filter(|g| g.plugin == "linear") {
        g.plugin = "graphql_fixture".into();
        for c in &mut g.capabilities {
            if c == "linear" {
                *c = "fixture".into();
            }
        }
    }
    w
}

fn catalog(m: &Value) -> Arc<Catalog> {
    Arc::new(Catalog::parse(&m.to_string()).unwrap())
}

fn workspace() -> Workspace {
    granted(Workspace {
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
        linear_scope: "workspace".into(),
        linear_oauth: true,
        linear_writes: true,
        reply_mode: "mentions".into(),
        new_channel_mode: "mentions".into(),
        new_channel_mode_locked: false,
        github_owner: String::new(),
        datadog_site: "datadoghq.eu".into(),
        pending_sources: vec![],
        grants: Default::default(),
    })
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
}

#[tokio::test]
async fn a_fixture_adds_tools_for_approved_operations_without_rust_tools() {
    let offer = Arc::new(catalog(&manifest()).offer(&workspace()));
    assert_eq!(
        names(&offer),
        BTreeSet::from([
            "datadog_get_monitor",
            "datadog_list_monitors",
            "datadog_list_alerting_monitors",
            "datadog_query_metrics",
            "datadog_query_metrics_range",
            "datadog_search_events",
            "datadog_search_logs_range",
            "datadog_search_traces_range",
            "datadog_recent_errors",
            "datadog_search_logs",
            "datadog_search_traces",
            "graphql_fixture_comment",
            "graphql_fixture_search_issues",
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
    // The GraphQL fixture has no reviewed broker declaration, so its planner
    // runs offline and cannot complete; the dispatched call is still recorded.
    let draft = json!({"identifier":"ENG-7","body":"Seen again"});
    let _ = call(&tools, "graphql_fixture_comment", draft).await;
    let calls = host.calls.lock().unwrap().clone();
    let log: Value = serde_json::from_str(&calls[0]).unwrap();
    assert_eq!(log["operation"], "logs");
    assert_eq!(
        log["args"],
        json!({"minutes":30,"query":"timeout","service":"api"})
    );
    let saved: Invocation = serde_json::from_str(&calls[1]).unwrap();
    assert_eq!(saved.operation, "Comment");
    // The write keeps the host's confirmation path: Comment is a preview.
    let comment = tools
        .iter()
        .find(|t| t.name().as_str() == "graphql_fixture_comment")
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
        ("graphql_fixture_search_issues", json!({"query":"   "})),
        (
            "graphql_fixture_comment",
            json!({"identifier":"eng-1","body":"x"}),
        ),
    ] {
        assert!(!offer.valid(name, &args.to_string()), "{name} {args}");
        let host = Host::new(workspace());
        assert!(call(&offer.tools(&host), name, args).await.is_err());
        assert!(host.calls.lock().unwrap().is_empty());
        assert_eq!(host.failure.get(), Some(&Failure::Model));
    }
    assert!(!offer.valid(
        "graphql_fixture_search_issues",
        r#"{"query":"one","qu\u0065ry":"two"}"#
    ));
    assert!(!offer.valid("datadog_search_traces", r#"["x",5]"#));
    assert!(!offer.valid(
        "datadog_search_traces",
        r#"{"query":"x","minutes":5,"minutes":6}"#
    ));
    assert!(offer.valid("datadog_search_traces", r#"{"query":"x","minutes":5}"#));

    // A looser character limit still enforces the declared byte limit.
    let mut m = manifest();
    tool(&mut m, "graphql_fixture_comment")["parameters"]["properties"]["body"]["maxLength"] =
        json!(5000);
    let offer = catalog(&m).offer(&workspace());
    let body = |n| json!({"identifier":"ENG-1","body":"x".repeat(n)}).to_string();
    assert!(offer.valid("graphql_fixture_comment", &body(1500)));
    assert!(!offer.valid("graphql_fixture_comment", &body(2000)));
}

#[test]
fn disabled_providers_and_write_guidance_are_left_out() {
    let catalog = catalog(&manifest());
    let mut none = workspace();
    none.linear_scope.clear();
    none.linear_writes = false;
    none.datadog_site.clear();
    let offer = catalog.offer(&granted(none));
    assert!(offer.names().is_empty() && offer.guidance().is_empty());

    // An unapproved pending source is not offered.
    let mut pending = workspace();
    pending.pending_sources = vec!["datadog".into()];
    let offer = catalog.offer(&granted(pending));
    assert!(
        names(&offer)
            .iter()
            .all(|n| n.starts_with("graphql_fixture_"))
    );
    assert!(!offer.guidance().contains("Datadog"));

    let mut read_only = workspace();
    read_only.linear_writes = false;
    let offer = catalog.offer(&granted(read_only));
    assert!(names(&offer).contains("graphql_fixture_search_issues"));
    assert!(!names(&offer).contains("graphql_fixture_comment"));
    assert!(
        offer
            .guidance()
            .contains("GraphQL fixture: Search before answering")
    );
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
    let cases: [(&str, Edit); 22] = [
        ("unsupported version", |m| m["version"] = json!(1)),
        ("provider without bindings or a bundle", |m| {
            m["providers"][1]["id"] = json!("unknown_plugin");
            for t in m["providers"][1]["tools"].as_array_mut().unwrap() {
                let local = t["local_name"].as_str().unwrap().to_owned();
                t["name"] = json!(format!("unknown_plugin_{local}"));
            }
        }),
        ("operation the planner does not list", |m| {
            m["providers"][0]["operations"] = json!(["alerts", "logs", "metrics", "monitors"])
        }),
        ("duplicate planner operation", |m| {
            m["providers"][0]["operations"]
                .as_array_mut()
                .unwrap()
                .push(json!("logs"))
        }),
        ("missing planner operations", |m| {
            m["providers"][0]
                .as_object_mut()
                .unwrap()
                .remove("operations");
        }),
        ("unknown manifest field", |m| m["code"] = json!("x")),
        ("provider id that does not match its tools", |m| {
            m["providers"][1]["id"] = json!("mismatched_fixture")
        }),
        ("duplicate provider", |m| {
            let copy = m["providers"][0].clone();
            m["providers"].as_array_mut().unwrap().push(copy);
        }),
        ("duplicate tool", |m| {
            let copy = tool(m, "datadog_search_traces").clone();
            tools_of(m, "datadog").push(copy);
        }),
        ("downgraded write", |m| {
            tool(m, "graphql_fixture_comment")["access"] = json!("read")
        }),
        ("upgraded read", |m| {
            tool(m, "datadog_search_traces")["access"] = json!("write")
        }),
        ("unknown operation", |m| {
            tool(m, "datadog_search_traces")["operation"] = json!("delete")
        }),
        ("malformed capability", |m| {
            tool(m, "datadog_search_traces")["capabilities"] = json!(["Fixture!"])
        }),
        ("capability that bypasses grants", |m| {
            tool(m, "datadog_search_traces")["capabilities"] = json!(["always"])
        }),
        ("host-owned Slack name", |m| {
            tool(m, "datadog_search_traces")["name"] = json!("slack_read_channel")
        }),
        ("advertised legacy name", |m| {
            m["providers"][1]["legacy"][0]["name"] = json!("graphql_fixture_search_issues")
        }),
        ("legacy name for an unknown tool", |m| {
            m["providers"][1]["legacy"][0]["tool"] = json!("graphql_fixture_missing")
        }),
        ("example fails host validation", |m| {
            let t = tool(m, "graphql_fixture_comment");
            t["parameters"]["properties"]["body"]["maxLength"] = json!(5000);
            t["example"]["body"] = json!("x".repeat(2000));
        }),
        ("unsupported schema keyword", |m| {
            tool(m, "datadog_search_traces")["parameters"]["properties"]["query"]["format"] =
                json!("email")
        }),
        ("non-strict schema", |m| {
            tool(m, "datadog_search_traces")["parameters"]["additionalProperties"] = json!(true)
        }),
        ("invalid pattern", |m| {
            tool(m, "datadog_search_traces")["parameters"]["properties"]["query"]["pattern"] =
                json!("(")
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

#[test]
fn a_capability_no_grant_names_keeps_the_tool_hidden() {
    // Capabilities are not a host list. A tool needing one that no approved
    // grant of its own plugin names is simply never offered.
    let mut m = manifest();
    tool(&mut m, "datadog_search_traces")["capabilities"] = json!(["datadog", "fixture"]);
    let offer = catalog(&m).offer(&workspace());
    assert!(!names(&offer).contains("datadog_search_traces"));
    assert!(names(&offer).contains("datadog_search_logs"));

    // Another plugin's grant never satisfies it either.
    let mut w = workspace();
    w.grants.0[0].capabilities.push("fixture".into());
    assert_ne!(w.grants.0[0].plugin, "datadog");
    assert!(!names(&catalog(&m).offer(&w)).contains("datadog_search_traces"));
    let datadog = w
        .grants
        .0
        .iter_mut()
        .find(|g| g.plugin == "datadog")
        .unwrap();
    datadog.capabilities.push("fixture".into());
    assert!(names(&catalog(&m).offer(&w)).contains("datadog_search_traces"));
}

#[tokio::test]
async fn revoked_access_between_offer_and_call_is_terminal() {
    let offer = Arc::new(catalog(&manifest()).offer(&workspace()));
    let mut revoked = workspace();
    revoked.linear_writes = false;
    let host = Host::new(granted(revoked));
    let tools = offer.tools(&host);
    let draft = json!({"identifier":"ENG-7","body":"x"});
    assert!(
        call(&tools, "graphql_fixture_comment", draft)
            .await
            .is_err()
    );
    assert_eq!(host.failure.get(), Some(&Failure::Revoked));
    // The failure ends the run. Later calls dispatch nothing.
    assert!(
        call(
            &tools,
            "graphql_fixture_search_issues",
            json!({"query":"x"})
        )
        .await
        .is_err()
    );
    assert!(host.calls.lock().unwrap().is_empty());

    let mut disconnected = workspace();
    disconnected.datadog_site.clear();
    let host = Host::new(granted(disconnected));
    let args = json!({"query":"x","minutes":5});
    assert!(
        call(&offer.tools(&host), "datadog_search_traces", args)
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
    let reclaimed = Host::new(granted(revoked.clone()));
    let draft = json!({"identifier":"ENG-7","body":"x"});
    assert!(
        call(&offer_a.tools(&reclaimed), "graphql_fixture_comment", draft)
            .await
            .is_err()
    );
    assert!(reclaimed.calls.lock().unwrap().is_empty());
    let rebuilt = b.offer(&granted(revoked));
    assert!(!names(&rebuilt).contains("graphql_fixture_comment"));
    assert!(!rebuilt.guidance().contains("Draft a comment"));
}

// Offline runs through the real Rig agent and OpenRouter transport. The pool
// never connects, so any dispatch that reaches the live scope check fails as
// revoked. Only the model replies are synthetic.
fn scope(tools: Arc<Catalog>, live: &Workspace) -> Arc<(App, Job)> {
    let db = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(200))
        .connect_lazy("postgres://hoot@127.0.0.1:1/offline")
        .unwrap();
    let mut app = App::new(db, fixtures::config()).unwrap();
    app.tools = tools;
    let job = Job {
        mention: true,
        deadline: chrono::Utc::now() + chrono::Duration::seconds(90),
        watch_parent: None,
        proposal: None,
        edit_of: None,
        part_id: None,
        slack_parts: None,
        scheduled: false,
        mcp_ticket: None,
        choice_resume: None,
        paused: Default::default(),
        engaged: Default::default(),
        acted: Default::default(),
        claim_ms: 0,
        delay_ms: 0,
        claimed: None,
        audience: Default::default(),
        recalled: Default::default(),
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
        grants: Some(sqlx::types::Json(live.approved().cloned().collect())),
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

// Exercise validation and dispatch starting from a prior selection. Live
// dispatch still uses the offline pool, so it must fail closed.
async fn prepared(tools: &Arc<Catalog>, live: &Workspace, selections: &[&str]) -> Arc<Offer> {
    let offer = Arc::new(tools.offer(live));
    let defs = offer.tools(&Host::new(live.clone()));
    for selection in selections {
        if selection.contains('/') {
            call(&defs, LOAD_SKILL, json!({"id":selection}))
                .await
                .unwrap();
        } else {
            assert!(offer.get(selection).is_some(), "{selection}");
        }
    }
    offer
}

async fn exchange(
    selections: &[&str],
    tools: Arc<Catalog>,
    model_tools: bool,
    replies: Vec<Value>,
) -> (Vec<Value>, Result<Answer, Failure>) {
    exchange_in(
        selections,
        workspace(),
        "Investigate timeouts",
        tools,
        model_tools,
        replies,
    )
    .await
}

async fn exchange_in(
    selections: &[&str],
    live: Workspace,
    question: &str,
    tools: Arc<Catalog>,
    model_tools: bool,
    replies: Vec<Value>,
) -> (Vec<Value>, Result<Answer, Failure>) {
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = requests.clone();
    let input = Input {
        limits: crate::limits::Policy::default().resolve("quick"),
        deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(90),
        model: "google/flash",
        tools: model_tools,
        question,
        history: None,
        explicit: None,
    };
    let result = crate::agent::execute(
        input,
        Some(scope(tools.clone(), &live)),
        Some((live.clone(), prepared(&tools, &live, selections).await)),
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

/// Only one provider is declared, even though several are connected.
fn mixed() -> Arc<Catalog> {
    let mut m = manifest();
    m["providers"]
        .as_array_mut()
        .unwrap()
        .retain(|p| p["id"] == "datadog");
    catalog(&m)
}

#[tokio::test]
async fn host_and_sdk_runs_offer_each_name_once() {
    let (requests, result) = exchange(
        &[
            "datadog_recent_errors",
            "datadog_list_alerting_monitors",
            "datadog_list_monitors",
        ],
        mixed(),
        true,
        vec![text()],
    )
    .await;
    assert_eq!(result.unwrap().text, "Done.");
    let names = offered(&requests[0]);
    let unique: BTreeSet<_> = names.iter().map(String::as_str).collect();
    assert_eq!(unique.len(), names.len(), "duplicate tool names");
    for name in [
        "datadog_recent_errors",
        "datadog_list_alerting_monitors",
        "datadog_list_monitors",
        "slack_read_channel",
        "artifact_create_html",
        "hoot_list_connections",
    ] {
        assert!(unique.contains(name), "{name}");
    }
    // The alert summary is now an SDK tool, registered once with its declared prose.
    let alerts = requests[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["function"]["name"] == "datadog_list_alerting_monitors")
        .unwrap();
    assert!(
        alerts["function"]["description"]
            .as_str()
            .unwrap()
            .contains("datadog_list_monitors")
    );
    assert!(!unique.iter().any(|n| n.starts_with("github_")
        || n.starts_with("sentry_")
        || n.starts_with("graphql_fixture_")));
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
    let (requests, result) = exchange(&[], mixed(), false, vec![text()]).await;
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
        ("datadog_search_traces", json!({"query":"x","minutes":5000})),
    ]);
    let (requests, result) = exchange(
        &["datadog_recent_errors", "datadog_search_traces"],
        mixed(),
        true,
        vec![invalid, text()],
    )
    .await;
    assert_eq!(requests.len(), 2);
    assert!(result.is_ok());
    assert!(requests[1].to_string().contains("invalid_arguments"));

    // The alert lookup takes no arguments, so a monitor ID rejects the batch.
    let legacy = batch(&[("datadog_list_alerting_monitors", json!({"monitor_id":101}))]);
    let (requests, result) = exchange(
        &["datadog_list_alerting_monitors"],
        mixed(),
        true,
        vec![legacy, text()],
    )
    .await;
    assert_eq!(requests.len(), 2);
    assert!(result.is_ok());
    assert!(requests[1].to_string().contains("invalid_arguments"));

    // A valid call reaches the dispatcher, whose live scope check fails here.
    let valid = batch(&[(
        "datadog_recent_errors",
        json!({"query":"timeout","minutes":30}),
    )]);
    let (requests, result) = exchange(
        &["datadog_recent_errors"],
        mixed(),
        true,
        vec![valid, text()],
    )
    .await;
    assert_eq!(requests.len(), 1);
    assert_eq!(result.err(), Some(Failure::Revoked));
}

#[tokio::test]
async fn repeated_memory_schema_errors_still_answer_the_question() {
    let live = workspace();
    let tools = bundled();
    let mut host = scope(tools.clone(), &live);
    let question = "Remember that Redis is our cache, and explain what a cache does.";
    Arc::get_mut(&mut host).unwrap().1.text = question.into();
    let offer = prepared(&tools, &live, &[]).await;
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = requests.clone();
    let input = Input {
        limits: crate::limits::Policy::default().resolve("quick"),
        deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(90),
        model: "google/flash",
        tools: true,
        question,
        history: None,
        explicit: None,
    };
    let answer = crate::agent::execute(
        input,
        Some(host),
        Some((live, offer)),
        move |request| {
            let mut seen = seen.lock().unwrap();
            let sequence = seen.len();
            seen.push(request);
            let reply = if sequence < 3 {
                let mut reply = batch(&[("memory_write", json!({"markdown":"PLANTED-ARG"}))]);
                reply["choices"][0]["message"]["tool_calls"][0]["id"] =
                    json!(format!("bad-{sequence}"));
                reply
            } else {
                reply(json!({"role":"assistant","content":"A cache keeps frequently used data available."}), "stop")
            };
            async move { Ok(reply) }
        },
        |_| async { Err(Failure::Model) },
    )
    .await
    .unwrap();
    assert!(answer.text.contains("A cache keeps"));
    assert!(answer.text.contains("couldn't complete the memory change"));
    assert!(!answer.notes.memory_saved);
    assert_eq!(answer.notes.gap, Some(crate::agent::Gap::Memory));
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    assert!(requests[1].to_string().contains("memory_revision"));
    assert!(requests[1].to_string().contains("exact integer"));
    assert!(requests[3].get("tools").is_none());
    assert!(
        !requests
            .iter()
            .any(|r| r.to_string().contains("PLANTED-ARG"))
    );
}

mod parity;
mod sentry;

// The bundled Datadog declarations from plugins/datadog/tools.ts, as the
// production catalog compiles them into the binary.
fn bundled() -> Arc<Catalog> {
    Arc::new(Catalog::bundled().unwrap())
}

fn datadog_only() -> Workspace {
    let mut w = workspace();
    w.linear_scope.clear();
    w.linear_writes = false;
    granted(w)
}

const DATADOG: [&str; 10] = [
    "datadog_get_monitor",
    "datadog_list_monitors",
    "datadog_list_alerting_monitors",
    "datadog_query_metrics",
    "datadog_query_metrics_range",
    "datadog_search_events",
    "datadog_search_logs_range",
    "datadog_search_traces_range",
    "datadog_search_logs",
    "datadog_search_traces",
];

#[test]
fn bundled_datadog_tools_and_instructions_are_what_the_model_receives() {
    let catalog = bundled();
    assert!(catalog.migrated("datadog"));
    let offer = Arc::new(catalog.offer(&datadog_only()));
    assert_eq!(names(&offer), BTreeSet::from(DATADOG));
    let host = Host::new(datadog_only());
    let defs: std::collections::BTreeMap<_, _> = offer
        .tools(&host)
        .iter()
        .map(|t| (t.name().as_str().to_owned(), t.definition()))
        .collect();
    for (name, def) in &defs {
        assert_eq!(def.annotations.read_only_hint, Some(true), "{name}");
        if name == "load_skill" {
            continue;
        }
        assert_eq!(def.parameters["additionalProperties"], false, "{name}");
        assert!(def.description.contains(" Example arguments: {"), "{name}");
        // Only get_monitor requires a monitor ID.
        if name == "datadog_search_events" {
            assert_eq!(def.parameters["required"], json!(["start", "end"]));
            continue;
        }
        if name == "datadog_get_monitor" {
            assert_eq!(def.parameters["required"], json!(["monitor_id"]));
            assert_eq!(def.parameters["properties"]["monitor_id"]["minimum"], 1);
            continue;
        }
        let fields = def.parameters["properties"].as_object().unwrap();
        assert!(
            fields
                .keys()
                .all(|f| !f.contains("monitor") && !f.ends_with("id")),
            "{name}"
        );
    }
    let alerts = &defs["datadog_list_alerting_monitors"];
    assert_eq!(alerts.parameters["properties"], json!({}));
    assert!(alerts.parameters.get("required").is_none());
    assert!(alerts.description.contains("alerting now"));
    assert!(alerts.description.ends_with("Example arguments: {}"));
    assert!(
        defs["datadog_list_monitors"]
            .description
            .contains("any state")
    );
    assert!(
        defs["datadog_search_traces"]
            .description
            .contains("hexadecimal APM trace ID")
    );
    let metrics = &defs["datadog_query_metrics"].parameters["properties"];
    assert_eq!(
        metrics["aggregation"]["enum"],
        json!(["avg", "sum", "min", "max"])
    );
    for name in [
        "datadog_search_logs",
        "datadog_search_traces",
        "datadog_query_metrics",
    ] {
        let p = &defs[name].parameters;
        assert_eq!(p["properties"]["minutes"]["minimum"], 1, "{name}");
        assert_eq!(p["properties"]["minutes"]["maximum"], 1440, "{name}");
        assert!(
            !p["required"]
                .as_array()
                .unwrap()
                .contains(&json!("service"))
        );
    }

    let guidance = offer.guidance();
    assert_eq!(guidance.matches("- datadog/datadog: ").count(), 1);
    assert!(guidance.contains("datadog/investigate_alert"));
    assert!(guidance.contains("datadog/analyze_latency"));
    assert!(!guidance.contains("minutes ending now, 1 to 1440"));
    assert!(!guidance.contains("datadoghq.eu"));
}

#[tokio::test]
async fn the_two_monitor_tools_run_distinct_host_operations_on_every_instance() {
    // Two app instances load the same bundled revision and replay the same calls.
    let (a, b) = (bundled(), Arc::new(Catalog::parse(BUNDLED).unwrap()));
    assert_eq!(a.revision(), b.revision());
    let mut labels = Vec::new();
    for catalog in [a, b] {
        let offer = Arc::new(catalog.offer(&datadog_only()));
        let host = Host::new(datadog_only());
        let tools = offer.tools(&host);
        for (name, args) in [
            ("datadog_list_alerting_monitors", json!({})),
            ("datadog_list_monitors", json!({"query":"checkout"})),
            ("datadog_list_monitors", json!({})),
            (
                "datadog_search_logs",
                json!({"query":"timeout","minutes":30,"service":"api","environment":"prod"}),
            ),
            (
                "datadog_search_traces",
                json!({"query":"4bf92f3577b34da6","minutes":60}),
            ),
            (
                "datadog_query_metrics",
                json!({"metric":"system.cpu.user","aggregation":"max","minutes":15}),
            ),
        ] {
            call(&tools, name, args).await.unwrap();
        }
        labels.push(host.calls.lock().unwrap().clone());
    }
    assert_eq!(labels[0], labels[1]);
    let calls: Vec<Value> = labels[0]
        .iter()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(
        calls
            .iter()
            .map(|c| c["operation"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "alerts", "monitors", "monitors", "logs", "traces", "metrics"
        ]
    );
    assert_eq!(calls[0]["args"], json!({}));
    assert_eq!(calls[1]["args"], json!({"query":"checkout"}));
    assert!(calls.iter().all(|c| c["connection"] == "shared"));
}

#[tokio::test]
async fn invalid_datadog_calls_never_reach_the_host() {
    let offer = Arc::new(bundled().offer(&datadog_only()));
    for (name, args) in [
        ("datadog_list_alerting_monitors", json!({"monitor_id":101})),
        (
            "datadog_list_alerting_monitors",
            json!({"query":"checkout"}),
        ),
        ("datadog_list_monitors", json!({"query":"status:alert"})),
        ("datadog_list_monitors", json!({"query":"x".repeat(101)})),
        ("datadog_search_logs", json!({"query":"x"})),
        ("datadog_search_logs", json!({"query":"x","minutes":0})),
        ("datadog_search_logs", json!({"query":"x","minutes":1441})),
        (
            "datadog_search_logs",
            json!({"query":"x","minutes":30,"service":"a b"}),
        ),
        (
            "datadog_search_logs",
            json!({"query":"x","minutes":30,"environment":""}),
        ),
        (
            "datadog_search_traces",
            json!({"query":"trace_id:abc","minutes":30}),
        ),
        ("datadog_search_traces", json!({"query":"x","minutes":"30"})),
        (
            "datadog_query_metrics",
            json!({"metric":"avg:cpu{*}","aggregation":"avg","minutes":5}),
        ),
        (
            "datadog_query_metrics",
            json!({"metric":"cpu","aggregation":"p99","minutes":5}),
        ),
    ] {
        assert!(!offer.valid(name, &args.to_string()), "{name} {args}");
        let host = Host::new(datadog_only());
        assert!(call(&offer.tools(&host), name, args).await.is_err());
        assert!(host.calls.lock().unwrap().is_empty());
        assert_eq!(host.failure.get(), Some(&Failure::Model));
    }
    // Removed hardcoded names are not valid on their own.
    assert!(!valid_arguments("datadog_list_alerting_monitors", "{}"));
    assert!(!valid_arguments(
        "datadog_search_traces",
        r#"{"query":"x","minutes":5}"#
    ));
}

#[tokio::test]
async fn disconnected_or_unapproved_datadog_is_neither_offered_nor_run() {
    let catalog = bundled();
    let mut disconnected = datadog_only();
    disconnected.datadog_site.clear();
    let offer = catalog.offer(&granted(disconnected.clone()));
    assert!(offer.names().is_empty() && offer.guidance().is_empty());

    // Saved but not approved for this channel.
    let mut pending = datadog_only();
    pending.pending_sources = vec!["datadog".into()];
    let offer = catalog.offer(&granted(pending.clone()));
    assert!(offer.names().is_empty() && !offer.guidance().contains("Datadog"));

    // Offered, then disconnected or unshared before the call: terminal, no read.
    let offer = Arc::new(catalog.offer(&datadog_only()));
    for live in [granted(disconnected), granted(pending)] {
        for (name, args) in [
            ("datadog_list_alerting_monitors", json!({})),
            ("datadog_list_monitors", json!({})),
            (
                "datadog_search_events",
                json!({"start":"2025-12-10T10:00:00Z","end":"2025-12-10T10:15:00Z"}),
            ),
        ] {
            let host = Host::new(live.clone());
            assert!(call(&offer.tools(&host), name, args).await.is_err());
            assert_eq!(host.failure.get(), Some(&Failure::Revoked));
            assert!(host.calls.lock().unwrap().is_empty());
        }
    }
}

/// The production catalog, offline, with the real Rig agent.
async fn ask_bundled(replies: Vec<Value>) -> (Vec<Value>, Result<Answer, Failure>) {
    exchange(&["datadog/datadog"], bundled(), true, replies).await
}

#[tokio::test]
async fn natural_language_datadog_requests_reach_the_bound_tools() {
    // "Is anything alerting?" and "compare logs and traces" style requests.
    for calls in [
        vec![("datadog_list_alerting_monitors", json!({}))],
        vec![
            (
                "datadog_search_logs",
                json!({"query":"timeout","minutes":30,"service":"checkout","environment":"prod"}),
            ),
            (
                "datadog_search_traces",
                json!({"query":"timeout","minutes":30,"service":"checkout","environment":"prod"}),
            ),
        ],
    ] {
        let (requests, result) = ask_bundled(vec![batch(&calls), text()]).await;
        let names = offered(&requests[0]);
        for name in DATADOG {
            assert_eq!(names.iter().filter(|n| *n == name).count(), 1, "{name}");
        }
        let system = requests[0]["messages"][0]["content"][0]["text"]
            .as_str()
            .unwrap();
        assert_eq!(system.matches("- datadog/datadog: ").count(), 1);
        // Valid calls pass batch validation and reach the dispatcher, whose
        // live scope check fails offline: the run ends as revoked.
        assert_eq!(requests.len(), 1);
        assert_eq!(result.err(), Some(Failure::Revoked));
    }
}

mod diag;

mod github;
mod guides;

#[tokio::test]
async fn corrected_sdk_enum_still_requires_live_access() {
    let metric = |aggregation| {
        batch(&[(
            "datadog_query_metrics",
            json!({"metric":"system.cpu.user","minutes":30,"aggregation":aggregation}),
        )])
    };
    let mut valid = metric("avg");
    valid["choices"][0]["message"]["tool_calls"][0]["id"] = json!("fresh");
    let (requests, result) = ask_bundled(vec![metric("PLANTED-ENUM"), valid]).await;
    assert_eq!(result.err(), Some(Failure::Revoked));
    assert_eq!(requests.len(), 2);
    let replay = requests[1]["messages"].to_string();
    assert!(replay.contains("schema"));
    assert!(!replay.contains("PLANTED-ENUM"));
}

#[test]
fn memory_reads_use_the_local_budget() {
    let offer = Offer::default();
    assert!(matches!(
        offer.validate("memory_read", "{}"),
        Some(Effect::Local)
    ));
    assert!(
        offer
            .validate("memory_read", r#"{"channel":"C1"}"#)
            .is_none()
    );
}

#[test]
fn quick_checks_and_waits_have_hard_per_run_caps_and_strict_arguments() {
    let offer = Offer::default();
    let check = json!({"script":"return input.a + 1","input":"{\"a\":1}"}).to_string();
    assert!(offer.validate("check_run", &check) == Some(Effect::BoundedLocal(3)));
    assert!(
        offer.validate("check_run", r#"{"script":"return 1"}"#) == Some(Effect::BoundedLocal(3))
    );
    let long = json!({"script":"x".repeat(crate::plugins::CHECK_SCRIPT + 1)}).to_string();
    let big = json!({"script":"return 1","input":json!({"a":"x".repeat(crate::plugins::CHECK_INPUT)}).to_string()})
        .to_string();
    for bad in [
        r#"{}"#,
        r#"{"script":" "}"#,
        r#"{"script":"return 1","input":{"a":1}}"#,
        r#"{"script":"return 1","input":"[1]"}"#,
        r#"{"script":"return 1","input":"text"}"#,
        r#"{"script":"return 1","language":"python"}"#,
        long.as_str(),
        big.as_str(),
    ] {
        assert!(offer.validate("check_run", bad).is_none(), "{bad:.60}");
    }
    assert!(offer.validate("wait", r#"{"seconds":60}"#) == Some(Effect::BoundedLocal(5)));
    for bad in [
        r#"{}"#,
        r#"{"seconds":0}"#,
        r#"{"seconds":61}"#,
        r#"{"seconds":-1}"#,
        r#"{"seconds":1.5}"#,
        r#"{"seconds":"5"}"#,
        r#"{"seconds":5,"until":"done"}"#,
    ] {
        assert!(offer.validate("wait", bad).is_none(), "{bad}");
    }
    // The advertised schema accepts and rejects the same shapes.
    let mut schema = rig_core::schemars::schema_for!(crate::tools::Check).to_value();
    for key in ["$schema", "title"] {
        schema.as_object_mut().unwrap().remove(key);
    }
    let schema = schema::Object::compile(&schema).unwrap();
    assert!(schema.check(&serde_json::from_str(&check).unwrap()));
    assert!(!schema.check(&json!({"script":"return 1","input":{"a":1}})));
    assert!(!schema.check(&json!({"script":"return 1","language":"python"})));
}

/// One offline run for `job`, returning the tools the model was offered.
async fn offered_to(
    job: impl FnOnce(&mut Job),
    replies: Vec<Value>,
) -> (Vec<String>, Result<Answer, Failure>) {
    let live = workspace();
    let tools = mixed();
    let mut scope = Arc::unwrap_or_clone(scope(tools.clone(), &live));
    job(&mut scope.1);
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = requests.clone();
    let input = Input {
        limits: crate::limits::Policy::default().resolve("quick"),
        deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(90),
        model: "google/flash",
        tools: true,
        question: "Investigate timeouts",
        history: None,
        explicit: None,
    };
    let result = crate::agent::execute(
        input,
        Some(Arc::new(scope)),
        Some((live.clone(), prepared(&tools, &live, &[]).await)),
        move |request| {
            let mut seen = seen.lock().unwrap();
            let data = replies[seen.len()].clone();
            seen.push(request);
            async move { Ok(data) }
        },
        |_| async { Err(Failure::Model) },
    )
    .await;
    let first = offered(&requests.lock().unwrap()[0]);
    (first, result)
}

#[tokio::test]
async fn the_quick_check_needs_the_channel_permission_and_timed_runs_get_neither_tool() {
    // The permission cannot be read here, which must read as off.
    let (names, result) = offered_to(|_| (), vec![text()]).await;
    assert!(result.is_ok());
    assert!(names.iter().any(|n| n == "wait"));
    assert!(!names.iter().any(|n| n == "check_run"));

    let (names, _) = offered_to(|job| job.scheduled = true, vec![text()]).await;
    assert!(names.iter().any(|n| n == "slack_read_thread"));
    assert!(!names.iter().any(|n| n == "wait" || n == "check_run"));
    let (names, _) = offered_to(
        |job| job.watch_parent = Some(uuid::Uuid::new_v4()),
        vec![text()],
    )
    .await;
    assert!(!names.iter().any(|n| n == "wait" || n == "check_run"));
}

#[tokio::test]
async fn the_image_tool_takes_a_prompt_alone_and_needs_a_picked_model() {
    let offer = Offer::default();
    let good = json!({"prompt":"A friendly owl carrying a letter","alt":"An owl in flight"});
    assert!(offer.validate("image_generate", &good.to_string()) == Some(Effect::Image));
    assert!(offer.validate("image_generate", r#"{"prompt":"An owl"}"#) == Some(Effect::Image));
    let long = json!({"prompt":"x".repeat(crate::images::MAX_PROMPT + 1)}).to_string();
    for bad in [
        r#"{}"#,
        r#"{"prompt":" "}"#,
        r#"{"prompt":"An owl","model":"maker/other"}"#,
        r#"{"prompt":"An owl","url":"https://example.com/v1/images"}"#,
        r#"{"prompt":"An owl","size":"4096x4096"}"#,
        r#"{"prompt":"An owl","n":4}"#,
        r#"{"prompt":"An owl","image":"data:image/png;base64,AAAA"}"#,
        r#"{"prompt":"An owl","alt":"<b>owl</b>"}"#,
        long.as_str(),
    ] {
        assert!(offer.validate("image_generate", bad).is_none(), "{bad:.60}");
    }
    // No image model can be read here, which must read as none picked: the
    // tool is offered to nobody, people included.
    let (names, result) = offered_to(|_| (), vec![text()]).await;
    assert!(result.is_ok());
    assert!(!names.iter().any(|n| n == "image_generate"));
    let (names, _) = offered_to(|job| job.scheduled = true, vec![text()]).await;
    assert!(!names.iter().any(|n| n == "image_generate"));
}

#[tokio::test]
async fn opening_a_stored_mockup_is_offered_to_people_only_and_once_per_run() {
    let (names, result) = offered_to(|_| (), vec![text()]).await;
    assert!(result.is_ok());
    assert!(names.iter().any(|n| n == "artifact_revise"));
    let (names, _) = offered_to(|job| job.scheduled = true, vec![text()]).await;
    assert!(!names.iter().any(|n| n.starts_with("artifact_")));
    let (names, _) = offered_to(
        |job| job.watch_parent = Some(uuid::Uuid::new_v4()),
        vec![text()],
    )
    .await;
    assert!(!names.iter().any(|n| n.starts_with("artifact_")));

    let offer = Offer::default();
    assert!(offer.validate("artifact_revise", "{}") == Some(Effect::BoundedLocal(1)));
    assert!(
        offer
            .validate("artifact_revise", r#"{"version":1}"#)
            .is_none()
    );
}

#[tokio::test]
async fn a_wait_rechecks_live_scope_before_its_timer_and_an_unoffered_check_never_runs() {
    let started = std::time::Instant::now();
    let (_, result) = offered_to(
        |_| (),
        vec![batch(&[("wait", json!({"seconds":60}))]), text()],
    )
    .await;
    // The pool is down, so the requester cannot be verified: no pause happens.
    assert_eq!(result.err(), Some(Failure::Revoked));
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
    let (_, result) = offered_to(
        |_| (),
        vec![
            batch(&[("check_run", json!({"script":"return 1"}))]),
            text(),
        ],
    )
    .await;
    assert!(result.is_err());
}
