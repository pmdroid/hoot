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
    for payload in [
        "data: 1\n\n",
        "data: {}\n",
        "data: nope\n\n",
        "data: {}\n\ndata: {}\n\n",
        ": comment\n\n",
    ] {
        assert!(mcp::single_event(payload.as_bytes()).is_none());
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
    match form["grant_type"].as_str() {
        "authorization_code" => assert!(form["code_verifier"].len() >= 43),
        "refresh_token" => assert_eq!(form["refresh_token"], "rotate"),
        _ => panic!("unexpected grant"),
    }
    Json(json!({"access_token":form["grant_type"],"refresh_token":"rotate","expires_in":3600}))
}

async fn mcp_reply(headers: HeaderMap, Json(req): Json<Value>) -> Response {
    assert_eq!(headers["accept"], "application/json, text/event-stream");
    assert_eq!(headers["mcp-protocol-version"], "2026-07-28");
    assert_eq!(
        req["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"],
        "2026-07-28"
    );
    assert_eq!(req["method"], "tools/call");
    assert_eq!(headers["mcp-method"], "tools/call");
    assert_eq!(headers["mcp-name"], "lookup");
    match req["params"]["arguments"]["query"].as_str().unwrap() {
        "error" => (StatusCode::BAD_REQUEST,Json(json!({"jsonrpc":"2.0","id":1,"error":{"code":-32020,"message":"leak-marker"}}))).into_response(),
        "legacy" => (StatusCode::BAD_REQUEST,Json(json!({"jsonrpc":"2.0","id":1,"error":{"code":-32042,"message":"leak-marker","data":{"elicitations":[{"mode":"url","url":"https://api.fixture.example/login?code=leak-marker"}]}}}))).into_response(),
        q @ ("untrusted"|"form"|"http"|"userinfo") => {
            let url=match q {
                "untrusted"=>"https://api.fixture.example.evil.example/login",
                "http"=>"http://api.fixture.example/login",
                "userinfo"=>"https://other.example@api.fixture.example/login",
                _=>"https://api.fixture.example/login"
            };
            let mode=if q=="form" {"form"} else {"url"};
            Json(json!({"jsonrpc":"2.0","id":1,"result":{"resultType":"input_required","inputRequests":{"auth":{"method":"elicitation/create","params":{"mode":mode,"url":url}}}}})).into_response()
        }
        "stream" => {
            assert_eq!(headers["authorization"], "Bearer authorization_code");
            let stream = concat!(
                ": ping\r\n\r\nevent: message\r\n",
                "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"items\":\r\n",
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
            Json(json!({"jsonrpc":"2.0","id":1,"result":{"items":[{"id":"json"}]}})).into_response()
        }
    }
}
