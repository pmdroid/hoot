use super::*;

fn mcp_declarations() -> (Value, Value) {
    let mut manifest: Value = serde_json::from_str(MANIFEST).unwrap();
    let mut approval: Value = serde_json::from_str(FIXTURE_APPROVAL).unwrap();
    let d = manifest["plugins"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|d| d["plugin"] == "http_fixture")
        .unwrap();
    let a = &mut approval["plugins"]["http_fixture"];
    d["routeFields"] = json!(["gateway"]);
    a["routeFields"] = d["routeFields"].clone();
    let mut search = d["operations"]["search"].clone();
    search["mcp"] = json!("2026-07-28");
    search["route"] = json!("/mcp/{gateway}");
    let mut create = search.clone();
    search["mcp_tool"] = json!("lookup");
    a["mcp_tools"] = json!({"mcpSearch":"lookup"});
    create["access"] = json!("write");
    d["operations"] = json!({"mcpSearch":search,"create":create});
    a["operations"] = json!({"mcpSearch":"read","create":"write"});
    a["routes"] = json!({"mcpSearch":"POST /mcp/{gateway}","create":"POST /mcp/{gateway}"});
    a["mcp"] = json!({"mcpSearch":"2026-07-28","create":"2026-07-28"});
    for c in [&mut d["credential"], &mut a["credential"]] {
        c["public_client"] = json!(true);
        c["allow_write_without_scope"] = json!(true);
        c["resource"] = json!("https://api.fixture.example/mcp/{gateway}");
    }
    d["credential"]["fields"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    d["credential"]["scopes"] = json!(["mcp", "offline_access"]);
    d["credential"]["write_scopes"] = json!([]);
    (manifest, approval)
}

fn mcp_registry(manifest: &Value, approval: &Value) -> Registry {
    Registry::new(
        manifest::parse(&manifest.to_string()).unwrap(),
        &policy::parse(&approval.to_string()).unwrap(),
    )
}

#[test]
fn mcp_options_must_match_review_and_public_clients_require_pkce() {
    let (manifest, approval) = mcp_declarations();
    let plugin = "http_fixture";
    let registry = mcp_registry(&manifest, &approval);
    let d = registry.get(plugin).unwrap();
    for slug in ["", ".", "..", "a/b", "a%2fb", "x?other=1", "two words"] {
        assert!(d.route_params(&json!({"gateway":slug})).is_err());
    }
    for key in ["mcp", "mcp_tools", "routes", "routeFields"] {
        let mut changed = approval.clone();
        changed["plugins"][plugin]
            .as_object_mut()
            .unwrap()
            .remove(key);
        assert!(mcp_registry(&manifest, &changed).get(plugin).is_err());
    }
    for key in ["public_client", "allow_write_without_scope", "resource"] {
        let mut changed = approval.clone();
        changed["plugins"][plugin]["credential"]
            .as_object_mut()
            .unwrap()
            .remove(key);
        assert!(mcp_registry(&manifest, &changed).get(plugin).is_err());
    }
    for (path, value) in [
        ("/credential/pkce", json!(false)),
        ("/operations/mcpSearch/mcp", json!("invalid")),
        ("/operations/mcpSearch/method", json!("PUT")),
        ("/credential/resource", json!("https://elsewhere.example")),
    ] {
        let mut changed = manifest.clone();
        let entry = changed["plugins"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|d| d["plugin"] == plugin)
            .unwrap();
        *entry.pointer_mut(path).unwrap() = value;
        assert!(mcp_registry(&changed, &approval).get(plugin).is_err());
    }
}

#[tokio::test]
async fn public_oauth_binds_consent_refresh_and_mcp_to_the_approved_gateway() {
    let (manifest, approval) = mcp_declarations();
    let store = Memory::default();
    let plugin = "http_fixture";
    store.set_fields(plugin, SHARED, &[("client_id", b"public-test")]);
    let configure = |slug: &str| {
        store.settings.lock().unwrap().insert(
            (plugin.into(), SHARED.into()),
            json!({"gateway":slug, "unrelated":"never forward"}),
        );
    };
    configure("my-gateway");
    let http = Router::new()
        .route("/oauth/token", axum::routing::post(public_token))
        .route("/mcp/my-gateway", axum::routing::post(mcp_reply));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, http).await.unwrap() });
    let make = |m: &Value, a: &Value| {
        Broker::new(
            Arc::new(mcp_registry(m, a)),
            Arc::new(store.clone()),
            client(),
        )
        .with_rewrite(&url)
    };
    let b = make(&manifest, &approval).scoped(&json!({"gateway":"my-gateway"}));
    let stale = consent(&b, false).await;
    configure("another");
    assert!(
        oauth::finish(&b, plugin, "session-a", &stale, "code", PUBLIC)
            .await
            .is_err()
    );
    configure("my-gateway");
    let start = oauth::start(&b, plugin, SHARED, "session-a", false, PUBLIC)
        .await
        .unwrap();
    let query: BTreeMap<_, _> = start.query_pairs().into_owned().collect();
    assert_eq!(query["scope"], "mcp offline_access");
    assert_eq!(query["code_challenge_method"], "S256");
    assert_eq!(
        start
            .query_pairs()
            .map(|(name, _)| name.into_owned())
            .collect::<Vec<_>>(),
        [
            "client_id",
            "redirect_uri",
            "response_type",
            "state",
            "resource",
            "scope",
            "code_challenge",
            "code_challenge_method"
        ]
    );
    assert_eq!(
        query["resource"],
        "https://api.fixture.example/mcp/my-gateway"
    );
    oauth::finish(&b, plugin, "session-a", &query["state"], "code", PUBLIC)
        .await
        .unwrap();
    let target = Url::parse(&query["resource"]).unwrap();
    let d = b.registry.get(plugin).unwrap();
    assert!(
        credential::headers(&b, d, SHARED, Access::Write, &target)
            .await
            .is_err()
    );
    let result = make(&manifest, &approval)
        .setup_read(plugin, SHARED, "mcpSearch", json!({"query":"stream"}), None)
        .await
        .unwrap();
    assert_eq!(result["items"][0]["id"], "streamed");
    assert!(
        b.read_operation(&read(), "mcpSearch", json!({"query":"large"}))
            .await
            .is_err()
    );
    let (log, _guard) = crate::telemetry::capture::Capture::start();
    for query in ["error", "legacy", "untrusted", "form", "http", "userinfo"] {
        let err = b
            .read_operation(&read(), "mcpSearch", json!({"query":query}))
            .await
            .unwrap_err();
        assert_eq!(
            err.is::<mcp::Login>(),
            query == "legacy",
            "{query}: {err:?}"
        );
        assert!(!format!("{err:?}").contains("leak-marker"));
    }
    assert!(
        log.named("plugin.mcp")
            .iter()
            .any(|e| e["reason"] == "mcp_error" && e["code"] == "-32020")
    );
    assert!(!format!("{:?}", log.events()).contains("leak-marker"));
    expire(&store).await;
    let result = b
        .read_operation(&read(), "mcpSearch", json!({"query":"json"}))
        .await
        .unwrap();
    assert_eq!(result["items"][0]["id"], "json");
    let other = make(&manifest, &approval).scoped(&json!({"gateway":"different"}));
    assert!(
        other
            .read_operation(&read(), "mcpSearch", json!({"query":"json"}))
            .await
            .is_err()
    );
    assert!(
        b.plan(
            plugin,
            "create",
            json!({"project":"overridden","title":"bad"})
        )
        .await
        .is_err()
    );
    let state = consent(&b, true).await;
    oauth::finish(&b, plugin, "session-a", &state, "code", PUBLIC)
        .await
        .unwrap();
    assert!(
        credential::headers(&b, d, SHARED, Access::Write, &target)
            .await
            .is_ok()
    );
    let (mut m, mut a) = mcp_declarations();
    m["plugins"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|p| p["plugin"] == plugin)
        .unwrap()["credential"]["allow_write_without_scope"] = json!(false);
    a["plugins"][plugin]["credential"]["allow_write_without_scope"] = json!(false);
    assert!(
        oauth::start(&make(&m, &a), plugin, SHARED, "session-a", true, PUBLIC)
            .await
            .is_err()
    );
    server.abort();
}

async fn public_token(headers: HeaderMap, body: Bytes) -> Json<Value> {
    let form: BTreeMap<String, String> = url::form_urlencoded::parse(&body).into_owned().collect();
    assert_eq!(form["client_id"], "public-test");
    assert!(!form.contains_key("client_secret") && !headers.contains_key("authorization"));
    assert_eq!(
        form["resource"],
        "https://api.fixture.example/mcp/my-gateway"
    );
    let order: Vec<_> = url::form_urlencoded::parse(&body)
        .map(|(name, _)| name.into_owned())
        .collect();
    match form["grant_type"].as_str() {
        "authorization_code" => {
            assert!(form["code_verifier"].len() >= 43);
            assert_eq!(
                order,
                [
                    "grant_type",
                    "code",
                    "redirect_uri",
                    "client_id",
                    "resource",
                    "code_verifier"
                ]
            );
        }
        "refresh_token" => {
            assert_eq!(form["refresh_token"], "rotate");
            assert_eq!(
                order,
                ["grant_type", "refresh_token", "client_id", "resource"]
            );
        }
        _ => panic!("unexpected grant"),
    }
    Json(json!({"access_token":form["grant_type"],"refresh_token":"rotate","expires_in":3600}))
}

async fn mcp_reply(headers: HeaderMap, Json(req): Json<Value>) -> Response {
    assert_eq!(headers["accept"], "text/event-stream, application/json");
    assert_eq!(headers["mcp-protocol-version"], "2026-07-28");
    assert_eq!(
        req["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"],
        "2026-07-28"
    );
    assert_eq!(req["method"], "tools/call");
    assert_eq!(headers["mcp-method"], "tools/call");
    assert_eq!(headers["mcp-name"], "lookup");
    match req["params"]["arguments"]["query"].as_str().unwrap() {
        "error" => (StatusCode::BAD_REQUEST,Json(json!({"jsonrpc":"2.0","id":req["id"],"error":{"code":-32020,"message":"leak-marker"}}))).into_response(),
        "legacy" => (StatusCode::BAD_REQUEST,Json(json!({"jsonrpc":"2.0","id":req["id"],"error":{"code":-32042,"message":"leak-marker","data":{"elicitations":[{"mode":"url","url":"https://api.fixture.example/login?code=leak-marker"}]}}}))).into_response(),
        q @ ("untrusted"|"form"|"http"|"userinfo") => {
            let url=match q {
                "untrusted"=>"https://api.fixture.example.evil.example/login",
                "http"=>"http://api.fixture.example/login",
                "userinfo"=>"https://other.example@api.fixture.example/login",
                _=>"https://api.fixture.example/login"
            };
            let mode=if q=="form" {"form"} else {"url"};
            Json(json!({"jsonrpc":"2.0","id":req["id"],"result":{"resultType":"input_required","inputRequests":{"auth":{"method":"elicitation/create","params":{"mode":mode,"url":url}}}}})).into_response()
        }
        "stream" => {
            assert_eq!(headers["authorization"], "Bearer authorization_code");
            let stream = concat!(
                ": ping\r\n\r\nevent: message\r\n",
                "data: {\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{\"items\":\r\n",
                "data: [{\"id\":\"streamed\"}]}}\r\n\r\n"
            );
            (
                [("content-type", "text/event-stream; charset=utf-8")],
                stream,
            )
                .into_response()
        }
        "large" => {
            let stream = format!(
                ": {}\n\ndata: {{}}\n\n",
                " ".repeat(manifest::MAX_RESPONSE + 1)
            );
            ([("content-type", "text/event-stream")], stream).into_response()
        }
        _ => {
            assert_eq!(headers["authorization"], "Bearer refresh_token");
            Json(json!({"jsonrpc":"2.0","id":req["id"],"result":{"items":[{"id":"json"}]}})).into_response()
        }
    }
}

#[tokio::test]
async fn hosted_mcp_binds_oauth_and_session_to_one_reviewed_call() {
    let (mut manifest, mut approval) = mcp_declarations();
    let plugin = "http_fixture";
    let entry = manifest["plugins"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|p| p["plugin"] == plugin)
        .unwrap();
    entry["operations"]["mcpSearch"]["mcp"] = json!("auto");
    assert!(mcp_registry(&manifest, &approval).get(plugin).is_err());
    approval["plugins"][plugin]["mcp"]["mcpSearch"] = json!("auto");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let http = Router::new()
        .route("/oauth/token", axum::routing::post(public_token))
        .route("/mcp/my-gateway", any(move |method: HttpMethod, headers: HeaderMap, bytes: Bytes| {
            let log = log.clone();
            async move {
                assert_eq!(headers["authorization"],"Bearer authorization_code");
                if method==HttpMethod::POST {assert_eq!(headers["accept"],"text/event-stream, application/json");}
                if method == HttpMethod::GET {return StatusCode::METHOD_NOT_ALLOWED.into_response();}
                let mut seen = log.lock().unwrap();
                let req: Value = if method == HttpMethod::DELETE {
                    assert!(bytes.is_empty());
                    json!({"method":"DELETE"})
                } else { serde_json::from_slice(&bytes).unwrap() };
                let name = req["method"].as_str().unwrap();
                if name == "server/discover" {
                    if matches!(seen.len(), 8 | 11) {
                        seen.push(name.to_owned());
                        return Json(json!({"jsonrpc":"2.0","id":req["id"],"result":{"resultType":"complete","capabilities":{"tools":{}},"ttlMs":60000,"cacheScope":"public",
                            "acceptedVersion":"2026-07-28","supportedVersions":["2025-11-25","2026-07-28"]
                        }})).into_response();
                    }
                    assert!(seen.is_empty(), "expected a cached revision");
                    assert_eq!(headers["mcp-method"],"server/discover");
                    assert_eq!(headers["mcp-protocol-version"],"2026-07-28");
                    assert!(!headers.contains_key("mcp-name"));
                    return StatusCode::BAD_REQUEST.into_response();
                }
                if seen.len() >= 9 {
                    assert_eq!(name,"tools/call");
                    assert_eq!(headers["mcp-method"],name);
                    assert_eq!(headers["mcp-name"],"lookup");
                    assert_eq!(headers["mcp-protocol-version"],"2026-07-28");
                    assert!(!headers.contains_key("mcp-session-id"));
                    assert_eq!(req["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"],"2026-07-28");
                    seen.push(name.to_owned());
                    return Json(json!({"jsonrpc":"2.0","id":req["id"],"result":{"items":[{"id":"modern"}]}})).into_response();
                }
                assert!(!headers.contains_key("mcp-method"));
                seen.push(name.to_owned());
                if name == "initialize" {
                    assert!(!headers.contains_key("mcp-session-id"));
                    assert!(!headers.contains_key("mcp-protocol-version"));
                    assert_eq!(req["params"]["protocolVersion"],"2025-11-25");
                    let version = if seen.len() > 7 {"2025-06-18"} else {"2025-11-25"};
                    let reply = Json(json!({"jsonrpc":"2.0","id":req["id"],"result":{"serverInfo":{"name":"fixture","version":"1"},"protocolVersion":version,"capabilities":{"tools":{}}}}));
                    if seen.len() == 1 {
                        return ([("Mcp-Session-Id","session-one")],reply).into_response();
                    }
                    return reply.into_response();
                }
                assert_eq!(headers["mcp-protocol-version"],"2025-11-25");
                if seen.len() <= 4 { assert_eq!(headers["mcp-session-id"],"session-one"); }
                else { assert!(!headers.contains_key("mcp-session-id")); }
                match name {
                    "notifications/initialized" => {
                        assert!(req.get("id").is_none());
                        StatusCode::ACCEPTED.into_response()
                    }
                    "tools/call" => {
                        assert!(req["params"]["_meta"].get("io.modelcontextprotocol/protocolVersion").is_none());
                        assert_eq!(req["params"]["name"],"lookup");
                        assert_eq!(req["params"]["arguments"]["query"],"test");
                        ([("content-type","text/event-stream")],concat!(
                            ": keepalive\r\n\r\n",
                            "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\n\n",
                            "data: {\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{\"items\":[{\"id\":\"found\"}]}}\n\n"
                        ).replace("\"id\":0", &format!("\"id\":{}",req["id"]))).into_response()
                    }
                    "DELETE" => StatusCode::METHOD_NOT_ALLOWED.into_response(),
                    _ => panic!("unexpected MCP method")
                }
            }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, http).await.unwrap() });
    let store = Memory::default();
    store.set_fields(plugin, SHARED, &[("client_id", b"public-test")]);
    store.settings.lock().unwrap().insert(
        (plugin.into(), SHARED.into()),
        json!({"gateway":"my-gateway"}),
    );
    let b = Broker::new(
        Arc::new(mcp_registry(&manifest, &approval)),
        Arc::new(store),
        client(),
    )
    .with_rewrite(&url)
    .scoped(&json!({"gateway":"my-gateway"}));
    let state = consent(&b, false).await;
    oauth::finish(&b, plugin, "session-a", &state, "code", PUBLIC)
        .await
        .unwrap();
    for _ in 0..2 {
        let reply = b
            .read_operation(&read(), "mcpSearch", json!({"query":"test"}))
            .await
            .unwrap();
        assert_eq!(reply["items"][0]["id"], "found");
    }
    assert!(
        b.read_operation(&read(), "mcpSearch", json!({"query":"test"}))
            .await
            .is_err()
    );
    // A rejected initialization invalidates the cached revision. A new
    // request can then discover dual support and use the latest revision.
    for _ in 0..2 {
        let reply = b
            .read_operation(&read(), "mcpSearch", json!({"query":"test"}))
            .await
            .unwrap();
        assert_eq!(reply["items"][0]["id"], "modern");
    }
    assert_eq!(
        *seen.lock().unwrap(),
        [
            "initialize",
            "notifications/initialized",
            "tools/call",
            "DELETE",
            "initialize",
            "notifications/initialized",
            "tools/call",
            "initialize",
            "server/discover",
            "tools/call",
            "tools/call"
        ]
    );

    // Even with a valid credential and a successful discovery, revoking
    // the grant while connecting must prevent the actual tools/call.
    struct Revoked(Arc<Mutex<Vec<String>>>);
    #[async_trait::async_trait]
    impl Guard for Revoked {
        async fn check(&self) -> Result<()> {
            ensure!(self.0.lock().unwrap().len() == 11, "grant revoked");
            Ok(())
        }
    }
    let plan = b
        .plan(plugin, "mcpSearch", json!({"query":"test"}))
        .await
        .unwrap();
    let mut token = reqwest::header::HeaderValue::from_static("Bearer authorization_code");
    token.set_sensitive(true);
    let mut extra = reqwest::header::HeaderValue::from_static("new-connection");
    extra.set_sensitive(true);
    let req = client()
        .post(format!("{url}/mcp/my-gateway"))
        .header("authorization", token)
        .header("x-fixture", extra);
    let guard = Revoked(seen.clone());
    let result = mcp::hosted(b.registry.get(plugin).unwrap(), Some(&guard), req, &plan).await;
    assert!(matches!(result,Err(Failure::Rejected(e)) if e.to_string()=="grant revoked"));
    assert_eq!(&seen.lock().unwrap()[11..], ["server/discover"]);
    server.abort();
}

#[tokio::test]
async fn admin_skill_transport_reads_one_reviewed_endpoint_and_stops_on_key_change() {
    use crate::broker::mcp::{
        skill_host,
        skill_review::{Installation, Review},
    };
    let plugin = "key_fixture";
    let mut manifest: Value = serde_json::from_str(MANIFEST).unwrap();
    let mut approval: Value = serde_json::from_str(FIXTURE_APPROVAL).unwrap();
    let key = manifest["plugins"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|entry| entry["plugin"] == plugin)
        .unwrap();
    let operation = &mut key["operations"]["metrics"];
    operation["route"] = json!("/mcp");
    operation["method"] = json!("POST");
    operation["body"] = json!(true);
    operation["mcp"] = json!("2026-07-28");
    operation["query"] = json!([]);
    approval["plugins"][plugin]["mcp"] = json!({"metrics":"2026-07-28"});
    approval["plugins"][plugin]["routes"] = json!({"metrics":"POST /mcp"});
    let registry = mcp_registry(&manifest, &approval);
    assert!(skill_host::available(&registry, plugin));

    let calls = Arc::new(Mutex::new(Vec::new()));
    let log = calls.clone();
    let api = Router::new().route("/mcp", axum::routing::post(
        move |headers: HeaderMap, Json(request): Json<Value>| {
            let log = log.clone();
            async move {
                assert_eq!(headers["x-api-key"], "synthetic-api-key");
                assert_eq!(headers["mcp-protocol-version"], "2026-07-28");
                assert_eq!(headers["mcp-method"], request["method"].as_str().unwrap());
                let method = request["method"].as_str().unwrap();
                log.lock().unwrap().push(method.to_owned());
                let mut result = match method {
                    "server/discover" => json!({"supportedVersions":["2026-07-28"],
                        "capabilities":{"resources":{},"extensions":{"io.modelcontextprotocol/skills":{}}}
                    }),
                    "skills/list" => json!({"skills":[]}),
                    _ => panic!("unexpected operation on the host-only transport"),
                };
                result["ttlMs"] = json!(1);
                result["cacheScope"] = json!("private");
                result["resultType"] = json!("complete");
                Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result}))
            }
        },
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
    let store = Memory::default();
    store.set_fields(
        plugin,
        SHARED,
        &[
            ("api_key", b"synthetic-api-key"),
            ("app_key", b"synthetic-app-key"),
        ],
    );
    let broker =
        Broker::new(Arc::new(registry), Arc::new(store.clone()), client()).with_rewrite(&base);
    let client = skill_host::Client::new(broker, plugin.into())
        .await
        .unwrap();
    let mut discovery = Review::negotiate(
        client,
        Installation {
            workspace: "fixture".into(),
            generation: 1,
            plugin: plugin.into(),
            connection: SHARED.into(),
            revision: 1,
        },
    )
    .await
    .unwrap();
    assert!(discovery.list().await.unwrap().is_empty());
    store.set_fields(
        plugin,
        SHARED,
        &[
            ("api_key", b"new-synthetic-key"),
            ("app_key", b"synthetic-app-key"),
        ],
    );
    assert!(discovery.list().await.is_err());
    assert_eq!(*calls.lock().unwrap(), ["server/discover", "skills/list"]);
    assert!(!mcp::permitted(
        &json!({"jsonrpc":"2.0","id":1,"method":"skills/list"}),
        Access::Read,
        None
    ));
    server.abort();
}

#[tokio::test]
async fn hosted_catalog_follows_empty_middle_page_without_changing_plugin_reply() {
    let (manifest, approval) = mcp_declarations();
    let registry = Arc::new(mcp_registry(&manifest, &approval));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let log = calls.clone();
    let router = Router::new().route(
        "/mcp/my-gateway",
        axum::routing::post(move |headers: HeaderMap, Json(request): Json<Value>| {
            let log = log.clone();
            async move {
                assert_eq!(headers["authorization"], "Bearer synthetic-catalog");
                assert_eq!(request["method"], "tools/list");
                let cursor = request["params"]["cursor"].as_str();
                log.lock().unwrap().push(cursor.map(str::to_owned));
                let tool = |name| json!({"name":name,"inputSchema":{"type":"object"}});
                let (tools, next) = match cursor {
                    None => (vec![tool("First")], Some("middle")),
                    Some("middle") => (vec![], Some("last")),
                    Some("last") => (vec![tool("Last")], None),
                    _ => panic!("invented cursor"),
                };
                let mut result = json!({"resultType":"complete","tools":tools});
                if let Some(next) = next {
                    result["nextCursor"] = json!(next);
                }
                Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let wire = format!("http://{}/mcp/my-gateway", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let plugin = "http_fixture";
    let broker = Broker::new(registry.clone(), Arc::new(Memory::default()), client())
        .scoped(&json!({"gateway":"my-gateway"}));
    let mut planned = broker
        .plan(plugin, "mcpSearch", json!({"query":"test"}))
        .await
        .unwrap();
    planned.body = Some(json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}));
    let reads = mcp::reads::Reads::default();
    let policy = mcp::reads::Policy::default();
    let mut auth = reqwest::header::HeaderValue::from_static("Bearer synthetic-catalog");
    auth.set_sensitive(true);
    let req = client().post(wire).header("authorization", auth);
    let (first, _) = mcp::hosted_catalog(
        registry.get(plugin).unwrap(),
        None,
        req,
        &planned,
        Some(mcp::CatalogObservation {
            reads: &reads,
            policy: &policy,
            connection: SHARED,
        }),
    )
    .await
    .unwrap_or_else(|_| panic!("synthetic MCP list transport failed"));
    assert_eq!(first["result"]["nextCursor"], "middle");
    assert_eq!(first["result"]["tools"][0]["name"], "First");
    let catalog = reads.take_metadata(plugin).unwrap();
    assert_eq!(catalog[0]["name"], "First");
    assert_eq!(catalog[1]["name"], "Last");
    assert_eq!(
        *calls.lock().unwrap(),
        [None, Some("middle".into()), Some("last".into())]
    );
    server.abort();
}
