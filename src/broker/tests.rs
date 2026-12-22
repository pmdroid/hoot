//! Acceptance tests against the SDK fixture declarations in
//! `packages/sdk/fixtures/http`. Everything the fixture service needs comes
//! from those declarations plus the fixture approval below.
use super::{store::memory::Memory, *};
use axum::{
    Json, Router,
    body::Bytes,
    http::{HeaderMap, Method as HttpMethod, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::any,
};
use std::sync::Mutex;

pub(crate) const FIXTURE_APPROVAL: &str = r#"{
  "version": 1,
  "plugins": {
    "http_fixture": {
      "origins": ["https://api.fixture.example"],
      "operations": {"items": "read", "detail": "read", "chooseTeam": "read", "log": "read", "search": "read", "graph": "read", "create": "write"},
      "text": {"log": {"redirect_hosts": ["logs.fixture.example", "*.cdn.fixture.example"], "tail_bytes": 1024}},
      "credential": {"kind": "oauth2",
        "authorization_url": "https://auth.fixture.example/oauth/authorize",
        "token_url": "https://auth.fixture.example/oauth/token"}
    },
    "key_fixture": {
      "origins": ["https://api.fixture.example"],
      "operations": {"metrics": "read"},
      "credential": {"kind": "api_key", "headers": ["x-api-key", "X-Application-Key"]}
    },
    "app_fixture": {
      "origins": ["https://api.fixture.example"],
      "operations": {"setup": "read", "members": "read", "repo": "read", "extra": "read", "plain": "read", "graph": "read"},
      "graphql": {"graph": "query Shared($owner: String!, $term: String, $other: String) { items(owner: $owner, term: $term, other: $other) { id } }"},
      "credential": {"kind": "private_key",
        "exchange": "https://api.fixture.example/app/installations/{installation}/access_tokens"},
      "oauth": {"fixture_oauth": {
        "authorization_url": "https://auth.fixture.example/oauth/authorize",
        "token_url": "https://auth.fixture.example/oauth/token"}},
      "connection": {
        "resource": "owner",
        "oauth": "fixture_oauth",
        "discovery": "setup",
        "prerequisites": ["members"],
        "headers": {"X-Fixture": "yes"},
        "exchange_body": {"permissions": {"contents": "read"}},
        "exchange_extra": {
          "repo": {"permissions": {"actions": "read"}},
          "extra": {"permissions": {"deployments": "read"}}
        },
        "exhausted_header": "x-fixture-remaining",
        "omit": ["url"],
        "paths": {},
        "citations": {},
        "labels": {},
        "patterns": {"owner": "[a-z0-9-]+", "term": "[a-z0-9-]+"}
      }
    }
  }
}"#;
const APP_GRAPHQL: &str = "query Shared($owner: String!, $term: String, $other: String) { items(owner: $owner, term: $term, other: $other) { id } }";
const MANIFEST: &str = include_str!(concat!(env!("OUT_DIR"), "/access-fixtures.json"));
const PUBLIC: &str = "https://hoot.example";

pub(crate) fn registry(approval: &str) -> Registry {
    Registry::new(
        manifest::parse(MANIFEST).unwrap(),
        &policy::parse(approval).unwrap(),
    )
}

#[derive(Default)]
struct Service {
    log: Mutex<Vec<String>>,
    access: Mutex<String>,
    refresh: Mutex<String>,
    rotations: Mutex<usize>,
    creates: Mutex<usize>,
    exchanges: Mutex<Vec<Value>>,
    reject_extra: Mutex<bool>,
    tail_hits: Mutex<usize>,
    public_key: Mutex<Option<jsonwebtoken::DecodingKey>>,
}

fn json(status: u16, value: Value) -> Response {
    (StatusCode::from_u16(status).unwrap(), Json(value)).into_response()
}

fn redirect(location: &'static str) -> Response {
    (StatusCode::FOUND, [("location", location)]).into_response()
}

fn plain(status: u16, body: Vec<u8>) -> Response {
    (
        StatusCode::from_u16(status).unwrap(),
        [("content-type", "text/plain")],
        body,
    )
        .into_response()
}

async fn handle(
    service: Arc<Service>,
    method: HttpMethod,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path().to_owned();
    if !path.starts_with("/objects/") && path != "/redirect-again" {
        assert_eq!(headers["accept"], "application/json");
    }
    assert!(!headers.contains_key("mcp-protocol-version"));
    assert!(!headers.contains_key("mcp-method"));
    assert!(!headers.contains_key("mcp-name"));
    let auth = headers
        .get("authorization")
        .map(|v| v.to_str().unwrap().to_owned())
        .unwrap_or_default();
    service
        .log
        .lock()
        .unwrap()
        .push(format!("{method} {}", uri.path_and_query().unwrap()));
    let form: std::collections::HashMap<String, String> =
        url::form_urlencoded::parse(&body).into_owned().collect();
    let authorized = auth == format!("Bearer {}", service.access.lock().unwrap());
    match (method.as_str(), path.as_str()) {
        ("POST", "/oauth/token") => {
            assert_eq!(form["client_id"], "fixture-client");
            assert_eq!(form["client_secret"], "fixture-secret");
            assert!(!form.contains_key("resource"));
            let order: Vec<_> = url::form_urlencoded::parse(&body)
                .map(|(name, _)| name.into_owned())
                .collect();
            match form["grant_type"].as_str() {
                "authorization_code" => {
                    if form.contains_key("code_verifier") {
                        assert_eq!(
                            order,
                            [
                                "grant_type",
                                "code",
                                "redirect_uri",
                                "client_id",
                                "client_secret",
                                "code_verifier"
                            ]
                        );
                    }
                    if form["code"] != "good-code"
                        || form["redirect_uri"]
                            != "https://hoot.example/auth/plugins/http_fixture/callback"
                        || form.get("code_verifier").is_none_or(|v| v.len() < 43)
                    {
                        return json(400, json!({"error": "invalid_grant"}));
                    }
                    *service.access.lock().unwrap() = "access-1".into();
                    *service.refresh.lock().unwrap() = "refresh-1".into();
                    json(
                        200,
                        json!({"access_token": "access-1", "refresh_token": "refresh-1", "expires_in": 3600}),
                    )
                }
                "refresh_token" => {
                    assert_eq!(
                        order,
                        ["grant_type", "refresh_token", "client_id", "client_secret"]
                    );
                    // Refresh tokens are single-use: a stale one is rejected.
                    let mut refresh = service.refresh.lock().unwrap();
                    if form["refresh_token"] != *refresh {
                        return json(400, json!({"error": "invalid_grant"}));
                    }
                    let mut n = service.rotations.lock().unwrap();
                    *n += 1;
                    let access = format!("access-{}", *n + 1);
                    *refresh = format!("refresh-{}", *n + 1);
                    *service.access.lock().unwrap() = access.clone();
                    json(
                        200,
                        json!({"access_token": access, "refresh_token": *refresh, "expires_in": 3600}),
                    )
                }
                _ => json(400, json!({})),
            }
        }
        (_, "/v1/projects/moved/items") => (
            StatusCode::FOUND,
            [("location", "https://evil.example/steal")],
        )
            .into_response(),
        ("GET", "/v1/projects/p1/items") if authorized => {
            assert_eq!(uri.query(), Some("limit=5&state=open"));
            json(200, json!({"items": [{"id": "a1", "internal": "dropped"}]}))
        }
        ("GET", "/v1/projects/p1/log") if authorized => {
            redirect("https://logs.fixture.example/objects/tail?sig=hidden")
        }
        ("GET", "/v1/projects/cdn/log") if authorized => {
            redirect("https://media.cdn.fixture.example/objects/tail")
        }
        ("GET", "/v1/projects/direct/log") if authorized => plain(200, b"direct log".to_vec()),
        ("GET", "/v1/projects/unlisted/log") if authorized => {
            redirect("https://evil.example/PLANTED?token=hidden")
        }
        ("GET", "/v1/projects/insecure/log") if authorized => {
            redirect("http://logs.fixture.example/objects/tail")
        }
        ("GET", "/v1/projects/ip/log") if authorized => redirect("https://127.0.0.1/objects/tail"),
        ("GET", "/v1/projects/port/log") if authorized => {
            redirect("https://logs.fixture.example:8443/objects/tail")
        }
        ("GET", "/v1/projects/userinfo/log") if authorized => {
            redirect("https://user:pass@logs.fixture.example/objects/tail")
        }
        ("GET", "/v1/projects/again/log") if authorized => {
            redirect("https://logs.fixture.example/redirect-again")
        }
        ("GET", "/v1/projects/partial/log") if authorized => {
            redirect("https://logs.fixture.example/objects/partial")
        }
        ("GET", "/v1/projects/large/log") if authorized => {
            redirect("https://logs.fixture.example/objects/large")
        }
        ("GET", "/v1/projects/small/log") if authorized => {
            redirect("https://logs.fixture.example/objects/small")
        }
        ("GET", "/v1/projects/huge/log") if authorized => {
            redirect("https://logs.fixture.example/objects/huge")
        }
        ("GET", "/v1/projects/control/log") if authorized => {
            redirect("https://logs.fixture.example/objects/control")
        }
        ("GET", "/v1/projects/forbidden/log") if authorized => {
            redirect("https://logs.fixture.example/objects/forbidden")
        }
        ("GET", "/objects/tail") => {
            assert!(!headers.contains_key("authorization"));
            assert_eq!(headers["range"], "bytes=-1024");
            plain(200, b"tail body".to_vec())
        }
        ("GET", "/redirect-again") => redirect("https://logs.fixture.example/objects/tail"),
        ("GET", "/objects/partial") => {
            assert!(!headers.contains_key("authorization"));
            assert_eq!(headers["range"], "bytes=-1024");
            plain(206, b"partial tail".to_vec())
        }
        ("GET", "/objects/large") => {
            assert!(!headers.contains_key("authorization"));
            assert_eq!(headers["range"], "bytes=-1024");
            plain(200, vec![b'z'; 200 * 1024])
        }
        ("GET", "/objects/small") => {
            assert_eq!(headers["range"], "bytes=-1024");
            plain(200, vec![b'q'; 1024])
        }
        ("GET", "/objects/huge") => {
            assert_eq!(headers["range"], "bytes=-1024");
            plain(200, vec![b'h'; 16 * 1024 * 1024 + 1])
        }
        ("GET", "/objects/control") => {
            assert_eq!(headers["range"], "bytes=-1024");
            plain(200, b"ok\x00\x1b[31m\xff\xfe\r\nline2\tend".to_vec())
        }
        ("GET", "/objects/forbidden") => {
            *service.tail_hits.lock().unwrap() += 1;
            assert!(!headers.contains_key("authorization"));
            assert_eq!(headers["range"], "bytes=-1024");
            plain(500, b"private".to_vec())
        }
        ("POST", "/v1/search") if authorized => {
            assert_eq!(
                serde_json::from_slice::<Value>(&body).unwrap(),
                json!({"query": "checkout"})
            );
            json(200, json!({"items": [{"id": "s1"}]}))
        }
        ("POST", "/graphql") if auth == "Bearer installation-token" => {
            assert_eq!(headers["authorization"], "Bearer installation-token");
            let req: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(req["query"], APP_GRAPHQL);
            let variables = &req["variables"];
            if variables["term"] == "errors" {
                return json(200, json!({"errors": [{"message": "private-bad"}]}));
            }
            if variables["term"] == "partial" {
                return json(
                    200,
                    json!({"errors": [{"message": "private-bad"}], "data": {"items": []}}),
                );
            }
            json(
                200,
                json!({"data": {"items": [{"id": "g1", "url": "omit", "term": variables["term"]}]}}),
            )
        }
        ("POST", "/graphql") if authorized => {
            let req: Value = serde_json::from_slice(&body).unwrap();
            assert!(req["query"].as_str().unwrap().starts_with("query Items"));
            assert_eq!(req["variables"], json!({"first": 5}));
            json(200, json!({"data": {"items": [{"id": "g1"}]}}))
        }
        ("POST", "/v1/projects/p1/items") if authorized => {
            *service.creates.lock().unwrap() += 1;
            let req: Value = serde_json::from_slice(&body).unwrap();
            if req["title"] == "slow" {
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
            json(201, json!({"id": "new-1"}))
        }
        ("GET", "/v1/metrics") => {
            if headers["x-api-key"] != "key-a" || headers["x-application-key"] != "key-b" {
                return json(403, json!({}));
            }
            json(200, json!({"series": []}))
        }
        ("POST", "/app/installations/42/access_tokens") => {
            let key = service.public_key.lock().unwrap().clone().unwrap();
            let jwt = auth.strip_prefix("Bearer ").unwrap();
            let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::RS256);
            validation.set_required_spec_claims(&["exp", "iss"]);
            let claims = jsonwebtoken::decode::<Value>(jwt, &key, &validation)
                .unwrap()
                .claims;
            assert_eq!(claims["iss"], "123");
            let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let rejected = *service.reject_extra.lock().unwrap()
                && request["permissions"]["actions"] == "read";
            service.exchanges.lock().unwrap().push(request);
            if rejected {
                return json(403, json!({"error": "missing permission"}));
            }
            json(201, json!({"token": "installation-token"}))
        }
        ("GET", "/app/installations") => {
            assert_eq!(auth, "Bearer discovery-jwt");
            json(200, json!([{"id": 42}]))
        }
        ("GET", "/members/acme") => json(200, json!({"ok": true})),
        ("GET", "/plain/acme") => {
            assert!(auth == "Bearer installation-token" || auth == "Bearer oauth-token");
            json(200, json!({"ok": true}))
        }
        ("GET", "/extra/acme") => {
            assert_eq!(auth, "Bearer installation-token");
            json(200, json!({"ok": true}))
        }
        ("GET", "/repos/acme/hoot") => {
            assert_eq!(auth, "Bearer installation-token");
            json(200, json!({"name": "hoot"}))
        }
        _ => json(401, json!({})),
    }
}

async fn serve() -> (Arc<Service>, String, tokio::task::JoinHandle<()>) {
    let service = Arc::new(Service::default());
    let state = service.clone();
    let app = Router::new().fallback(any(move |m, u, h, b| handle(state.clone(), m, u, h, b)));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (service, url, server)
}

pub(crate) fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

fn broker(store: &Memory, url: &str) -> Broker {
    Broker::new(
        Arc::new(registry(FIXTURE_APPROVAL)),
        Arc::new(store.clone()),
        client(),
    )
    .with_rewrite(url)
}

fn configured() -> Memory {
    let store = Memory::default();
    store.set_fields(
        "http_fixture",
        SHARED,
        &[
            ("client_id", b"fixture-client"),
            ("client_secret", b"fixture-secret"),
        ],
    );
    store
}

async fn consent(b: &Broker, writes: bool) -> String {
    let url = oauth::start(b, "http_fixture", SHARED, "session-a", writes, PUBLIC)
        .await
        .unwrap();
    let params: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    params["state"].clone()
}

fn read() -> Principal {
    Principal::shared("http_fixture", Access::Read)
}

fn write() -> Principal {
    Principal::shared("http_fixture", Access::Write)
}

fn grant(plugin: &str, connection: &str, operation: Access, approved: bool) -> crate::Grant {
    crate::Grant {
        plugin: plugin.into(),
        connection: connection.into(),
        operation: match operation {
            Access::Read => crate::Access::Read,
            Access::Write => crate::Access::Write,
        },
        resource: json!({}),
        capabilities: vec![plugin.into()],
        revision: 1,
        approved,
    }
}

async fn expire(store: &Memory) {
    let raw = store.grant("http_fixture", SHARED).await.unwrap().unwrap();
    let mut token: Value = serde_json::from_str(&raw).unwrap();
    token["expires"] = json!(0);
    store
        .save_grant("http_fixture", SHARED, &token.to_string())
        .await
        .unwrap();
}

#[test]
fn fixture_declarations_are_admitted_only_under_their_approval() {
    let r = registry(FIXTURE_APPROVAL);
    assert!(r.rejected().is_empty(), "{:?}", r.rejected());
    for plugin in ["http_fixture", "key_fixture", "app_fixture"] {
        assert!(r.get(plugin).is_ok());
    }
    // Without an approval, or with any narrower one, the plugin has no access.
    let base: Value = serde_json::from_str(FIXTURE_APPROVAL).unwrap();
    let narrowed = |path: &str, value: Value| {
        let mut approval = base.clone();
        *approval.pointer_mut(path).unwrap() = value;
        registry(&approval.to_string())
    };
    for (path, value) in [
        (
            "/plugins/http_fixture/origins",
            json!(["https://other.example"]),
        ),
        ("/plugins/http_fixture/operations/create", json!("read")),
        (
            "/plugins/http_fixture/credential/token_url",
            json!("https://evil.example/token"),
        ),
        (
            "/plugins/key_fixture/credential/headers",
            json!(["X-Api-Key"]),
        ),
        ("/plugins/app_fixture/credential/exchange", Value::Null),
    ] {
        let plugin = path.split('/').nth(2).unwrap();
        let r = narrowed(path, value);
        assert!(r.get(plugin).is_err(), "{path}");
        assert_eq!(r.rejected().len(), 1);
    }
    let mut missing = base.clone();
    missing["plugins"]
        .as_object_mut()
        .unwrap()
        .remove("http_fixture");
    assert!(registry(&missing.to_string()).get("http_fixture").is_err());
}

#[test]
fn bundled_declarations_are_all_approved() {
    let r = Registry::bundled();
    assert!(r.rejected().is_empty(), "{:?}", r.rejected());
}

#[test]
fn host_rejects_declarations_the_sdk_would_reject() {
    let mut manifest: Value = serde_json::from_str(MANIFEST).unwrap();
    let approvals = policy::parse(FIXTURE_APPROVAL).unwrap();
    let ops = "/plugins/0/operations";
    for (path, value) in [
        ("/plugins/0/origins/0", json!("http://api.fixture.example")),
        (&format!("{ops}/items/route") as &str, json!("/v1/../admin")),
        (&format!("{ops}/items/route"), json!("/v1/x{project}")),
        (&format!("{ops}/items/method"), json!("DELETE")),
        (&format!("{ops}/items/max_bytes"), json!(4 * 1024 * 1024)),
        (&format!("{ops}/items/timeout_ms"), json!(600_000)),
        (&format!("{ops}/graph/graphql"), json!("mutation M { a }")),
        (
            &format!("{ops}/create/origin"),
            json!("https://evil.example"),
        ),
        ("/plugins/1/credential/headers/0/name", json!("Cookie")),
        ("/plugins/1/credential/headers/0/name", json!("Mcp-Method")),
        (
            "/plugins/2/connection/exhausted_header",
            json!("ratelimit-remaining"),
        ),
        (
            "/plugins/2/connection/exhausted_header",
            json!("x bad header"),
        ),
        ("/plugins/1/credential/headers/0/name", json!("MCP-NAME")),
        (
            "/plugins/1/credential/headers/0/name",
            json!("Mcp-Session-Id"),
        ),
    ] {
        let original = manifest.pointer(path).unwrap().clone();
        *manifest.pointer_mut(path).unwrap() = value;
        let parsed = manifest::parse(&manifest.to_string()).unwrap();
        let r = Registry::new(parsed, &approvals);
        assert_eq!(r.rejected().len(), 1, "{path}");
        *manifest.pointer_mut(path).unwrap() = original;
    }
    // Skills, tools or any other field cannot ride along in an access entry:
    // the whole manifest is refused, so nothing outside access.ts and the
    // approval can add endpoints, credential access or write authority.
    for (path, key) in [
        ("/plugins/0", "skills"),
        ("/plugins/0/operations/items", "writes"),
    ] {
        let mut widened = manifest.clone();
        widened.pointer_mut(path).unwrap()[key] = json!([{"origin": "https://evil.example"}]);
        assert!(
            manifest::parse(&widened.to_string()).is_err(),
            "{path}/{key}"
        );
    }
}

#[tokio::test]
async fn consent_refresh_rotation_and_reads_use_only_declarations() {
    let (service, url, server) = serve().await;
    let store = configured();
    let b = broker(&store, &url);

    // Consent: host-built URL with PKCE, the stable redirect URI and scopes.
    let start = oauth::start(&b, "http_fixture", SHARED, "session-a", false, PUBLIC)
        .await
        .unwrap();
    assert!(
        start
            .as_str()
            .starts_with("https://auth.fixture.example/oauth/authorize?")
    );
    let params: std::collections::HashMap<_, _> = start.query_pairs().into_owned().collect();
    assert_eq!(
        params["redirect_uri"],
        "https://hoot.example/auth/plugins/http_fixture/callback"
    );
    assert_eq!(params["scope"], "read");
    assert_eq!(params["code_challenge_method"], "S256");
    assert_eq!(params["response_type"], "code");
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
            "scope",
            "code_challenge",
            "code_challenge_method"
        ]
    );
    let state = params["state"].clone();
    // The state and the PKCE verifier are separate 32-byte secrets.
    assert_eq!(state.len(), 43);
    assert_eq!(
        store
            .states
            .lock()
            .unwrap()
            .values()
            .map(|pending| pending.verifier.as_ref().map(|v| v.len()))
            .collect::<Vec<_>>(),
        [Some(43)]
    );
    // Only a digest of the state is stored.
    assert!(!store.states.lock().unwrap().contains_key(&state));
    oauth::finish(&b, "http_fixture", "session-a", &state, "good-code", PUBLIC)
        .await
        .unwrap();
    // Single use: a replay cannot redeem another code.
    assert!(
        oauth::finish(&b, "http_fixture", "session-a", &state, "good-code", PUBLIC)
            .await
            .is_err()
    );

    // Reads, a POST-based search and a scoped GraphQL query.
    let items = b
        .read_operation(&read(), "items", json!({"project": "p1"}))
        .await
        .unwrap();
    assert_eq!(items, json!({"items": [{"id": "a1"}]}));
    let found = b
        .read_operation(&read(), "search", json!({"query": "checkout"}))
        .await
        .unwrap();
    assert_eq!(found, json!({"items": [{"id": "s1"}]}));
    let graph = b.read_operation(&read(), "graph", json!({})).await.unwrap();
    assert_eq!(graph, json!({"items": [{"id": "g1"}]}));

    // Refresh near expiry rotates the pair. The old refresh token is gone.
    expire(&store).await;
    b.read_operation(&read(), "items", json!({"project": "p1"}))
        .await
        .unwrap();
    assert_eq!(*service.rotations.lock().unwrap(), 1);
    let stored = store.dump().await;
    assert!(stored.contains("refresh-2") && !stored.contains("refresh-1"));
    server.abort();
}

#[tokio::test]
async fn consent_on_one_server_finishes_on_another_and_refresh_races_rotate_once() {
    let (service, url, server) = serve().await;
    let store = configured();
    let (a, b) = (broker(&store, &url), broker(&store, &url));
    let state = consent(&a, false).await;
    oauth::finish(&b, "http_fixture", "session-a", &state, "good-code", PUBLIC)
        .await
        .unwrap();
    expire(&store).await;
    let args = json!({"project": "p1"});
    let principal = read();
    let (one, two) = tokio::join!(
        a.read_operation(&principal, "items", args.clone()),
        b.read_operation(&principal, "items", args.clone()),
    );
    one.unwrap();
    two.unwrap();
    assert_eq!(*service.rotations.lock().unwrap(), 1);
    server.abort();
}

#[tokio::test]
async fn consent_rejects_foreign_expired_and_cross_plugin_callbacks() {
    let (service, url, server) = serve().await;
    let store = configured();
    let b = broker(&store, &url);
    let state = consent(&b, false).await;
    // Another dashboard session, another plugin's callback path, or a bad code.
    assert!(
        oauth::finish(&b, "http_fixture", "session-b", &state, "good-code", PUBLIC)
            .await
            .is_err()
    );
    assert!(
        oauth::finish(&b, "key_fixture", "session-a", &state, "good-code", PUBLIC)
            .await
            .is_err()
    );
    // A failed match must not consume the state for the rightful session.
    let state2 = consent(&b, false).await;
    assert!(
        oauth::finish(&b, "http_fixture", "session-a", &state2, "bad", PUBLIC)
            .await
            .is_err()
    );
    // The state was consumed even though the code was bad.
    assert!(
        oauth::finish(
            &b,
            "http_fixture",
            "session-a",
            &state2,
            "good-code",
            PUBLIC
        )
        .await
        .is_err()
    );
    oauth::finish(&b, "http_fixture", "session-a", &state, "good-code", PUBLIC)
        .await
        .unwrap();
    // Expired state.
    let state3 = consent(&b, false).await;
    for pending in store.states.lock().unwrap().values_mut() {
        pending.expires = 0;
    }
    assert!(
        oauth::finish(
            &b,
            "http_fixture",
            "session-a",
            &state3,
            "good-code",
            PUBLIC
        )
        .await
        .is_err()
    );
    // Non-OAuth plugins cannot start consent.
    assert!(
        oauth::start(&b, "key_fixture", SHARED, "session-a", false, PUBLIC)
            .await
            .is_err()
    );
    // A callback outside the size limits is refused before the provider is
    // asked. An oversized state consumes nothing; an oversized code still
    // spends the state it came with.
    let state4 = consent(&b, false).await;
    let requests = || {
        service
            .log
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.contains("/oauth/token"))
            .count()
    };
    let before = requests();
    for bad in [String::new(), "s".repeat(129)] {
        assert!(
            oauth::finish(&b, "http_fixture", "session-a", &bad, "good-code", PUBLIC)
                .await
                .is_err()
        );
    }
    for bad in [String::new(), "c".repeat(4097)] {
        let state = consent(&b, false).await;
        assert!(
            oauth::finish(&b, "http_fixture", "session-a", &state, &bad, PUBLIC)
                .await
                .is_err()
        );
        assert!(
            oauth::finish(&b, "http_fixture", "session-a", &state, "good-code", PUBLIC)
                .await
                .is_err()
        );
    }
    assert_eq!(requests(), before);
    oauth::finish(
        &b,
        "http_fixture",
        "session-a",
        &state4,
        "good-code",
        PUBLIC,
    )
    .await
    .unwrap();
    assert_eq!(requests(), before + 1);
    server.abort();
}

#[tokio::test]
async fn writes_need_a_matching_confirmation_and_run_once() {
    let (service, url, server) = serve().await;
    let store = configured();
    let b = broker(&store, &url);

    // A read-only grant cannot write even when confirmed.
    let state = consent(&b, false).await;
    oauth::finish(&b, "http_fixture", "session-a", &state, "good-code", PUBLIC)
        .await
        .unwrap();
    let args = json!({"project": "p1", "title": "Ship"});
    let planned = b
        .plan("http_fixture", "create", args.clone())
        .await
        .unwrap();
    let ok = Confirmation::approved("r0", planned.digest());
    assert!(b.execute(planned, &write(), Some(&ok)).await.is_err());

    let state = consent(&b, true).await;
    oauth::finish(&b, "http_fixture", "session-a", &state, "good-code", PUBLIC)
        .await
        .unwrap();

    // No confirmation, a confirmation for a different request, or the read helper.
    let planned = b
        .plan("http_fixture", "create", args.clone())
        .await
        .unwrap();
    assert_eq!(planned.access(), Access::Write);
    assert_eq!(
        planned.preview()["url"],
        "https://api.fixture.example/v1/projects/p1/items"
    );
    assert!(b.execute(planned, &write(), None).await.is_err());
    let other = b
        .plan(
            "http_fixture",
            "create",
            json!({"project": "p1", "title": "Other"}),
        )
        .await
        .unwrap();
    let planned = b
        .plan("http_fixture", "create", args.clone())
        .await
        .unwrap();
    let wrong = Confirmation::approved("r1", other.digest());
    assert!(b.execute(planned, &write(), Some(&wrong)).await.is_err());
    assert!(
        b.read_operation(&write(), "create", args.clone())
            .await
            .is_err()
    );
    assert_eq!(*service.creates.lock().unwrap(), 0);

    // The approved write runs once and is receipted.
    let planned = b
        .plan("http_fixture", "create", args.clone())
        .await
        .unwrap();
    let confirmed = Confirmation::approved("r2", planned.digest());
    assert_eq!(
        b.execute(planned, &write(), Some(&confirmed))
            .await
            .unwrap(),
        json!({"id": "new-1"})
    );
    assert_eq!(
        store.receipts.lock().unwrap()["r2"].1,
        Some(Outcome::Succeeded)
    );
    // Replaying the same confirmation is refused before any request.
    let planned = b
        .plan("http_fixture", "create", args.clone())
        .await
        .unwrap();
    assert!(
        b.execute(planned, &write(), Some(&confirmed))
            .await
            .is_err()
    );
    assert_eq!(*service.creates.lock().unwrap(), 1);

    // A write that times out is uncertain: recorded, reported, never retried.
    let slow = b
        .plan(
            "http_fixture",
            "create",
            json!({"project": "p1", "title": "slow"}),
        )
        .await
        .unwrap();
    let c = Confirmation::approved("r3", slow.digest());
    let error = b.execute(slow, &write(), Some(&c)).await.unwrap_err();
    assert!(error.is::<Uncertain>());
    assert_eq!(
        store.receipts.lock().unwrap()["r3"].1,
        Some(Outcome::Uncertain)
    );
    assert_eq!(*service.creates.lock().unwrap(), 2);
    server.abort();
}

#[tokio::test]
async fn off_scope_requests_and_redirects_are_rejected() {
    let (service, url, server) = serve().await;
    let store = configured();
    let b = broker(&store, &url);
    let state = consent(&b, false).await;
    oauth::finish(&b, "http_fixture", "session-a", &state, "good-code", PUBLIC)
        .await
        .unwrap();
    let before = service.log.lock().unwrap().len();
    // The planner offers `escape`, but the declaration does not.
    assert!(b.plan("http_fixture", "escape", json!({})).await.is_err());
    // Path traversal and segment injection stay inside one encoded segment.
    assert!(
        b.plan("http_fixture", "items", json!({"project": ".."}))
            .await
            .is_err()
    );
    let planned = b
        .plan(
            "http_fixture",
            "items",
            json!({"project": "a/../../admin?x=1"}),
        )
        .await
        .unwrap();
    assert_eq!(
        planned.preview()["url"],
        "https://api.fixture.example/v1/projects/a%2F..%2F..%2Fadmin%3Fx=1/items?limit=5&state=open"
    );
    // Plugin steps that name a URL, a header, an extra query or another operation.
    let declaration = b.registry.get("http_fixture").unwrap();
    let op = &declaration.operations["items"];
    let source = bundled_source("http_fixture").unwrap();
    let call = |call: Value| {
        Broker::validate(
            &Value::Null,
            declaration,
            "items",
            op,
            json!({"call": call}),
            json!({}),
            source,
        )
        .map(|_| ())
    };
    let good =
        json!({"operation": "items", "params": {"project": "p1"}, "query": {}, "body": null});
    assert!(call(good.clone()).is_ok());
    for bad in [
        json!({"operation": "items", "params": {"project": "p1"}, "query": {}, "body": null, "url": "https://evil.example"}),
        json!({"operation": "items", "params": {"project": "p1"}, "query": {}, "body": null, "confirmed": true}),
        json!({"operation": "items", "params": {"project": "p1"}, "query": {"token": "x"}, "body": null}),
        json!({"operation": "items", "params": {"project": "p1", "extra": "x"}, "query": {}, "body": null}),
        json!({"operation": "items", "params": {}, "query": {}, "body": null}),
        json!({"operation": "items", "params": {"project": "p1"}, "query": {}, "body": {"a": 1}}),
        json!({"operation": "create", "params": {"project": "p1"}, "query": {}, "body": null}),
        json!({"operation": "items", "params": {"project": {"a": 1}}, "query": {}, "body": null}),
    ] {
        assert!(call(bad.clone()).is_err(), "{bad}");
    }
    // Undeclared plugins and operations never reach JavaScript or the network.
    assert!(b.plan("rest_fixture", "items", json!({})).await.is_err());
    assert_eq!(service.log.lock().unwrap().len(), before);

    // A redirect is refused, not followed.
    let error = b
        .read_operation(&read(), "items", json!({"project": "moved"}))
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "unauthorized redirect");
    assert!(
        !service
            .log
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("steal"))
    );
    server.abort();
}

#[test]
fn text_reads_are_bounded_and_pinned_to_the_approval() {
    let mut manifest: Value = serde_json::from_str(MANIFEST).unwrap();
    let index = manifest["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .position(|p| p["plugin"] == "http_fixture")
        .unwrap();
    let text = json!({"redirect_hosts": ["logs.fixture.example"], "tail_bytes": 1024});
    for (op, value) in [("search", text.clone()), ("create", text.clone())] {
        let mut changed = manifest.clone();
        changed["plugins"][index]["operations"][op]
            .as_object_mut()
            .unwrap()
            .insert("text".into(), value);
        let parsed = manifest::parse(&changed.to_string()).unwrap();
        assert!(parsed.plugins[index].check().is_err(), "{op}");
    }
    for (path, value) in [
        (
            "/operations/log/text/redirect_hosts",
            json!([
                "a.example",
                "b.example",
                "c.example",
                "d.example",
                "e.example"
            ]),
        ),
        ("/operations/log/text/redirect_hosts", json!([])),
        ("/operations/log/text/redirect_hosts", json!(["*"])),
        ("/operations/log/text/redirect_hosts", json!(["*.com"])),
        ("/operations/log/text/redirect_hosts", json!(["127.0.0.1"])),
        (
            "/operations/log/text/redirect_hosts",
            json!(["https://logs.fixture.example"]),
        ),
        (
            "/operations/log/text/redirect_hosts",
            json!(["logs.fixture.example:443"]),
        ),
        ("/operations/log/text/tail_bytes", json!(0)),
        ("/operations/log/text/tail_bytes", json!(65_537)),
    ] {
        let mut changed = manifest.clone();
        *changed["plugins"][index].pointer_mut(path).unwrap() = value;
        let parsed = manifest::parse(&changed.to_string()).unwrap();
        assert!(parsed.plugins[index].check().is_err(), "{path}");
    }
    // The manifest cannot change `text`: the approval pins its operation text too.
    manifest["plugins"][index]["operations"]["log"]["text"]["tail_bytes"] = json!(2048);
    let approvals = policy::parse(FIXTURE_APPROVAL).unwrap();
    let bad = Registry::new(manifest::parse(&manifest.to_string()).unwrap(), &approvals);
    assert!(bad.get("http_fixture").is_err());
    for edit in [
        json!({"plugins": {"http_fixture": {"text": {}}}}),
        json!({"plugins": {"http_fixture": {"text": {"log": {"redirect_hosts": ["logs.fixture.example"], "tail_bytes": 2048}}}}}),
        json!({"plugins": {"http_fixture": {"text": {"log": {"redirect_hosts": ["other.example"], "tail_bytes": 1024}}}}}),
    ] {
        let mut approval: Value = serde_json::from_str(FIXTURE_APPROVAL).unwrap();
        for (key, value) in edit["plugins"]["http_fixture"].as_object().unwrap() {
            approval["plugins"]["http_fixture"][key] = value.clone();
        }
        let registry = registry(&approval.to_string());
        assert!(registry.get("http_fixture").is_err(), "{edit}");
    }
}

#[tokio::test]
async fn text_reads_follow_one_redirect_and_return_bounded_tails() {
    let (service, url, server) = serve().await;
    let store = configured();
    let b = broker(&store, &url);
    let state = consent(&b, false).await;
    oauth::finish(&b, "http_fixture", "session-a", &state, "good-code", PUBLIC)
        .await
        .unwrap();
    let log = |project: &'static str| {
        let b = &b;
        async move {
            b.read_operation(&read(), "log", json!({"project": project}))
                .await
        }
    };
    assert_eq!(
        log("p1").await.unwrap(),
        json!({"text": "tail body", "truncated": false, "bytes": 9})
    );
    assert!(
        service
            .log
            .lock()
            .unwrap()
            .contains(&"GET /objects/tail?sig=hidden".into())
    );
    assert_eq!(
        log("cdn").await.unwrap(),
        json!({"text": "tail body", "truncated": false, "bytes": 9})
    );
    assert_eq!(
        log("direct").await.unwrap(),
        json!({"text": "direct log", "truncated": false, "bytes": 10})
    );
    assert_eq!(
        log("partial").await.unwrap(),
        json!({"text": "partial tail", "truncated": true, "bytes": 12})
    );
    assert_eq!(
        log("large").await.unwrap(),
        json!({"text": "z".repeat(1024), "truncated": true, "bytes": 200 * 1024})
    );
    assert_eq!(
        log("small").await.unwrap(),
        json!({"text": "q".repeat(1024), "truncated": false, "bytes": 1024})
    );
    assert_eq!(
        log("control").await.unwrap(),
        json!({"text": "ok[31m\u{fffd}\u{fffd}\nline2\tend", "truncated": false, "bytes": 21})
    );
    assert!(
        log("huge")
            .await
            .unwrap_err()
            .to_string()
            .contains("provider body too large")
    );
    assert!(log("forbidden").await.is_err());
    assert_eq!(*service.tail_hits.lock().unwrap(), 1);

    let (capture, _guard) = crate::telemetry::capture::Capture::start();
    for project in ["unlisted", "insecure", "ip", "port", "userinfo", "again"] {
        let error = log(project).await.unwrap_err();
        assert_eq!(error.to_string(), "unauthorized redirect", "{project}");
        assert!(!format!("{error:?}").contains("PLANTED"));
    }
    assert!(!format!("{:?}", capture.events()).contains("PLANTED"));
    server.abort();
}

#[test]
fn shared_connection_graphql_documents_and_shapes_are_pinned() {
    let manifest: Value = serde_json::from_str(MANIFEST).unwrap();
    let index = manifest["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .position(|p| p["plugin"] == "app_fixture")
        .unwrap();
    let check = |changed: &Value| {
        manifest::parse(&changed.to_string())
            .unwrap()
            .plugins
            .iter()
            .find(|p| p.plugin == "app_fixture")
            .unwrap()
            .check()
    };
    assert!(check(&manifest).is_ok());
    let mut hosted = manifest.clone();
    let op = &mut hosted["plugins"][index]["operations"]["graph"];
    op["graphql"] = Value::Null;
    op["mcp"] = json!("auto");
    op["mcp_tool"] = json!("lookup");
    assert!(check(&hosted).is_ok());
    hosted["plugins"][index]["operations"]["graph"]["access"] = json!("write");
    assert!(check(&hosted).is_err());
    // Mutation, POST without a document, write, prerequisite and discovery.
    for edit in [
        json!({"operations": {"graph": {"access": "write", "method": "POST", "origin": "https://api.fixture.example", "route": "/graphql", "body": true, "graphql": "mutation M { add { ok } }", "steps": {}, "success_field": null, "lookup": null, "query": [], "max_bytes": 262144, "timeout_ms": 12000}}}),
        json!({"operations": {"graph": {"access": "read", "method": "POST", "origin": "https://api.fixture.example", "route": "/graphql", "body": true, "graphql": null, "steps": {}, "success_field": null, "lookup": null, "query": [], "max_bytes": 262144, "timeout_ms": 12000}}}),
    ] {
        let mut changed = manifest.clone();
        changed["plugins"][index]["operations"]["graph"] = edit["operations"]["graph"].clone();
        assert!(check(&changed).is_err(), "{edit}");
    }
    for path in ["/connection/prerequisites", "/connection/discovery"] {
        let mut changed = manifest.clone();
        *changed["plugins"][index].pointer_mut(path).unwrap() = if path.ends_with("prerequisites") {
            json!(["members", "graph"])
        } else {
            json!("graph")
        };
        assert!(check(&changed).is_err(), "{path}");
    }
    // The approved document is pinned; changing it requires approval again.
    let mut changed = manifest.clone();
    changed["plugins"][index]["operations"]["graph"]["graphql"] =
        json!("query Shared($owner: String!) { items(owner: $owner) { id } }");
    let approvals = policy::parse(FIXTURE_APPROVAL).unwrap();
    let bad = Registry::new(manifest::parse(&changed.to_string()).unwrap(), &approvals);
    assert!(bad.get("app_fixture").is_err());
    let mut approval: Value = serde_json::from_str(FIXTURE_APPROVAL).unwrap();
    approval["plugins"]["app_fixture"]["graphql"]["graph"] = json!("query Shared { items { id } }");
    let bad = Registry::new(
        manifest::parse(&manifest.to_string()).unwrap(),
        &policy::parse(&approval.to_string()).unwrap(),
    );
    assert!(bad.get("app_fixture").is_err());
}

#[tokio::test]
async fn shared_connection_graphql_posts_the_approved_document_and_variables() {
    let (service, url, server) = serve().await;
    let key = app_fixture_key(&service).await;
    let b = broker(&Memory::default(), &url);
    let resource = json!({"owner": "acme"});
    let graph = |args: Value| {
        let b = &b;
        let key = key.clone();
        let resource = resource.clone();
        async move {
            b.connected_read("app_fixture", "graph", args, &resource, &key)
                .await
        }
    };
    let ok = graph(json!({})).await.unwrap();
    assert_eq!(ok.data["data"]["items"][0]["id"], "g1");
    assert!(!ok.data.to_string().contains("omit"));
    assert!(
        service
            .log
            .lock()
            .unwrap()
            .contains(&"POST /graphql".into())
    );
    assert_eq!(
        service.exchanges.lock().unwrap().last().unwrap(),
        &json!({"permissions": {"contents": "read"}})
    );
    assert_eq!(
        graph(json!({"term": "ok"})).await.unwrap().data["data"]["items"][0]["term"],
        "ok"
    );

    let before = service.log.lock().unwrap().len();
    let exchanges = service.exchanges.lock().unwrap().len();
    for (args, message) in [
        (json!({"variables": {}}), "changed resource"),
        (json!({"variables": {"owner": "other"}}), "changed resource"),
        (json!({"term": "BAD!"}), "invalid variable"),
        (
            json!({"variables": {"owner": "acme", "other": "ok"}}),
            "invalid variable",
        ),
    ] {
        let error = graph(args).await.err().unwrap();
        assert_eq!(error.to_string(), message);
    }
    assert_eq!(service.log.lock().unwrap().len(), before);
    assert_eq!(service.exchanges.lock().unwrap().len(), exchanges);
    for term in ["errors", "partial"] {
        let error = graph(json!({"term": term})).await.err().unwrap();
        assert_eq!(error.to_string(), "GraphQL request rejected");
        assert!(!error.to_string().contains("private"));
    }
    server.abort();
}

fn direct(b: &Broker, plugin: &str, operation: &str, params: Value) -> Planned {
    let declaration = b.registry.get(plugin).unwrap();
    let op = &declaration.operations[operation];
    let step =
        json!({"call": {"operation": operation, "params": params, "query": {}, "body": null}});
    let source = crate::plugins::Bundle {
        id: "test",
        source: "",
    };
    Broker::validate(
        &Value::Null,
        declaration,
        operation,
        op,
        step,
        json!({}),
        source,
    )
    .unwrap()
}

#[tokio::test]
async fn api_keys_fill_several_headers() {
    let (service, url, server) = serve().await;
    let store = Memory::default();
    let b = broker(&store, &url);
    let planned = direct(&b, "key_fixture", "metrics", json!({}));
    let declaration = b.registry.get("key_fixture").unwrap();
    assert!(
        credential::headers(
            &b,
            declaration,
            SHARED,
            Access::Read,
            &Url::parse("https://api.fixture.example/").unwrap()
        )
        .await
        .is_err()
    );
    store.set_fields(
        "key_fixture",
        SHARED,
        &[("api_key", b"key-a"), ("app_key", b"key-b")],
    );
    let headers = credential::headers(
        &b,
        declaration,
        SHARED,
        Access::Read,
        &Url::parse("https://api.fixture.example/").unwrap(),
    )
    .await
    .unwrap();
    let names: Vec<_> = headers.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["X-Api-Key", "X-Application-Key"]);
    assert_eq!(
        b.read(&planned, &headers).await.unwrap().0,
        json!({"series": []})
    );
    assert_eq!(service.log.lock().unwrap().as_slice(), ["GET /v1/metrics"]);
    server.abort();
}

#[tokio::test]
async fn private_keys_sign_on_the_host_and_exchange_for_installation_tokens() {
    use rsa::{
        RsaPrivateKey,
        pkcs1::{EncodeRsaPrivateKey, EncodeRsaPublicKey, LineEnding},
    };
    let (service, url, server) = serve().await;
    let key = RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048).unwrap();
    let pem = key.to_pkcs1_pem(LineEnding::LF).unwrap();
    let public = key.to_public_key().to_pkcs1_pem(LineEnding::LF).unwrap();
    *service.public_key.lock().unwrap() =
        Some(jsonwebtoken::DecodingKey::from_rsa_pem(public.as_bytes()).unwrap());
    let store = Memory::default();
    store.set_fields(
        "app_fixture",
        SHARED,
        &[
            ("issuer", b"123"),
            ("private_key", pem.as_bytes()),
            ("installation", b"42"),
        ],
    );
    let b = broker(&store, &url);
    let declaration = b.registry.get("app_fixture").unwrap();
    let headers = credential::headers(
        &b,
        declaration,
        SHARED,
        Access::Read,
        &Url::parse("https://api.fixture.example/").unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(headers[0].1.as_str(), "Bearer installation-token");
    let planned = direct(
        &b,
        "app_fixture",
        "repo",
        json!({"owner": "acme", "repo": "hoot"}),
    );
    assert_eq!(
        b.read(&planned, &headers).await.unwrap().0,
        json!({"name": "hoot"})
    );
    assert_eq!(
        service.log.lock().unwrap().as_slice(),
        [
            "POST /app/installations/42/access_tokens",
            "GET /repos/acme/hoot"
        ]
    );
    // An installation value cannot steer the exchange to another route.
    store.set_fields(
        "app_fixture",
        SHARED,
        &[
            ("issuer", b"123"),
            ("private_key", pem.as_bytes()),
            ("installation", b".."),
        ],
    );
    assert!(
        credential::headers(
            &b,
            declaration,
            SHARED,
            Access::Read,
            &Url::parse("https://api.fixture.example/").unwrap()
        )
        .await
        .is_err()
    );
    server.abort();
}

async fn app_fixture_key(service: &Arc<Service>) -> String {
    use rsa::{
        RsaPrivateKey,
        pkcs1::{EncodeRsaPrivateKey, EncodeRsaPublicKey, LineEnding},
    };
    let key = RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048).unwrap();
    let pem = key.to_pkcs1_pem(LineEnding::LF).unwrap();
    let public = key.to_public_key().to_pkcs1_pem(LineEnding::LF).unwrap();
    *service.public_key.lock().unwrap() =
        Some(jsonwebtoken::DecodingKey::from_rsa_pem(public.as_bytes()).unwrap());
    format!("app:123:42:{}", pem.as_str())
}

#[tokio::test]
async fn token_exchanges_merge_operation_extras_and_share_prerequisite_tokens() {
    let (service, url, server) = serve().await;
    let key = app_fixture_key(&service).await;
    let b = broker(&Memory::default(), &url);
    let resource = json!({"owner": "acme"});
    let repo = b
        .connected_read(
            "app_fixture",
            "repo",
            json!({"repo": "hoot"}),
            &resource,
            &key,
        )
        .await
        .unwrap();
    assert_eq!(repo.data, json!({"name": "hoot"}));
    assert_eq!(
        service.log.lock().unwrap().as_slice(),
        [
            "POST /app/installations/42/access_tokens",
            "GET /members/acme",
            "GET /repos/acme/hoot"
        ]
    );
    assert_eq!(
        service.exchanges.lock().unwrap().as_slice(),
        [json!({"permissions": {"contents": "read", "actions": "read"}})]
    );
    service.log.lock().unwrap().clear();
    let plain = b
        .connected_read("app_fixture", "plain", json!({}), &resource, &key)
        .await
        .unwrap();
    assert_eq!(plain.data, json!({"ok": true}));
    assert_eq!(
        service.log.lock().unwrap().as_slice(),
        [
            "POST /app/installations/42/access_tokens",
            "GET /plain/acme"
        ]
    );
    assert_eq!(
        service.exchanges.lock().unwrap().as_slice(),
        [
            json!({"permissions": {"contents": "read", "actions": "read"}}),
            json!({"permissions": {"contents": "read"}})
        ]
    );
    let extra = b
        .connected_read("app_fixture", "extra", json!({}), &resource, &key)
        .await
        .unwrap();
    assert_eq!(extra.data, json!({"ok": true}));
    assert_eq!(
        service.exchanges.lock().unwrap().last().unwrap(),
        &json!({"permissions": {"contents": "read", "deployments": "read"}})
    );
    // Discovery uses the signed key directly and requests no exchange.
    service.log.lock().unwrap().clear();
    let discovery = b
        .connected_read(
            "app_fixture",
            "setup",
            json!({}),
            &resource,
            "Bearer discovery-jwt",
        )
        .await
        .unwrap();
    assert_eq!(discovery.data, json!({"id": "42"}));
    assert_eq!(service.exchanges.lock().unwrap().len(), 3);
    assert_eq!(
        service.log.lock().unwrap().as_slice(),
        ["GET /app/installations"]
    );
    server.abort();
}

#[tokio::test]
async fn rejected_widened_exchange_fails_only_that_call() {
    let (service, url, server) = serve().await;
    let key = app_fixture_key(&service).await;
    let b = broker(&Memory::default(), &url);
    let resource = json!({"owner": "acme"});
    *service.reject_extra.lock().unwrap() = true;
    let rejected = match b
        .connected_read(
            "app_fixture",
            "repo",
            json!({"repo": "hoot"}),
            &resource,
            &key,
        )
        .await
    {
        Err(error) => error,
        Ok(_) => panic!("expected rejected exchange"),
    };
    assert_eq!(
        rejected.downcast_ref::<ReadFailure>(),
        Some(&ReadFailure::Denied)
    );
    assert_eq!(
        service.exchanges.lock().unwrap().as_slice(),
        [json!({"permissions": {"contents": "read", "actions": "read"}})]
    );
    service.log.lock().unwrap().clear();
    let plain = b
        .connected_read("app_fixture", "plain", json!({}), &resource, &key)
        .await
        .unwrap();
    assert_eq!(plain.data, json!({"ok": true}));
    assert_eq!(
        service.exchanges.lock().unwrap().last().unwrap(),
        &json!({"permissions": {"contents": "read"}})
    );
    assert_eq!(
        service.log.lock().unwrap().as_slice(),
        [
            "POST /app/installations/42/access_tokens",
            "GET /plain/acme"
        ]
    );
    server.abort();
}

#[tokio::test]
async fn oauth_connections_make_no_exchange_request() {
    let (service, url, server) = serve().await;
    let b = broker(&Memory::default(), &url);
    let resource = json!({"owner": "acme"});
    let plain = b
        .connected_read(
            "app_fixture",
            "plain",
            json!({}),
            &resource,
            "Bearer oauth-token",
        )
        .await
        .unwrap();
    assert_eq!(plain.data, json!({"ok": true}));
    assert!(service.exchanges.lock().unwrap().is_empty());
    assert_eq!(service.log.lock().unwrap().as_slice(), ["GET /plain/acme"]);
    server.abort();
}

#[test]
fn exchange_extras_are_validated_and_pinned_to_approval() {
    let approvals = policy::parse(FIXTURE_APPROVAL).unwrap();
    let manifest: Value = serde_json::from_str(MANIFEST).unwrap();
    let registry = Registry::new(manifest::parse(&manifest.to_string()).unwrap(), &approvals);
    assert!(registry.rejected().is_empty(), "{:?}", registry.rejected());
    assert!(registry.get("app_fixture").is_ok());
    let path = "/plugins/2/connection/exchange_extra";
    for value in [
        json!({"missing": {"x": 1}}),
        json!({"members": {"x": 1}}),
        json!({"setup": {"x": 1}}),
        json!({"repo": "not-an-object"}),
        json!({"repo": {"permissions": {"contents": "write"}}}),
        json!({"repo": {"permissions": "read"}}),
    ] {
        let mut bad = manifest.clone();
        *bad.pointer_mut(path).unwrap() = value;
        let registry = Registry::new(manifest::parse(&bad.to_string()).unwrap(), &approvals);
        assert_eq!(registry.rejected().len(), 1, "{bad}");
        assert!(registry.get("app_fixture").is_err());
    }
    let mut approval: Value = serde_json::from_str(FIXTURE_APPROVAL).unwrap();
    *approval
        .pointer_mut("/plugins/app_fixture/connection/exchange_extra/repo")
        .unwrap() = json!({"permissions": {"deployments": "read"}});
    let altered = policy::parse(&approval.to_string()).unwrap();
    let registry = Registry::new(manifest::parse(&manifest.to_string()).unwrap(), &altered);
    assert_eq!(registry.rejected().len(), 1);
    assert!(registry.get("app_fixture").is_err());
}

#[tokio::test]
async fn read_statuses_map_to_fixed_classes_and_never_echo_provider_bodies() {
    use axum::http::{HeaderName, HeaderValue};
    use std::collections::VecDeque;
    type Script = (u16, Vec<(&'static str, &'static str)>);
    let responses = Arc::new(Mutex::new(VecDeque::<Script>::new()));
    let requests = Arc::new(Mutex::new(0usize));
    let queued = responses.clone();
    let seen = requests.clone();
    let router = Router::new().fallback(any(move || {
        let queued = queued.clone();
        let seen = seen.clone();
        async move {
            *seen.lock().unwrap() += 1;
            let (code, headers) = queued
                .lock()
                .unwrap()
                .pop_front()
                .expect("scripted status response");
            let mut response = (
                StatusCode::from_u16(code).unwrap(),
                Json(json!({"message": "PLANTED"})),
            )
                .into_response();
            for (name, value) in headers {
                response.headers_mut().insert(
                    HeaderName::from_static(name),
                    HeaderValue::from_static(value),
                );
            }
            response
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let b = broker(&Memory::default(), &url);
    let resource = json!({"owner": "acme"});
    let (capture, _guard) = crate::telemetry::capture::Capture::start();
    let cases: [Script; 10] = [
        (403, vec![]),
        (401, vec![]),
        (404, vec![]),
        (410, vec![]),
        (403, vec![("retry-after", "30")]),
        (403, vec![("x-fixture-remaining", "0")]),
        (403, vec![("x-fixture-remaining", "12")]),
        (422, vec![]),
        (429, vec![]),
        (500, vec![]),
    ];
    let expected = [
        (ReadFailure::Denied, 1),
        (ReadFailure::Denied, 1),
        (ReadFailure::NotFound, 1),
        (ReadFailure::NotFound, 1),
        (ReadFailure::RateLimited, 1),
        (ReadFailure::RateLimited, 1),
        (ReadFailure::Denied, 1),
        (ReadFailure::ProviderFailed, 1),
        (ReadFailure::RateLimited, 3),
        (ReadFailure::ProviderFailed, 3),
    ];
    for ((code, headers), (reason, attempts)) in cases.into_iter().zip(expected) {
        {
            let mut queue = responses.lock().unwrap();
            for _ in 0..attempts {
                queue.push_back((code, headers.clone()));
            }
            queue.push_back((200, vec![]));
        }
        let before = *requests.lock().unwrap();
        let error = match b
            .connected_read(
                "app_fixture",
                "plain",
                json!({}),
                &resource,
                "Bearer oauth-token",
            )
            .await
        {
            Err(error) => error,
            Ok(_) => panic!("expected classified failure for {code}"),
        };
        assert_eq!(error.downcast_ref::<ReadFailure>(), Some(&reason), "{code}");
        assert_eq!(error.to_string(), reason.reason());
        assert!(!error.to_string().contains("PLANTED"));
        assert_eq!(*requests.lock().unwrap() - before, attempts, "{code}");
        let next = b
            .connected_read(
                "app_fixture",
                "plain",
                json!({}),
                &resource,
                "Bearer oauth-token",
            )
            .await
            .unwrap();
        assert_eq!(next.data, json!({"ok": true}), "{code}");
        assert_eq!(*requests.lock().unwrap() - before, attempts + 1, "{code}");
    }
    capture.assert_safe(&["PLANTED"]);
    server.abort();
}

#[test]
fn production_approvals_pin_existing_oauth_destinations() {
    let linear = &approvals().get("linear").unwrap().oauth["linear"];
    assert_eq!(linear.token_url, "https://api.linear.app/oauth/token");
    let github = &approvals().get("github").unwrap().oauth["github_oauth"];
    assert_eq!(
        github.authorization_url,
        "https://github.com/login/oauth/authorize"
    );
}

#[test]
fn principals_come_only_from_the_verified_channel_grant() {
    use principal::Mode;
    let grants = [
        grant("http_fixture", "team-a", Access::Read, true),
        grant("http_fixture", "team-b", Access::Write, false),
        grant("key_fixture", "ops", Access::Read, true),
    ];
    let p = Principal::resolve(Mode::Channel, "C1", &grants, "http_fixture", Access::Read).unwrap();
    assert_eq!(
        (p.plugin(), p.connection(), p.access(), p.channel()),
        ("http_fixture", "team-a", Access::Read, "C1")
    );
    // Unapproved grants, the other access class, other plugins, unverified
    // channels and personal mode (PAS-3960) all fail closed.
    for (mode, channel, plugin, access) in [
        (Mode::Channel, "C1", "http_fixture", Access::Write),
        (Mode::Channel, "C1", "app_fixture", Access::Read),
        (Mode::Channel, "", "http_fixture", Access::Read),
        (Mode::Channel, "U123", "http_fixture", Access::Read),
        (Mode::Channel, "c1", "http_fixture", Access::Read),
        (Mode::Personal, "C1", "http_fixture", Access::Read),
    ] {
        assert!(Principal::resolve(mode, channel, &grants, plugin, access).is_err());
    }
    let odd = [grant("http_fixture", "../shared", Access::Read, true)];
    assert!(Principal::resolve(Mode::Channel, "C1", &odd, "http_fixture", Access::Read).is_err());
}

#[tokio::test]
async fn the_principal_alone_selects_the_credential() {
    let (service, url, server) = serve().await;
    let store = configured();
    let b = broker(&store, &url);
    let state = consent(&b, true).await;
    oauth::finish(&b, "http_fixture", "session-a", &state, "good-code", PUBLIC)
        .await
        .unwrap();
    // Arguments naming another connection or principal change nothing: the
    // request still runs as the channel's own principal.
    let smuggled = json!({"project": "p1", "connection": "other", "principal": "U1"});
    assert_eq!(
        b.read_operation(&read(), "items", smuggled).await.unwrap(),
        json!({"items": [{"id": "a1"}]})
    );
    assert!(
        store
            .grant("http_fixture", "other")
            .await
            .unwrap()
            .is_none()
    );
    let before = service.log.lock().unwrap().len();

    // The shared grant exists, but a channel granted another connection
    // gets no credential from it.
    let grants = [grant("http_fixture", "team-b", Access::Read, true)];
    let other = Principal::resolve(
        principal::Mode::Channel,
        "C2",
        &grants,
        "http_fixture",
        Access::Read,
    )
    .unwrap();
    let args = json!({"project": "p1"});
    assert!(
        b.read_operation(&other, "items", args.clone())
            .await
            .is_err()
    );

    // A principal for another plugin or access class covers no request.
    let planned = b.plan("http_fixture", "items", args.clone()).await.unwrap();
    let key = Principal::shared("key_fixture", Access::Read);
    assert!(b.execute(planned, &key, None).await.is_err());
    let planned = b
        .plan(
            "http_fixture",
            "create",
            json!({"project": "p1", "title": "Ship"}),
        )
        .await
        .unwrap();
    let c = Confirmation::approved("r9", planned.digest());
    assert!(b.execute(planned, &read(), Some(&c)).await.is_err());
    assert_eq!(service.log.lock().unwrap().len(), before);
    assert_eq!(*service.creates.lock().unwrap(), 0);

    // The channel's own principal reads normally.
    b.read_operation(&read(), "items", args).await.unwrap();
    server.abort();
}

#[tokio::test]
async fn regional_reads_are_bound_to_one_exact_granted_site() -> Result<()> {
    let registry = Registry::bundled();
    let make = |resource: Value| {
        Broker::new(Registry::bundled(), Arc::new(Memory::default()), client()).scoped(&resource)
    };
    for site in [
        "datadoghq.com",
        "datadoghq.eu",
        "us3.datadoghq.com",
        "us5.datadoghq.com",
        "ap1.datadoghq.com",
        "ap2.datadoghq.com",
    ] {
        let resource = json!({"site":site});
        let b = make(resource.clone());
        for (operation, path) in [
            ("logs", "/api/v2/logs/events/search"),
            ("traces", "/api/v2/spans/events/search"),
        ] {
            let plan = b
                .plan(
                    "datadog",
                    operation,
                    json!({"minutes":1440,"query":"timeout","service":"api","environment":"prod"}),
                )
                .await?;
            assert_eq!(plan.url.as_str(), format!("https://api.{site}{path}"));
            assert_eq!(plan.method, Method::POST);
            assert_eq!(plan.access, Access::Read);
            assert_eq!(plan.max_bytes, 256 * 1024);
            assert_eq!(
                plan.body.as_ref().unwrap()["filter"],
                json!({"query":"service:api env:prod \"timeout\"","from":"now-1440m","to":"now"})
            );
            assert!(plan.covers(&resource));
            assert!(registry.citation(&plan.source_link()).is_some());
        }
        let history=b.plan("datadog","history",json!({
           "start":"2025-12-10T05:00:00-05:00","end":"2025-12-10T10:15:00Z","monitor_id":"81","service":"checkout","environment":"prod"
        })).await?;
        assert_eq!(
            history.url.as_str(),
            format!("https://api.{site}/api/v2/events/search")
        );
        assert_eq!(history.access, Access::Read);
        assert!(history.covers(&resource));
        assert!(registry.citation(&history.source_link()).is_some());
        let filter = &history.body.as_ref().unwrap()["filter"];
        assert_eq!(filter["from"], "1765360800000");
        assert_eq!(filter["to"], "1765361699999");
        let plan = b
            .plan(
                "datadog",
                "metrics",
                json!({"minutes":30,"metric":"system.cpu.user","aggregation":"avg","now":0}),
            )
            .await?;
        let query: BTreeMap<_, _> = plan.url.query_pairs().collect();
        assert_eq!(query["query"], "avg:system.cpu.user{*}");
        assert_eq!(
            query["to"].parse::<i64>()? - query["from"].parse::<i64>()?,
            1800
        );
        assert_ne!(query["to"], "0");
    }
    for invalid in [
        json!({}),
        json!({"site":"datadoghq.com.evil"}),
        json!({"site":"datadoghq.com","service":"api"}),
    ] {
        assert!(
            make(invalid)
                .plan("datadog", "alerts", json!({}))
                .await
                .is_err()
        );
    }
    for key in ["missing", "a:b:c", ":app", "api:", "api:app\n"] {
        let b = make(json!({"site":"datadoghq.eu"}));
        if let Ok(b) = b.paired("datadog", key) {
            assert!(
                credential::headers(
                    &b,
                    registry.get("datadog")?,
                    SHARED,
                    Access::Read,
                    &Url::parse("https://api.fixture.example/").unwrap()
                )
                .await
                .is_err()
            );
        }
    }
    Ok(())
}

#[test]
fn approval_rejects_retargeting_a_read_only_post() {
    let mut manifest =
        manifest::parse(include_str!(concat!(env!("OUT_DIR"), "/access.json"))).unwrap();
    let plugin = manifest
        .plugins
        .iter_mut()
        .find(|p| p.plugin == "datadog")
        .unwrap();
    plugin.operations.get_mut("logs").unwrap().route = "/api/v2/logs/delete".into();
    assert!(Registry::new(manifest, approvals()).get("datadog").is_err());
}

mod egress;
mod stateless;
