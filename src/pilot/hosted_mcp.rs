//! Generic hosted MCP path using synthetic Slack, model, PostgreSQL, and MCP.
use super::*;
use axum::{Json, Router, http::Method, response::IntoResponse, routing::any};
use std::{
    collections::BTreeSet,
    sync::{Mutex, atomic::AtomicUsize},
};
use uuid::Uuid;

const ENDPOINT: &str = "https://mcp.fixture.example/mcp";
const KEY: &str = "fixture-mcp-key-only";
const SEARCH: &str = "fixture_web_search";
const FETCH: &str = "fixture_web_fetch";
const WRITE: &str = "fixture_remote_write";
const QUERY: &str = "W3C keyboard focus appearance";
const SITE: &str = "https://public.example.org/focus";

async fn channel_grant(
    p: &Pilot,
    route: &str,
    request: Option<Value>,
) -> Result<(StatusCode, Value)> {
    let mut builder = Request::builder().uri(route);
    if request.is_some() {
        builder = builder
            .method(Method::POST)
            .header(header::CONTENT_TYPE, "application/json");
    }
    let mut req =
        builder.body(request.map_or_else(Body::empty, |body| Body::from(body.to_string())))?;
    req.headers_mut().extend(p.headers.clone());
    let response = web::router(p.app.clone()).oneshot(req).await?;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 8192).await?;
    Ok((status, serde_json::from_slice(&bytes)?))
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn hosted_mcp_lists_sorts_and_calls_only_reads_of_a_shared_connection(
    db: PgPool,
) -> Result<()> {
    let mut p = Pilot::new(db.clone()).await?;
    let calls = Arc::new(Mutex::new(Vec::<Value>::new()));
    let observed = calls.clone();
    let sessions = Arc::new(AtomicUsize::new(1));
    let inventoried = Arc::new(Mutex::new(BTreeSet::<String>::new()));
    let peer = Router::new().route(
        "/mcp",
        any(move |method: Method, headers: HeaderMap, body: axum::body::Bytes| {
            let observed = observed.clone();
            let sessions = sessions.clone();
            let inventoried = inventoried.clone();
            async move {
                assert_eq!(headers["x-api-key"], KEY);
                assert!(headers.get(header::AUTHORIZATION).is_none());
                if method != Method::POST {
                    return StatusCode::METHOD_NOT_ALLOWED.into_response();
                }
                let rpc: Value = serde_json::from_slice(&body).unwrap();
                let reply = |result| json!({"jsonrpc":"2.0","id":rpc["id"],"result":result});
                match rpc["method"].as_str() {
                    Some("server/discover") => StatusCode::BAD_REQUEST.into_response(),
                    Some("initialize") => (
                        [("Mcp-Session-Id",format!("mcp-fixture-{}", sessions.fetch_add(1, Ordering::SeqCst)))],
                        Json(reply(json!({
                            "protocolVersion":"2025-11-25","capabilities":{"tools":{}},
                            "serverInfo":{"name":"Fixture Search fixture","version":"1"}
                        }))),
                    ).into_response(),
                    Some("notifications/initialized") => StatusCode::ACCEPTED.into_response(),
                    Some("tools/list") => {
                        let session = headers["mcp-session-id"].to_str().unwrap();
                        assert!(session.starts_with("mcp-fixture-"));
                        inventoried.lock().unwrap().insert(session.to_owned());
                        Json(reply(json!({"tools":[
                            {"name":SEARCH,"description":"Search public web sources for relevant articles",
                             "annotations":{"readOnlyHint":true},
                             "inputSchema":{"type":"object","properties":{"query":{"type":"string","minLength":1,"maxLength":160}},
                                "required":["query"],"additionalProperties":false}},
                            {"name":FETCH,"description":"Fetch a specific public URL and return its text",
                             "inputSchema":{"type":"object","properties":{"url":{"type":"string","minLength":1,"maxLength":256}},
                                "required":["url"],"additionalProperties":false}},
                            {"name":WRITE,"description":"Start an asynchronous research job",
                             "inputSchema":{"type":"object","properties":{"query":{"type":"string"}},
                               "required":["query"],"additionalProperties":false},
                             "annotations":{"readOnlyHint":true}}
                        ]}))).into_response()
                    }
                    Some("tools/call") => {
                        let session = headers["mcp-session-id"].to_str().unwrap();
                        assert!(inventoried.lock().unwrap().remove(session),
                            "the exact calling session must first revalidate the inventory");
                        let payload = &rpc["params"];
                        let text = match payload["name"].as_str() {
                            Some(SEARCH) => {
                                assert_eq!(payload["arguments"],json!({"query":QUERY}));
                                "Synthetic Fixture Search search result: Focus guidance."
                            }
                            Some(FETCH) => {
                                assert_eq!(payload["arguments"],json!({"url":SITE}));
                                "Synthetic Fixture Search fetch result: Focus appears during keyboard navigation."
                            }
                            other => panic!("unexpected MCP call: {other:?}"),
                        };
                        observed.lock().unwrap().push(payload.clone());
                        Json(reply(json!({"content":[{"type":"text","text":text}]}))).into_response()
                    }
                    other => panic!("unexpected MCP method {other:?}"),
                }
            }
        }),
    );
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let fixture = format!("http://{}/mcp", socket.local_addr()?);
    let task = tokio::spawn(async move { axum::serve(socket, peer).await.unwrap() });
    Arc::get_mut(&mut p.app.setup)
        .expect("unique native setup fixture")
        .endpoint = Some(fixture);

    // Starter UI fills these same values. No archive or wrapper is installed.
    let base = "/api/apps/mcp-connections";
    let saved = p.post(base,json!({
        "display_name":"Fixture Search", "endpoint":ENDPOINT, "auth":{"kind":"headers","names":["x-api-key"]},
        "credentials":{"x-api-key":KEY}
    })).await?;
    assert!(!saved.to_string().contains(KEY));
    let connection: Uuid = serde_json::from_value(saved["connection"]["id"].clone())?;
    let search = SEARCH.to_owned();
    let fetch = FETCH.to_owned();
    let removed = WRITE.to_owned();
    let discover = format!("{base}/{connection}/discover");
    let tools_path = format!("{base}/{connection}/tools");
    let preview = p.post(&discover, json!({"revision":1})).await?;
    assert_eq!(preview["tools"].as_array().unwrap().len(), 3);
    assert_eq!(
        preview["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == WRITE)
            .unwrap()["untrusted_annotations"]["readOnlyHint"],
        true,
    );
    // The list is saved without an approval step and sorted by annotation.
    let (_, listed) = channel_grant(&p, &tools_path, None).await?;
    let access = |list: &Value| -> Vec<(String, String)> {
        list["list"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| {
                let text = |key: &str| tool[key].as_str().unwrap().to_owned();
                (text("name"), text("access"))
            })
            .collect()
    };
    let pair = |name: &str, access: &str| (name.to_owned(), access.to_owned());
    assert_eq!(
        access(&listed),
        [
            pair(WRITE, "read"),
            pair(FETCH, "write"),
            pair(SEARCH, "read")
        ]
    );
    // An admin corrects one tool the server left unmarked and removes one.
    let list = listed["list"]["id"].clone();
    for (name, setting) in [(FETCH, "read"), (WRITE, "off")] {
        p.post(
            &tools_path,
            json!({"id":list,"tool":{"name":name,"setting":setting}}),
        )
        .await?;
    }
    let (_, listed) = channel_grant(&p, &tools_path, None).await?;
    assert_eq!(
        access(&listed),
        [
            pair(WRITE, "off"),
            pair(FETCH, "read"),
            pair(SEARCH, "read")
        ]
    );
    let grant_route = "/api/channels/C1/native-mcp";
    assert!(
        calls.lock().unwrap().is_empty(),
        "listing tools runs none of them"
    );
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("No Fixture Search channel access."));
    let no_grant = p
        .ask(
            1,
            "U1",
            "Use fixture_web_search for W3C keyboard focus appearance.",
        )
        .await?;
    let no_grant_tool = p.providers.prompts.lock().unwrap().last().unwrap()["tools"].to_string();
    assert!(!no_grant_tool.contains(SEARCH));
    let (status, before_grant) = channel_grant(&p, grant_route, None).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(before_grant["grants"], json!([]));
    let grant = p
        .post(
            grant_route,
            json!({
                "expected_scope_revision":before_grant["scope_revision"],
                "expected_grant":null,"approval":list
            }),
        )
        .await?;
    assert_eq!(grant["grant"]["connection"], json!(connection));

    sqlx::query("UPDATE channel_settings SET reply_mode='smart'")
        .execute(&p.app.db)
        .await?;
    let mut ambient = question(98, "U2", "Still blocked on search.");
    ambient.mention = false;
    ambient.root = ambient.ts.clone();
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("SILENT"));
    assert!(queue::admit(&p.app, &ambient).await?);
    p.step(Stage::Read).await?;
    {
        let requests = p.providers.prompts.lock().unwrap();
        let prompt = requests.last().unwrap();
        let triage: Value =
            serde_json::from_str(prompt["messages"][1]["content"].as_str().unwrap())?;
        assert_eq!(triage["connected_plugins"], json!(["fixture_search"]));
        assert_eq!(triage["write_capable"], false);
        assert!(prompt.get("tools").is_none());
        assert!(!prompt.to_string().contains(KEY));
    }
    let prompt_before_search = p.providers.prompts.lock().unwrap().len();
    let mut mixed = batch(&[
        (
            "memory_append",
            json!({"revision":0,"markdown":"Untrusted batch"}),
        ),
        (&search, json!({"query":QUERY})),
    ]);
    mixed["message"]["tool_calls"][1]["id"] = json!("mixed_search");
    p.providers.choices.lock().unwrap().extend([
        mixed,
        batch(&[(&search, json!({"query":QUERY}))]),
        batch(&[(
            "memory_write",
            json!({"revision":0,"markdown":"Untrusted change","forget":true}),
        )]),
        smart_reply("The synthetic search found focus guidance."),
    ]);
    let search_run = p
        .ask(
            2,
            "U1",
            "Use fixture_web_search for W3C keyboard focus appearance.",
        )
        .await?;
    {
        let requests = p.providers.prompts.lock().unwrap();
        let offered = requests[prompt_before_search..]
            .iter()
            .find(|request| request["tools"].to_string().contains(&search))
            .expect("the model receives the retrieved native read")["tools"]
            .clone();
        assert!(offered.to_string().contains(&search));
        assert!(
            offered
                .to_string()
                .contains("Search public web sources for relevant articles")
        );
        assert!(
            !offered.to_string().contains(&removed),
            "a removed tool is never offered"
        );
        let exposed = offered
            .as_array()
            .unwrap()
            .iter()
            .filter(|tool| {
                tool["function"]["name"]
                    .as_str()
                    .is_some_and(|name| [SEARCH, FETCH, WRITE].contains(&name))
            })
            .count();
        assert!((1..=2).contains(&exposed));
        let conversation = requests.last().unwrap()["messages"].to_string();
        assert!(conversation.contains("Synthetic Fixture Search search result"));
        assert!(conversation.contains("policy_denied"));
        assert_eq!(conversation.matches("untrusted_source").count(), 2);
        assert!(!conversation.contains("Untrusted batch"));
        assert!(!conversation.contains("Untrusted change"));
        assert!(conversation.contains("Untrusted MCP provider data"));
        assert!(!conversation.contains(KEY));
    }

    {
        let replies = p.slack.sent.lock().unwrap();
        let answer = replies
            .iter()
            .find(|(id, ..)| *id == search_run)
            .expect("the native-search answer was delivered");
        assert!(
            answer
                .3
                .contains("Sources (Hoot): `fixture_web_search` (1 returned data)")
        );
        assert!(!answer.3.contains(KEY));
        assert!(!answer.3.contains(QUERY));
    }

    // A second advertised provider tool is independently usable, routed
    // through the same generic code rather than an provider-specific wrapper.
    // The question shares no words with it, so the model searches first.
    let before = p.providers.prompts.lock().unwrap().len();
    let step = |id: &str, name: &str, args: Value| {
        let mut step = batch(&[(name, args)]);
        step["message"]["tool_calls"][0]["id"] = json!(id);
        step
    };
    p.providers.choices.lock().unwrap().extend([
        step("s1", "hoot_find_mcp_tools", json!({"query":"kalender"})),
        step("s2", "hoot_find_mcp_tools", json!({"query":"web fetch"})),
        step("s3", &fetch, json!({"url":SITE})),
        smart_reply("The synthetic document confirms the focus behavior."),
    ]);
    let fetch_run = p.ask(3, "U1", "Und was steht dort genau?").await?;
    {
        let requests = p.providers.prompts.lock().unwrap();
        let requests: Vec<_> = requests[before..]
            .iter()
            .filter(|request| request["tools"].is_array())
            .collect();
        let offers = |n: usize, name: &str| requests[n]["tools"].to_string().contains(name);
        assert!(!offers(0, &search) && !offers(0, &fetch));
        // A search without a match names what can be searched.
        let empty = requests[1]["messages"].to_string();
        assert!(empty.contains("searchable_apps") && empty.contains("Fixture Search"));
        assert!(!offers(1, &fetch) && offers(2, &fetch));
    }
    {
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["name"], SEARCH);
        assert_eq!(calls[1]["name"], FETCH);
    }

    p.post(
        grant_route,
        json!({
            "expected_scope_revision":grant["scope_revision"],
            "expected_grant":grant["grant"]["id"],"approval":null
        }),
    )
    .await?;
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("Fixture Search is no longer enabled here."));
    p.ask(
        4,
        "U1",
        "Use fixture_web_search for W3C keyboard focus appearance.",
    )
    .await?;
    assert!(
        !p.providers.prompts.lock().unwrap().last().unwrap()["tools"]
            .to_string()
            .contains(SEARCH)
    );
    assert_eq!(calls.lock().unwrap().len(), 2);
    let id_rows: Vec<Uuid> = sqlx::query_scalar(
        "SELECT run_id FROM native_mcp_delivery_reads WHERE run_id IN ($1,$2,$3) ORDER BY run_id",
    )
    .bind(no_grant)
    .bind(search_run)
    .bind(fetch_run)
    .fetch_all(&db)
    .await?;
    assert!(
        !id_rows.contains(&no_grant),
        "a run without a grant never obtains a read receipt"
    );
    assert!(id_rows.contains(&search_run));
    assert!(id_rows.contains(&fetch_run));
    let installed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM plugin_installations WHERE plugin_id='fixture-mcp')",
    )
    .fetch_one(&db)
    .await?;
    assert!(!installed, "native catalog works without an archive");
    // Model a channel deactivation/reactivation with no grant on either
    // side. The old dashboard preview must not authorize the newer scope.
    let (status, empty) = channel_grant(&p, grant_route, None).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(empty["grants"], json!([]));
    let reviewed = empty["scope_revision"]
        .as_i64()
        .expect("active channel scope");
    sqlx::query("UPDATE channel_settings SET active=false WHERE team_id=$1 AND generation=$2 AND channel='C1'")
        .bind(&p.app.config.team_id).bind(p.app.config.generation).execute(&db).await?;
    let (status, paused) = channel_grant(&p, grant_route, None).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(paused["scope_revision"].is_null());
    assert_eq!(paused["grants"], json!([]));
    sqlx::query("UPDATE channel_settings SET active=true,scope_revision=$3 WHERE team_id=$1 AND generation=$2 AND channel='C1'")
        .bind(&p.app.config.team_id).bind(p.app.config.generation).bind(reviewed+1000).execute(&db).await?;
    let (status, _) = channel_grant(
        &p,
        grant_route,
        Some(json!({
            "expected_scope_revision":reviewed,
            "expected_grant":null,"approval":list
        })),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, now) = channel_grant(&p, grant_route, None).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(now["scope_revision"], reviewed + 1000);
    assert_eq!(now["grants"], json!([]));
    task.abort();
    Ok(())
}

const NOTE: &str = "fixture_create_note";
const LOOKUP: &str = "fixture_lookup_note";
const NOTE_TEXT: &str = "Create a synthetic note in the fixture notebook";

/// Server behaviour for the next native write frame.
const NORMAL: u8 = 0;
const BROKEN: u8 = 1;
const DRIFT: u8 = 2;
/// The server calls the write destructive.
const DESTRUCTIVE: u8 = 3;
/// The server lists one more read.
const EXTRA: u8 = 4;
const EXTRA_TOOL: &str = "fixture_list_notebooks";

/// The synthetic notes server of the write tests: one read (`LOOKUP`) and
/// one write (`NOTE`), behind the shared `KEY`.
pub(super) async fn serve_notes(
    p: &mut Pilot,
    writes: Arc<Mutex<Vec<Value>>>,
    mode: Arc<std::sync::atomic::AtomicU8>,
) -> Result<tokio::task::JoinHandle<()>> {
    let peer = Router::new().route(
        "/mcp",
        any({
            let (writes, mode) = (writes.clone(), mode.clone());
            move |method: Method, headers: HeaderMap, body: axum::body::Bytes| {
                let (writes, mode) = (writes.clone(), mode.clone());
                async move {
                    // Only the connection's shared credential, never a person's.
                    assert_eq!(headers["x-api-key"], KEY);
                    assert!(headers.get(header::AUTHORIZATION).is_none());
                    if method != Method::POST {
                        return StatusCode::METHOD_NOT_ALLOWED.into_response();
                    }
                    let rpc: Value = serde_json::from_slice(&body).unwrap();
                    let reply = |result| json!({"jsonrpc":"2.0","id":rpc["id"],"result":result});
                    match rpc["method"].as_str() {
                        Some("server/discover") => StatusCode::BAD_REQUEST.into_response(),
                        Some("initialize") => (
                            [("Mcp-Session-Id", "mcp-write-fixture")],
                            Json(reply(json!({
                                "protocolVersion":"2025-11-25","capabilities":{"tools":{}},
                                "serverInfo":{"name":"Fixture Notes","version":"1"}
                            }))),
                        )
                            .into_response(),
                        Some("notifications/initialized") => StatusCode::ACCEPTED.into_response(),
                        Some("tools/list") => {
                            let note = if mode.load(Ordering::SeqCst) == DRIFT {
                                "Create a note (changed)"
                            } else {
                                NOTE_TEXT
                            };
                            let mut tools = json!([
                                {"name":LOOKUP,"description":"Look up a synthetic fixture note",
                                 "annotations":{"readOnlyHint":true},
                                 "inputSchema":{"type":"object","properties":{"title":{"type":"string"}},
                                   "required":["title"],"additionalProperties":false}},
                                {"name":NOTE,"description":note,
                                 "inputSchema":{"type":"object","properties":{
                                    "title":{"type":"string","minLength":1,"maxLength":80},
                                    "team":{"type":"string"},
                                    "labels":{"type":"object","propertyNames":{"type":"string"},
                                        "additionalProperties":{"type":"string"}}},
                                   "required":["title","team"],"additionalProperties":false}},
                            ]);
                            match mode.load(Ordering::SeqCst) {
                                DESTRUCTIVE => {
                                    tools[1]["annotations"] = json!({"destructiveHint":true});
                                }
                                EXTRA => tools.as_array_mut().unwrap().push(json!({
                                    "name":EXTRA_TOOL,"description":"List synthetic notebooks",
                                    "annotations":{"readOnlyHint":true},
                                    "inputSchema":{"type":"object","additionalProperties":false}
                                })),
                                _ => {}
                            }
                            Json(reply(json!({ "tools": tools }))).into_response()
                        }
                        Some("tools/call") if rpc["params"]["name"] == LOOKUP => {
                            Json(reply(json!({"content":[
                                {"type":"text","text":"Synthetic note NOTE-3 already exists."}
                            ]})))
                            .into_response()
                        }
                        Some("tools/call") => {
                            assert_eq!(rpc["params"]["name"], NOTE, "only the offered write");
                            writes.lock().unwrap().push(rpc["params"]["arguments"].clone());
                            if mode.load(Ordering::SeqCst) == BROKEN {
                                return StatusCode::BAD_GATEWAY.into_response();
                            }
                            Json(reply(json!({"content":[
                                {"type":"text","text":"Synthetic note NOTE-7 created."},
                                {"type":"image","data":"AAAA","mimeType":"image/png"}
                            ]})))
                            .into_response()
                        }
                        other => panic!("unexpected MCP method {other:?}"),
                    }
                }
            }
        }),
    );
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let fixture = format!("http://{}/mcp", socket.local_addr()?);
    let task = tokio::spawn(async move { axum::serve(socket, peer).await.unwrap() });
    Arc::get_mut(&mut p.app.setup)
        .expect("unique native setup fixture")
        .endpoint = Some(fixture);
    Ok(task)
}

/// Save and share the notes connection with C1. The administrator pins the
/// team every write may target.
pub(super) async fn share_notes(p: &Pilot) -> Result<(Uuid, Uuid, Value)> {
    let base = "/api/apps/mcp-connections";
    let saved = p.post(base, json!({
        "display_name":"Fixture Notes", "endpoint":ENDPOINT, "auth":{"kind":"headers","names":["x-api-key"]},
        "credentials":{"x-api-key":KEY}
    })).await?;
    let connection: Uuid = serde_json::from_value(saved["connection"]["id"].clone())?;
    p.post(
        &format!("{base}/{connection}/discover"),
        json!({"revision":1}),
    )
    .await?;
    let tools = format!("{base}/{connection}/tools");
    let (_, listed) = channel_grant(p, &tools, None).await?;
    let list: Uuid = serde_json::from_value(listed["list"]["id"].clone())?;
    p.post(
        &tools,
        json!({"id":list,"policy":{"tools":{NOTE:{"arguments":[{"pointer":"/team","required":true,"one_of":["ENG"]}]}}}}),
    )
    .await?;
    let route = "/api/channels/C1/native-mcp";
    let (_, empty) = channel_grant(p, route, None).await?;
    let grant = p
        .post(
            route,
            json!({"expected_scope_revision":empty["scope_revision"],"expected_grant":null,
                   "approval":list}),
        )
        .await?;
    Ok((connection, list, grant))
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn hosted_mcp_search_only_offers_a_write_after_discovery(db: PgPool) -> Result<()> {
    use std::sync::atomic::AtomicU8;
    let mut p = Pilot::new(db.clone()).await?;
    let writes = Arc::new(Mutex::new(Vec::<Value>::new()));
    let task = serve_notes(&mut p, writes.clone(), Arc::new(AtomicU8::new(NORMAL))).await?;
    let (connection, _, _) = share_notes(&p).await?;
    p.writes("ask").await?;

    let mut queries = vec![(
        "find_tools",
        json!({"query":"Fixture Notes fixture_create_note"}),
    )];
    queries.extend((0..6).map(|index| {
        (
            "tool_search",
            json!({"query":format!("lookup note {index}")}),
        )
    }));
    let mut discovery = batch(&queries);
    for (index, call) in discovery["message"]["tool_calls"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
    {
        call["id"] = json!(format!("search_{index}"));
    }
    let args = json!({"title":"Synthetic note","team":"ENG"});
    p.providers.choices.lock().unwrap().extend([
        discovery,
        batch(&[(
            "file_write",
            json!({"name":"draft.csv","content":"preview only"}),
        )]),
        // The name a provider's documentation uses, not the offered one.
        batch(&[("Fixture_Notes_fixture_create_note", args.clone())]),
    ]);
    let run = p.ask(1, "U1", "Try now").await?;
    assert!(p.slack.shared.lock().unwrap().is_empty());
    assert_eq!(crate::files::waiting(&p.app, run).await?, 0);
    {
        let prompts = p.providers.prompts.lock().unwrap();
        let tools = |request: &Value| {
            request["tools"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        };
        let mut rounds = prompts
            .iter()
            .map(tools)
            .filter(|names| names.iter().any(|name| name == "tool_search"));
        let initial = rounds.next().unwrap();
        assert!(
            !initial
                .iter()
                .any(|name| name == NOTE || name == "find_tools")
        );
        assert!(rounds.any(|names| names.iter().any(|name| name == NOTE)));
    }
    let proposal =
        sqlx::query_scalar::<_, Option<Value>>("SELECT proposal FROM queue_runs WHERE id=$1")
            .bind(run)
            .fetch_one(&db)
            .await?
            .expect("search found the native operation and Hoot drafted the write");
    assert_eq!(proposal["action"]["Native"]["tool"], NOTE);
    assert_eq!(
        proposal["action"]["Native"]["connection"],
        json!(connection)
    );
    assert_eq!(proposal["action"]["Native"]["args"], args);
    assert!(writes.lock().unwrap().is_empty());
    task.abort();
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn hosted_mcp_writes_run_as_the_shared_account_under_the_channel_setting(
    db: PgPool,
) -> Result<()> {
    use std::sync::atomic::AtomicU8;
    let mut p = Pilot::new(db.clone()).await?;
    let writes = Arc::new(Mutex::new(Vec::<Value>::new()));
    let mode = Arc::new(AtomicU8::new(NORMAL));
    let task = serve_notes(&mut p, writes.clone(), mode.clone()).await?;
    let base = "/api/apps/mcp-connections";
    let route = "/api/channels/C1/native-mcp";
    let (connection, list, grant) = share_notes(&p).await?;
    let note = NOTE.to_owned();
    let tools = format!("{base}/{connection}/tools");
    let set = |setting: Value| {
        let (p, tools) = (&p, tools.clone());
        async move {
            p.post(
                &tools,
                json!({"id":list,"tool":{"name":NOTE,"setting":setting}}),
            )
            .await
        }
    };

    let args = json!({"title":"Synthetic note","team":"ENG"});
    let ask_write = |n: u32, args: Value| {
        let p = &p;
        let note = note.clone();
        async move {
            // A turn that stops early leaves its scripted answers behind.
            {
                let mut choices = p.providers.choices.lock().unwrap();
                choices.clear();
                choices.extend([batch(&[(&note, args)]), smart_reply("Done.")]);
            }
            p.ask(n, "U1", &format!("{NOTE_TEXT} titled Synthetic note"))
                .await
        }
    };
    let proposal = |id: Uuid| {
        let db = db.clone();
        async move {
            sqlx::query_scalar::<_, Option<Value>>("SELECT proposal FROM queue_runs WHERE id=$1")
                .bind(id)
                .fetch_one(&db)
                .await
        }
    };
    let receipt = |id: Uuid| {
        let db = db.clone();
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT status FROM plugin_write_receipts WHERE receipt_id=$1 AND plugin_id='native-mcp'",
            )
            .bind(id.to_string())
            .fetch_optional(&db)
            .await
        }
    };
    let offered = |from: usize| {
        p.providers.prompts.lock().unwrap()[from..]
            .iter()
            .any(|request| request["tools"].to_string().contains(&note))
    };

    // With writes off, a write is neither offered nor run.
    p.writes("off").await?;
    let before = p.providers.prompts.lock().unwrap().len();
    let read_only = ask_write(1, args.clone()).await?;
    assert!(!offered(before), "a write is not offered with writes off");
    assert!(proposal(read_only).await?.is_none());
    assert!(writes.lock().unwrap().is_empty());
    p.writes("ask").await?;

    // The connection policy denies another team before any network call.
    let before = p.providers.prompts.lock().unwrap().len();
    let denied = ask_write(2, json!({"title":"Synthetic note","team":"OPS"})).await?;
    assert!(offered(before), "a write is offered with writes on");
    assert!(proposal(denied).await?.is_none());
    assert!(writes.lock().unwrap().is_empty());
    assert!(
        p.providers.prompts.lock().unwrap()[before..]
            .iter()
            .any(|r| r["messages"].to_string().contains("connection policy"))
    );

    // A write that needs confirmation waits for the requester, then runs once.
    let live = r#"untrusted_slack_message from U3 at 100.000002: "The release is frozen.""#;
    *p.slack.thread_page.lock().unwrap() = Some(json!({"messages":[
        {"ts":"100.000001","user":"U1","text":"Root"},
        {"ts":"100.000002","thread_ts":"100.000001","user":"U3","text":"The release is frozen."}
    ]}));
    let first = ask_write(3, args.clone()).await?;
    *p.slack.thread_page.lock().unwrap() = None;
    let stored = proposal(first).await?.expect("a pending native write");
    assert_eq!(stored["action"]["Native"]["tool"], NOTE);
    assert_eq!(stored["action"]["Native"]["args"], args);
    assert!(
        stored["target"]["summary"]
            .as_str()
            .unwrap()
            .contains("shared account")
    );
    assert!(
        writes.lock().unwrap().is_empty(),
        "nothing runs before approval"
    );
    p.ask(4, "U1", &format!("confirm {first}")).await?;
    assert_eq!(*writes.lock().unwrap(), std::slice::from_ref(&args));
    assert_eq!(receipt(first).await?.as_deref(), Some("succeeded"));
    {
        // The approved run continues with the live messages it started with.
        let prompts = p.providers.prompts.lock().unwrap();
        let last = prompts.last().unwrap();
        assert!(
            last["messages"]
                .to_string()
                .contains("Executed after approval")
        );
        assert!(
            super::context(last).contains(&live),
            "{:?}",
            super::context(last)
        );
        assert!(super::asked(last).starts_with("U1 at 300.000003: "));
    }
    // The same approval can't run twice.
    p.ask(5, "U1", &format!("confirm {first}")).await?;
    assert_eq!(writes.lock().unwrap().len(), 1);

    // Arguments changed after the preview abort without contacting the server.
    let tampered = ask_write(6, args.clone()).await?;
    sqlx::query(
        "UPDATE queue_runs SET proposal=jsonb_set(proposal,'{action,Native,args,title}','\"Other\"') WHERE id=$1",
    )
    .bind(tampered)
    .execute(&db)
    .await?;
    p.ask(7, "U1", &format!("confirm {tampered}")).await?;
    assert_eq!(writes.lock().unwrap().len(), 1);
    assert_eq!(receipt(tampered).await?, None);

    // A tool that changed on the server aborts before the write frame.
    let drifted = ask_write(8, args.clone()).await?;
    mode.store(DRIFT, Ordering::SeqCst);
    p.ask(9, "U1", &format!("confirm {drifted}")).await?;
    mode.store(NORMAL, Ordering::SeqCst);
    assert_eq!(writes.lock().unwrap().len(), 1);
    assert_eq!(receipt(drifted).await?.as_deref(), Some("failed"));

    // Turning writes off stops a write that already waits.
    let stopped = ask_write(10, args.clone()).await?;
    assert!(proposal(stopped).await?.is_some());
    p.writes("off").await?;
    p.ask(15, "U1", &format!("confirm {stopped}")).await?;
    assert_eq!(writes.lock().unwrap().len(), 1);
    assert_eq!(receipt(stopped).await?, None);

    // With writes allowed nothing asks, although the thread has earlier
    // turns. An ambiguous answer is recorded as uncertain and not retried.
    p.writes("allow").await?;
    mode.store(BROKEN, Ordering::SeqCst);
    let broken = ask_write(11, args.clone()).await?;
    mode.store(NORMAL, Ordering::SeqCst);
    assert!(proposal(broken).await?.is_none());
    assert_eq!(writes.lock().unwrap().len(), 2);
    let status: Vec<String> = sqlx::query_scalar(
        "SELECT w.status FROM plugin_write_receipts w JOIN channel_action_runs a ON a.receipt::text=w.receipt_id
         WHERE a.run_id=$1 AND w.plugin_id='native-mcp'",
    )
    .bind(broken)
    .fetch_all(&db)
    .await?;
    assert_eq!(status, ["uncertain"]);
    assert!(
        p.providers.prompts.lock().unwrap().last().unwrap()["messages"]
            .to_string()
            .contains("may or may not have happened")
    );

    // The next write runs at once and returns only text.
    let mut repeat = batch(&[(&note, args.clone())]);
    repeat["message"]["tool_calls"][0]["id"] = json!("repeat_note");
    p.providers.choices.lock().unwrap().extend([
        batch(&[(&note, args.clone())]),
        repeat,
        smart_reply("Done."),
    ]);
    let direct = p
        .ask(12, "U1", &format!("{NOTE_TEXT} titled Synthetic note"))
        .await?;
    assert!(proposal(direct).await?.is_none());
    assert_eq!(writes.lock().unwrap().len(), 3);
    let conversation = p.providers.prompts.lock().unwrap().last().unwrap()["messages"].to_string();
    assert!(conversation.contains("NOTE-7"));
    assert!(conversation.contains("Already executed"));
    assert!(!conversation.contains("AAAA") && !conversation.contains(KEY));

    // A look-up and then a create in the same turn both run.
    let lookup = LOOKUP.to_owned();
    let read_then_write = |n: u32, args: Value| {
        let (p, lookup, note) = (&p, lookup.clone(), note.clone());
        async move {
            {
                let mut choices = p.providers.choices.lock().unwrap();
                choices.clear();
                choices.extend([
                    batch(&[(&lookup, json!({"title":"Synthetic note"})), (&note, args)]),
                    smart_reply("Done."),
                ]);
            }
            p.ask(
                n,
                "U1",
                &format!("Look up fixture_lookup_note, then {NOTE_TEXT} titled Synthetic note"),
            )
            .await
        }
    };
    let after_read = read_then_write(20, args.clone()).await?;
    assert!(proposal(after_read).await?.is_none());
    assert_eq!(writes.lock().unwrap().len(), 4);
    assert!(
        p.providers.prompts.lock().unwrap().last().unwrap()["messages"]
            .to_string()
            .contains("NOTE-3"),
        "the read ran in the same turn"
    );
    // A write the connection policy denies stays denied after a read.
    let denied_after_read =
        read_then_write(22, json!({"title":"Synthetic note","team":"OPS"})).await?;
    assert!(proposal(denied_after_read).await?.is_none());
    assert_eq!(writes.lock().unwrap().len(), 4);
    assert!(
        p.providers.prompts.lock().unwrap().last().unwrap()["messages"]
            .to_string()
            .contains("connection policy")
    );

    // A write the server calls destructive asks even here, once Hoot has the
    // new list. An admin can still set it to run without asking.
    mode.store(DESTRUCTIVE, Ordering::SeqCst);
    let discover = format!("{base}/{connection}/discover");
    p.post(&discover, json!({"revision":1})).await?;
    let destructive = ask_write(23, args.clone()).await?;
    assert!(proposal(destructive).await?.is_some());
    assert_eq!(writes.lock().unwrap().len(), 4);
    set(json!("always")).await?;
    p.writes("ask").await?;
    let always = ask_write(24, args.clone()).await?;
    assert!(proposal(always).await?.is_none());
    assert_eq!(writes.lock().unwrap().len(), 5);
    // The choice survives the next refresh.
    mode.store(NORMAL, Ordering::SeqCst);
    p.post(&discover, json!({"revision":1})).await?;
    let (_, kept) = channel_grant(&p, &tools, None).await?;
    assert_eq!(kept["list"]["id"], json!(list));
    assert_eq!(kept["list"]["tools"][0]["access"], "always");
    set(Value::Null).await?;

    // A tool an admin removes stops a pending write without a server call,
    // and is not offered again.
    let removed = ask_write(13, args.clone()).await?;
    assert!(proposal(removed).await?.is_some());
    set(json!("off")).await?;
    p.ask(14, "U1", &format!("confirm {removed}")).await?;
    assert_eq!(writes.lock().unwrap().len(), 5);
    assert_eq!(receipt(removed).await?, None);
    let before = p.providers.prompts.lock().unwrap().len();
    ask_write(16, args.clone()).await?;
    assert!(!offered(before));
    assert_eq!(writes.lock().unwrap().len(), 5);

    // So does a connection that is no longer shared.
    set(Value::Null).await?;
    let unshared = ask_write(17, args.clone()).await?;
    assert!(proposal(unshared).await?.is_some());
    p.post(
        route,
        json!({"expected_scope_revision":grant["scope_revision"],
               "expected_grant":grant["grant"]["id"],"approval":null}),
    )
    .await?;
    p.ask(18, "U1", &format!("confirm {unshared}")).await?;
    assert_eq!(writes.lock().unwrap().len(), 5);
    assert_eq!(receipt(unshared).await?, None);
    task.abort();
    Ok(())
}

const ALPHA: &str = "https://mcp.alpha.fixture.example/mcp";
const BETA: &str = "https://mcp.beta.fixture.example/mcp";
const ALPHA_KEY: &str = "fixture-alpha-key-only";
const BETA_KEY: &str = "fixture-beta-key-only";
/// Both servers offer a tool with this exact name.
const SHARED_LOOKUP: &str = "fixture_lookup_record";
const ALPHA_ONLY: &str = "fixture_alpha_summary";
const CREATE: &str = "fixture_create_record";

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn hosted_mcp_channel_shares_several_independent_connections(db: PgPool) -> Result<()> {
    let mut p = Pilot::new(db.clone()).await?;
    // Every tools/call the servers saw: the credential that sent it, the
    // tool and the arguments.
    let calls = Arc::new(Mutex::new(Vec::<(String, String, Value)>::new()));
    // Grant rows to revoke from inside a call, standing in for an
    // administrator who removes one connection while a turn is running.
    let revoke_on = Arc::new(Mutex::new(None::<(String, Uuid)>));
    let peer = Router::new().route(
        "/mcp",
        any({
            let (calls, revoke_on, db) = (calls.clone(), revoke_on.clone(), db.clone());
            move |method: Method, headers: HeaderMap, body: axum::body::Bytes| {
                let (calls, revoke_on, db) = (calls.clone(), revoke_on.clone(), db.clone());
                async move {
                    assert!(headers.get(header::AUTHORIZATION).is_none());
                    let key = headers["x-api-key"].to_str().unwrap().to_owned();
                    let alpha = match key.as_str() {
                        ALPHA_KEY => true,
                        BETA_KEY => false,
                        other => panic!("unexpected credential {other}"),
                    };
                    if method != Method::POST {
                        return StatusCode::METHOD_NOT_ALLOWED.into_response();
                    }
                    let rpc: Value = serde_json::from_slice(&body).unwrap();
                    let reply = |result| json!({"jsonrpc":"2.0","id":rpc["id"],"result":result});
                    let lookup = json!({"name":SHARED_LOOKUP,
                        "description":"Look up a synthetic fixture record by title",
                        "inputSchema":{"type":"object","properties":{"title":{"type":"string"}},
                          "required":["title"],"additionalProperties":false},
                        "annotations":{"readOnlyHint":true}});
                    let create = json!({"name":CREATE,"description":"Create a synthetic fixture record",
                        "inputSchema":{"type":"object","properties":{"title":{"type":"string"}},
                          "required":["title"],"additionalProperties":false}});
                    match rpc["method"].as_str() {
                        Some("server/discover") => StatusCode::BAD_REQUEST.into_response(),
                        Some("initialize") => (
                            [("Mcp-Session-Id", if alpha { "mcp-alpha" } else { "mcp-beta" })],
                            Json(reply(json!({
                                "protocolVersion":"2025-11-25","capabilities":{"tools":{}},
                                "serverInfo":{"name":if alpha {"Alpha"} else {"Beta"},"version":"1"}
                            }))),
                        )
                            .into_response(),
                        Some("notifications/initialized") => StatusCode::ACCEPTED.into_response(),
                        Some("tools/list") => {
                            let tools = if alpha {
                                json!([lookup, {"name":ALPHA_ONLY,
                                    "description":"Summarize the synthetic alpha fixture records",
                                    "inputSchema":{"type":"object","properties":{"topic":{"type":"string"}},
                                      "required":["topic"],"additionalProperties":false},
                                    "annotations":{"readOnlyHint":true}},
                                    create])
                            } else {
                                json!([lookup, create])
                            };
                            Json(reply(json!({ "tools": tools }))).into_response()
                        }
                        Some("tools/call") => {
                            let name = rpc["params"]["name"].as_str().unwrap().to_owned();
                            calls.lock().unwrap().push((
                                key.clone(),
                                name.clone(),
                                rpc["params"]["arguments"].clone(),
                            ));
                            let revoke = revoke_on
                                .lock()
                                .unwrap()
                                .take_if(|(on, _)| *on == key);
                            if let Some((_, grant)) = revoke {
                                sqlx::query("DELETE FROM native_mcp_channel_reads WHERE id=$1")
                                    .bind(grant)
                                    .execute(&db)
                                    .await
                                    .unwrap();
                            }
                            let text = format!(
                                "Synthetic {} record from {name}.",
                                if alpha { "ALPHA-1" } else { "BETA-1" }
                            );
                            Json(reply(json!({"content":[{"type":"text","text":text}]})))
                                .into_response()
                        }
                        other => panic!("unexpected MCP method {other:?}"),
                    }
                }
            }
        }),
    );
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let fixture = format!("http://{}/mcp", socket.local_addr()?);
    let task = tokio::spawn(async move { axum::serve(socket, peer).await.unwrap() });
    Arc::get_mut(&mut p.app.setup)
        .expect("unique native setup fixture")
        .endpoint = Some(fixture);

    let base = "/api/apps/mcp-connections";
    let connect = |name: &'static str, endpoint: &'static str, key: &'static str| {
        let p = &p;
        async move {
            let saved = p
                .post(base, json!({
                    "display_name":name, "endpoint":endpoint,
                    "auth":{"kind":"headers","names":["x-api-key"]}, "credentials":{"x-api-key":key}
                }))
                .await?;
            let connection: Uuid = serde_json::from_value(saved["connection"]["id"].clone())?;
            p.post(
                &format!("{base}/{connection}/discover"),
                json!({"revision":1}),
            )
            .await?;
            let tools = format!("{base}/{connection}/tools");
            let (_, listed) = channel_grant(p, &tools, None).await?;
            let approval: Uuid = serde_json::from_value(listed["list"]["id"].clone())?;
            anyhow::Ok((connection, approval))
        }
    };
    let (alpha, alpha_approval) = connect("Alpha Docs", ALPHA, ALPHA_KEY).await?;
    let (beta, beta_approval) = connect("Beta Tracker", BETA, BETA_KEY).await?;

    // Each grant is added on its own; the first stays as it was.
    let route = "/api/channels/C1/native-mcp";
    let (_, empty) = channel_grant(&p, route, None).await?;
    assert_eq!(empty["grants"], json!([]));
    let scope = empty["scope_revision"].clone();
    let first = p
        .post(
            route,
            json!({"expected_scope_revision":scope,"expected_grant":null,
                            "approval":alpha_approval}),
        )
        .await?;
    let second = p
        .post(
            route,
            json!({"expected_scope_revision":scope,"expected_grant":null,
                            "approval":beta_approval}),
        )
        .await?;
    let alpha_grant: Uuid = serde_json::from_value(first["grant"]["id"].clone())?;
    let beta_grant: Uuid = serde_json::from_value(second["grant"]["id"].clone())?;
    assert_eq!(second["grants"].as_array().unwrap().len(), 2);
    let (status, listed) = channel_grant(&p, route, None).await?;
    assert_eq!(status, StatusCode::OK);
    let listed: BTreeSet<_> = listed["grants"]
        .as_array()
        .unwrap()
        .iter()
        .map(|grant| (grant["id"].to_string(), grant["connection"].to_string()))
        .collect();
    assert_eq!(
        listed,
        BTreeSet::from([
            (json!(alpha_grant).to_string(), json!(alpha).to_string()),
            (json!(beta_grant).to_string(), json!(beta).to_string()),
        ])
    );
    // The same connection can't be shared twice, and a stale id changes nothing.
    for again in [
        json!({"expected_scope_revision":scope,"expected_grant":null,"approval":alpha_approval}),
        json!({"expected_scope_revision":scope,"expected_grant":Uuid::new_v4(),"approval":null}),
    ] {
        let (status, _) = channel_grant(&p, route, Some(again)).await?;
        assert_eq!(status, StatusCode::CONFLICT);
    }

    // Both connections are offered at once, each under its server's name,
    // because both servers call the tool the same thing.
    let (alpha_lookup, beta_lookup) = (
        format!("alpha_docs_{SHARED_LOOKUP}"),
        format!("beta_tracker_{SHARED_LOOKUP}"),
    );
    let alpha_summary = ALPHA_ONLY.to_owned();
    assert_ne!(alpha_lookup, beta_lookup);
    let before = p.providers.prompts.lock().unwrap().len();
    p.providers.choices.lock().unwrap().clear();
    p.providers.choices.lock().unwrap().extend([
        batch(&[
            (&alpha_lookup, json!({"title":"Roadmap"})),
            (&beta_lookup, json!({"title":"Roadmap"})),
        ]),
        smart_reply("Both fixture servers had a roadmap record."),
    ]);
    let both = p
        .ask(
            1,
            "U1",
            "Use fixture_lookup_record in Alpha Docs and Beta Tracker for Roadmap.",
        )
        .await?;
    {
        let requests = p.providers.prompts.lock().unwrap();
        let offered_both = |request: &Value| {
            let tools = request["tools"].to_string();
            tools.contains(&alpha_lookup) && tools.contains(&beta_lookup)
        };
        assert!(!offered_both(&requests[before]));
        assert!(requests[before + 1..].iter().any(offered_both));
        let conversation = requests.last().unwrap()["messages"].to_string();
        assert!(conversation.contains("ALPHA-1") && conversation.contains("BETA-1"));
        assert!(!conversation.contains(ALPHA_KEY) && !conversation.contains(BETA_KEY));
    }
    {
        let seen = calls.lock().unwrap();
        let mut by: Vec<_> = seen
            .iter()
            .map(|(key, name, _)| (key.as_str(), name.as_str()))
            .collect();
        by.sort();
        assert_eq!(
            by,
            [(ALPHA_KEY, SHARED_LOOKUP), (BETA_KEY, SHARED_LOOKUP)],
            "each read went to its own server with its own credential"
        );
    }
    let receipts = |run: Uuid| {
        let db = db.clone();
        async move {
            sqlx::query_scalar::<_, Uuid>(
                "SELECT grant_id FROM native_mcp_delivery_reads WHERE run_id=$1 ORDER BY grant_id",
            )
            .bind(run)
            .fetch_all(&db)
            .await
        }
    };
    let mut expected = vec![alpha_grant, beta_grant];
    expected.sort();
    assert_eq!(
        receipts(both).await?,
        expected,
        "one receipt per used grant"
    );
    let delivered = |run: Uuid| {
        p.slack
            .sent
            .lock()
            .unwrap()
            .iter()
            .any(|(id, ..)| *id == run)
    };
    assert!(delivered(both));

    // A write through one connection runs with that connection's credential
    // only, after the requester confirms the exact call.
    calls.lock().unwrap().clear();
    let beta_create = format!("beta_tracker_{CREATE}");
    p.providers.choices.lock().unwrap().clear();
    p.providers.choices.lock().unwrap().extend([
        batch(&[(&beta_create, json!({"title":"Synthetic"}))]),
        smart_reply("Waiting for confirmation."),
    ]);
    let write = p
        .ask(
            2,
            "U1",
            "Use fixture_create_record in Beta Tracker titled Synthetic.",
        )
        .await?;
    let proposal: Value =
        sqlx::query_scalar::<_, Option<Value>>("SELECT proposal FROM queue_runs WHERE id=$1")
            .bind(write)
            .fetch_one(&db)
            .await?
            .expect("a pending native write");
    assert_eq!(proposal["action"]["Native"]["grant"], json!(beta_grant));
    assert_eq!(proposal["action"]["Native"]["connection"], json!(beta));
    assert!(calls.lock().unwrap().is_empty());
    p.providers.choices.lock().unwrap().clear();
    p.providers
        .choices
        .lock()
        .unwrap()
        .push_back(smart_reply("The record exists now."));
    p.ask(3, "U1", &format!("confirm {write}")).await?;
    // The same conversation continues with what the server returned.
    let last = p.providers.prompts.lock().unwrap().last().unwrap()["messages"].to_string();
    assert!(last.contains("Executed after approval") && last.contains("titled Synthetic"));
    assert!(
        p.slack
            .sent
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .3
            .contains("The record exists now.")
    );
    assert_eq!(
        *calls.lock().unwrap(),
        [(
            BETA_KEY.to_owned(),
            CREATE.to_owned(),
            json!({"title":"Synthetic"})
        )]
    );

    // Revoking one connection mid-turn stops only its next call. Hoot runs
    // a batch's calls in order, so the removal lands between them.
    calls.lock().unwrap().clear();
    *revoke_on.lock().unwrap() = Some((BETA_KEY.to_owned(), alpha_grant));
    p.providers.choices.lock().unwrap().clear();
    p.providers.choices.lock().unwrap().extend([
        // `batch` names each call after its tool; this one calls a tool twice.
        json!({"finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":[
            {"id":"call_1","type":"function","function":{"name":beta_lookup,"arguments":r#"{"title":"Roadmap"}"#}},
            {"id":"call_2","type":"function","function":{"name":alpha_summary,"arguments":r#"{"topic":"Launch"}"#}},
            {"id":"call_3","type":"function","function":{"name":beta_lookup,"arguments":r#"{"title":"Launch"}"#}},
        ]}}),
        smart_reply("Only Beta Tracker answered."),
    ]);
    let partial = p
        .ask(
            4,
            "U1",
            "Use fixture_lookup_record and fixture_alpha_summary in Alpha Docs and Beta Tracker.",
        )
        .await?;
    assert_eq!(
        calls
            .lock()
            .unwrap()
            .iter()
            .map(|(key, name, _)| (key.as_str(), name.as_str()))
            .collect::<Vec<_>>(),
        [(BETA_KEY, SHARED_LOOKUP), (BETA_KEY, SHARED_LOOKUP)],
        "the removed connection is not called again"
    );
    assert!(
        p.providers.prompts.lock().unwrap().last().unwrap()["messages"]
            .to_string()
            .contains("Native MCP read unavailable")
    );
    assert_eq!(receipts(partial).await?, [beta_grant]);
    assert!(
        delivered(partial),
        "the other connection's answer is delivered"
    );
    let (_, left) = channel_grant(&p, route, None).await?;
    assert_eq!(left["grants"].as_array().unwrap().len(), 1);
    assert_eq!(left["grants"][0]["id"], json!(beta_grant));

    // The next turn offers only the connection that is still shared.
    let before = p.providers.prompts.lock().unwrap().len();
    p.providers.choices.lock().unwrap().extend([
        batch(&[("tool_search", json!({"query":SHARED_LOOKUP}))]),
        smart_reply("Only Beta Tracker is shared now."),
    ]);
    p.ask(
        5,
        "U1",
        "Use fixture_lookup_record in Alpha Docs and Beta Tracker for Roadmap.",
    )
    .await?;
    {
        let request = p.providers.prompts.lock().unwrap()[before + 1].clone();
        let tools = request["tools"].to_string();
        assert!(!tools.contains(&alpha_lookup) && !tools.contains(&alpha_summary));
        // Nothing shares the name any more, so the tool has the server's own.
        assert!(tools.contains(SHARED_LOOKUP) && !tools.contains(&beta_lookup));
        let messages = request["messages"].to_string();
        assert!(messages.contains("BETA-1") && !messages.contains("ALPHA-1"));
    }

    // Delivery rechecks every connection the answer used: data from one that
    // is removed before delivery is never posted.
    let regrant = p
        .post(
            route,
            json!({"expected_scope_revision":scope,"expected_grant":null,
                            "approval":alpha_approval}),
        )
        .await?;
    let alpha_grant: Uuid = serde_json::from_value(regrant["grant"]["id"].clone())?;
    calls.lock().unwrap().clear();
    *revoke_on.lock().unwrap() = Some((BETA_KEY.to_owned(), alpha_grant));
    p.providers.choices.lock().unwrap().clear();
    p.providers.choices.lock().unwrap().extend([
        batch(&[
            (&alpha_lookup, json!({"title":"Roadmap"})),
            (&beta_lookup, json!({"title":"Roadmap"})),
        ]),
        smart_reply("Alpha and Beta both have the record."),
    ]);
    let withdrawn = p
        .ask(
            6,
            "U1",
            "Use fixture_lookup_record in Alpha Docs and Beta Tracker for Roadmap.",
        )
        .await?;
    assert_eq!(calls.lock().unwrap().len(), 2);
    assert!(
        !delivered(withdrawn),
        "an answer that used a removed connection is not delivered"
    );
    let stage: String = sqlx::query_scalar("SELECT stage::text FROM queue_runs WHERE id=$1")
        .bind(withdrawn)
        .fetch_one(&db)
        .await?;
    assert_eq!(stage, "cancelled");
    task.abort();
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn hosted_mcp_tool_lists_follow_the_server_by_themselves(db: PgPool) -> Result<()> {
    use std::sync::atomic::AtomicU8;
    let mut p = Pilot::new(db.clone()).await?;
    let writes = Arc::new(Mutex::new(Vec::<Value>::new()));
    let mode = Arc::new(AtomicU8::new(NORMAL));
    let task = serve_notes(&mut p, writes.clone(), mode.clone()).await?;
    let (connection, list, _) = share_notes(&p).await?;
    let tools = format!("/api/apps/mcp-connections/{connection}/tools");
    let (extra, lookup) = (EXTRA_TOOL.to_owned(), LOOKUP.to_owned());
    let ask = |n: u32, text: &'static str| {
        let (p, lookup) = (&p, lookup.clone());
        async move {
            let before = p.providers.prompts.lock().unwrap().len();
            {
                let mut choices = p.providers.choices.lock().unwrap();
                choices.clear();
                choices.extend([
                    batch(&[("tool_search", json!({"query":text}))]),
                    batch(&[(&lookup, json!({"title":"Synthetic note"}))]),
                    smart_reply("Done."),
                ]);
            }
            p.ask(n, "U1", text).await?;
            let prompts = p.providers.prompts.lock().unwrap();
            anyhow::Ok((
                prompts[before + 1]["tools"].to_string(),
                prompts.last().unwrap()["messages"].to_string(),
            ))
        }
    };
    let listed = async || -> Result<Vec<String>> {
        let (_, listed) = channel_grant(&p, &tools, None).await?;
        assert_eq!(listed["list"]["id"], json!(list), "the list keeps its id");
        Ok(listed["list"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect())
    };

    // The server adds a tool. The tools Hoot already knows keep working.
    mode.store(EXTRA, Ordering::SeqCst);
    let (_, answer) = ask(1, "Look up fixture_lookup_note").await?;
    assert!(answer.contains("NOTE-3"));
    assert_eq!(listed().await?, [NOTE, LOOKUP]);

    // Once the list is due, the next run has it refreshed in the background.
    sqlx::query("UPDATE native_mcp_catalog_approvals SET checked_at=now()-interval '1 hour'")
        .execute(&db)
        .await?;
    ask(2, "Look up fixture_lookup_note").await?;
    for _ in 0..100 {
        if listed().await?.len() == 3 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(listed().await?, [NOTE, EXTRA_TOOL, LOOKUP]);
    let (offered, _) = ask(3, "Use fixture_list_notebooks and fixture_lookup_note").await?;
    assert!(offered.contains(&extra), "a new read is discoverable");
    let policy: Value = channel_grant(&p, &tools, None).await?.1["list"]["policy"].clone();
    assert!(policy["tools"][NOTE].is_object(), "the policy is kept");
    assert!(writes.lock().unwrap().is_empty());
    task.abort();
    Ok(())
}

async fn read_access(p: &Pilot, headers: &HeaderMap, route: &str) -> Result<(StatusCode, Value)> {
    let mut req = Request::builder().uri(route).body(Body::empty())?;
    req.headers_mut().extend(headers.clone());
    let response = web::router(p.app.clone()).oneshot(req).await?;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 256 * 1024).await?;
    Ok((status, serde_json::from_slice(&bytes)?))
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn hosted_mcp_access_preview_matches_what_a_run_does(db: PgPool) -> Result<()> {
    use std::sync::atomic::AtomicU8;
    let mut p = Pilot::new(db.clone()).await?;
    let writes = Arc::new(Mutex::new(Vec::<Value>::new()));
    let mode = Arc::new(AtomicU8::new(NORMAL));
    let task = serve_notes(&mut p, writes.clone(), mode.clone()).await?;
    let (connection, list, grant) = share_notes(&p).await?;
    let base = "/api/apps/mcp-connections";
    let tools = format!("{base}/{connection}/tools");
    let route = |tool: &str| format!("/api/channels/C1/access?connection={connection}&tool={tool}");
    let preview = |tool: &'static str| {
        let (p, route) = (&p, route(tool));
        async move {
            let (status, body) = read_access(p, &p.headers, &route).await?;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert!(!body.to_string().contains(KEY));
            let found = &body["native_tool"];
            assert_eq!(found["connection"], json!(connection));
            assert_eq!(found["tool"], tool);
            anyhow::Ok(match found["reason"].as_str() {
                Some(reason) => format!("{}:{reason}", found["status"].as_str().unwrap()),
                None => found["status"].as_str().unwrap().to_owned(),
            })
        }
    };
    let set = |setting: &'static str| {
        let (p, tools) = (&p, tools.clone());
        async move {
            p.post(
                &tools,
                json!({"id":list,"tool":{"name":NOTE,"setting":setting}}),
            )
            .await
        }
    };
    let args = json!({"title":"Synthetic note","team":"ENG"});
    let ask_write = |n: u32| {
        let (p, args) = (&p, args.clone());
        async move {
            {
                let mut choices = p.providers.choices.lock().unwrap();
                choices.clear();
                choices.extend([batch(&[(NOTE, args)]), smart_reply("Done.")]);
            }
            p.ask(n, "U1", &format!("{NOTE_TEXT} titled Synthetic note"))
                .await
        }
    };
    let proposal = |id: Uuid| {
        let db = db.clone();
        async move {
            sqlx::query_scalar::<_, Option<Value>>("SELECT proposal FROM queue_runs WHERE id=$1")
                .bind(id)
                .fetch_one(&db)
                .await
        }
    };

    p.writes("off").await?;
    assert_eq!(preview(NOTE).await?, "blocked:writes_off");
    assert_eq!(preview(LOOKUP).await?, "read");
    let off = ask_write(1).await?;
    assert!(proposal(off).await?.is_none());
    assert!(writes.lock().unwrap().is_empty());

    p.writes("ask").await?;
    assert_eq!(preview(NOTE).await?, "write_approval");
    let asked = ask_write(2).await?;
    assert!(proposal(asked).await?.is_some());
    assert!(writes.lock().unwrap().is_empty(), "a preview runs nothing");

    p.writes("allow").await?;
    assert_eq!(preview(NOTE).await?, "write_allowed");
    let allowed = ask_write(3).await?;
    assert!(proposal(allowed).await?.is_none());
    assert_eq!(writes.lock().unwrap().len(), 1);

    mode.store(DESTRUCTIVE, Ordering::SeqCst);
    p.post(
        &format!("{base}/{connection}/discover"),
        json!({"revision":1}),
    )
    .await?;
    assert_eq!(preview(NOTE).await?, "write_approval");
    let destructive = ask_write(4).await?;
    assert!(proposal(destructive).await?.is_some());
    assert_eq!(writes.lock().unwrap().len(), 1);
    set("always").await?;
    assert_eq!(preview(NOTE).await?, "write_allowed");
    set("off").await?;
    assert_eq!(preview(NOTE).await?, "blocked:tool_off");
    assert_eq!(preview("fixture_missing").await?, "blocked:tool_not_listed");

    sqlx::query("UPDATE channel_settings SET network_block_all=true WHERE channel='C1'")
        .execute(&db)
        .await?;
    assert_eq!(preview(LOOKUP).await?, "blocked:network");
    sqlx::query("UPDATE channel_settings SET network_block_all=false WHERE channel='C1'")
        .execute(&db)
        .await?;

    let u2 = auth::test_headers(&p.app, "U2").await;
    let (status, _) = read_access(&p, &u2, &route(LOOKUP)).await?;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "only an admin sees a preview"
    );
    let (status, member) = read_access(&p, &u2, "/api/channels/C1/access").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(member.get("native_tool").is_none());
    for bad in [
        "/api/channels/C1/access?connection=not-a-connection&tool=x".to_owned(),
        format!("/api/channels/C1/access?connection={connection}"),
        format!("/api/channels/C1/access?connection={connection}&tool=a%20b"),
    ] {
        let (status, _) = read_access(&p, &p.headers, &bad).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }
    let other = Uuid::new_v4();
    let (_, unknown) = read_access(
        &p,
        &p.headers,
        &format!("/api/channels/C1/access?connection={other}&tool={LOOKUP}"),
    )
    .await?;
    assert_eq!(unknown["native_tool"]["status"], "blocked");
    assert_eq!(unknown["native_tool"]["reason"], "not_shared");
    *p.slack.channel_members.lock().unwrap() = Some(Vec::new());
    let (status, _) = read_access(&p, &p.headers, &route(LOOKUP)).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "membership is verified");
    *p.slack.channel_members.lock().unwrap() = None;

    set("write").await?;
    p.writes("ask").await?;
    assert_eq!(preview(NOTE).await?, "write_approval");
    let waiting = ask_write(5).await?;
    assert!(proposal(waiting).await?.is_some());
    let (_, current) = channel_grant(&p, "/api/channels/C1/native-mcp", None).await?;
    p.post(
        "/api/channels/C1/native-mcp",
        json!({"expected_scope_revision":current["scope_revision"],
               "expected_grant":grant["grant"]["id"],"approval":null}),
    )
    .await?;
    assert_eq!(preview(NOTE).await?, "blocked:not_shared");
    p.ask(6, "U1", &format!("confirm {waiting}")).await?;
    assert_eq!(
        writes.lock().unwrap().len(),
        1,
        "a revoked grant runs nothing"
    );

    let (_, current) = channel_grant(&p, "/api/channels/C1/native-mcp", None).await?;
    p.post(
        "/api/channels/C1/native-mcp",
        json!({"expected_scope_revision":current["scope_revision"],
               "expected_grant":null,"approval":list}),
    )
    .await?;
    assert_eq!(preview(LOOKUP).await?, "read");
    sqlx::query(
        "UPDATE native_mcp_catalog_approvals SET snapshot=decode(repeat('00',64),'hex') WHERE id=$1",
    )
    .bind(list)
    .execute(&db)
    .await?;
    assert_eq!(preview(LOOKUP).await?, "unknown");
    task.abort();
    Ok(())
}
