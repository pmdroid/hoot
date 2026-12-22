//! Each outbound path of the broker stops, before sending anything, when its
//! approved destination does not resolve to public addresses. These brokers
//! use the real egress client and no rewrite. DNS answers are scripted.
use super::*;
use crate::egress::{Client, Refused, fake_dns};

const API: &str = "api.fixture.example";
const AUTH: &str = "auth.fixture.example";

fn guarded(registry: Registry, store: &Memory) -> Broker {
    Broker::new(
        Arc::new(registry),
        Arc::new(store.clone()),
        Client::new().unwrap(),
    )
}

fn keys() -> Memory {
    let store = Memory::default();
    store.set_fields(
        "key_fixture",
        SHARED,
        &[("api_key", b"key-a"), ("app_key", b"key-b")],
    );
    store
}

/// The refusal is typed, says nothing about the destination, and came from
/// one lookup: the call was neither sent nor retried.
fn assert_refused(error: &anyhow::Error, host: &str) {
    assert!(error.is::<Refused>(), "{error:#}");
    assert_eq!(error.to_string(), "destination is not a public address");
    assert_eq!(fake_dns::lookups(host), 1);
}

#[tokio::test]
async fn plugin_reads_stop_when_the_destination_resolves_to_a_private_address() {
    for answer in [
        &["10.0.0.5"][..],
        &["169.254.169.254"],
        &["::ffff:127.0.0.1"],
        &["1.1.1.1", "192.168.1.9"],
    ] {
        fake_dns::answer(API, answer);
        let store = keys();
        let b = guarded(registry(FIXTURE_APPROVAL), &store);
        let planned = direct(&b, "key_fixture", "metrics", json!({}));
        let headers = credential::headers(
            &b,
            b.registry.get("key_fixture").unwrap(),
            SHARED,
            Access::Read,
            &planned.url,
        )
        .await
        .unwrap();
        let error = b.read(&planned, &headers).await.unwrap_err();
        assert_refused(&error, API);
    }
}

#[tokio::test]
async fn a_refused_destination_is_a_definite_failure_not_an_uncertain_write() {
    fake_dns::answer(API, &["10.0.0.5"]);
    for retryable in [true, false] {
        let error = Client::new()
            .unwrap()
            .post(format!("https://{API}/v1/items"))
            .send()
            .await
            .unwrap_err();
        // Without the refusal this connect error would be retried, and a
        // write would be left uncertain.
        assert!(error.is_connect());
        assert!(matches!(
            send_failure(error, retryable),
            Failure::Rejected(e) if e.is::<Refused>()
        ));
    }
}

#[tokio::test]
async fn oauth_token_requests_stop_at_private_literal_and_local_destinations() {
    let b = guarded(registry(FIXTURE_APPROVAL), &Memory::default());
    for form in [
        &[("grant_type", "authorization_code"), ("code", "c")][..],
        &[("grant_type", "refresh_token"), ("refresh_token", "r")],
    ] {
        fake_dns::answer(AUTH, &["172.16.4.4"]);
        let error = b
            .token(&format!("https://{AUTH}/oauth/token"), form, None)
            .await
            .unwrap_err();
        assert_refused(&error, AUTH);
    }
    // A literal address or a local name never reaches DNS.
    for url in [
        "https://10.0.0.8/oauth/token",
        "https://[::1]/oauth/token",
        "https://[fd00::8]:8443/oauth/token",
        "https://auth.internal/oauth/token",
        "https://localhost/oauth/token",
    ] {
        let error = b.token(url, &[], None).await.unwrap_err();
        assert!(error.is::<Refused>(), "{url}");
    }
}

#[tokio::test]
async fn installation_token_exchange_stops_at_a_private_destination() {
    let (service, _, server) = serve().await;
    let key = app_fixture_key(&service).await;
    server.abort();
    fake_dns::answer(API, &["10.1.2.3"]);
    let b = guarded(registry(FIXTURE_APPROVAL), &Memory::default());
    let error = b
        .connected_read(
            "app_fixture",
            "graph",
            json!({}),
            &json!({"owner": "acme"}),
            &key,
        )
        .await
        .err()
        .expect("refused destination");
    assert_refused(&error, API);
    assert!(service.log.lock().unwrap().is_empty());
}

fn mcp_registry() -> Registry {
    let mut manifest: Value = serde_json::from_str(MANIFEST).unwrap();
    let mut approval: Value = serde_json::from_str(FIXTURE_APPROVAL).unwrap();
    let key = manifest["plugins"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|entry| entry["plugin"] == "key_fixture")
        .unwrap();
    let operation = &mut key["operations"]["metrics"];
    operation["route"] = json!("/mcp");
    operation["method"] = json!("POST");
    operation["body"] = json!(true);
    operation["mcp"] = json!("2026-07-28");
    operation["query"] = json!([]);
    approval["plugins"]["key_fixture"]["mcp"] = json!({"metrics":"2026-07-28"});
    approval["plugins"]["key_fixture"]["routes"] = json!({"metrics":"POST /mcp"});
    Registry::new(
        manifest::parse(&manifest.to_string()).unwrap(),
        &policy::parse(&approval.to_string()).unwrap(),
    )
}

#[tokio::test]
async fn hosted_mcp_stops_before_connecting_to_a_private_destination() {
    fake_dns::answer(API, &["10.0.0.5", "1.1.1.1"]);
    let store = keys();
    let b = guarded(mcp_registry(), &store);
    let declaration = b.registry.get("key_fixture").unwrap();
    let planned = Broker::validate(
        &Value::Null,
        declaration,
        "metrics",
        &declaration.operations["metrics"],
        json!({"call": {"operation": "metrics", "params": {}, "query": {},
            "body": {"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {"_meta": {
                "io.modelcontextprotocol/protocolVersion": mcp::SDK_VERSION}}}}}),
        json!({}),
        crate::plugins::Bundle {
            id: "test",
            source: "",
        },
    )
    .unwrap();
    assert!(planned.mcp.is_some());
    let headers = credential::headers(&b, declaration, SHARED, Access::Read, &planned.url)
        .await
        .unwrap();
    let error = b.read(&planned, &headers).await.unwrap_err();
    assert_refused(&error, API);
}

#[tokio::test]
async fn mcp_skill_review_stops_at_a_private_destination() {
    use crate::broker::mcp::{
        skill_host,
        skill_review::{Installation, Review},
    };
    fake_dns::answer(API, &["192.168.0.20"]);
    let store = keys();
    let b = guarded(mcp_registry(), &store);
    let client = skill_host::Client::new(b, "key_fixture".into())
        .await
        .unwrap();
    let result = Review::negotiate(
        client,
        Installation {
            workspace: "fixture".into(),
            generation: 1,
            plugin: "key_fixture".into(),
            connection: SHARED.into(),
            revision: 1,
        },
    )
    .await;
    // The review reports every transport failure with one fixed message.
    let error = result.err().expect("refused destination");
    assert_eq!(error.to_string(), "MCP review request failed");
    assert_eq!(fake_dns::lookups(API), 1);
}

#[tokio::test]
async fn approved_graphql_documents_stop_at_a_private_destination() {
    fake_dns::answer(API, &["10.1.2.3"]);
    let b = guarded(registry(FIXTURE_APPROVAL), &Memory::default());
    let planned = Broker::validate(
        &json!({"owner": "acme"}),
        b.registry.get("app_fixture").unwrap(),
        "graph",
        &b.registry.get("app_fixture").unwrap().operations["graph"],
        json!({"call": {"operation": "graph", "params": {}, "query": {},
            "body": {"owner": "acme"}}}),
        json!({}),
        crate::plugins::Bundle {
            id: "test",
            source: "",
        },
    )
    .unwrap();
    assert!(planned.graphql);
    let error = b.read(&planned, &[]).await.unwrap_err();
    assert_refused(&error, API);
}

#[tokio::test]
async fn bundled_workflow_calls_stop_at_a_private_destination() {
    let hosts = ["api.linear.app", "mcp.linear.app"];
    for host in hosts {
        fake_dns::answer(host, &["10.1.2.3"]);
    }
    let error = graphql::invoke(
        &Client::new().unwrap(),
        "linear",
        "reader",
        "Projects",
        json!({"input": {}, "target": null}),
        Access::Read,
        None,
        None,
        None,
    )
    .await
    .err()
    .expect("refused destination");
    assert!(error.is::<Refused>(), "{error:#}");
    // One lookup of the reviewed endpoint, and no retry.
    assert_eq!(hosts.map(fake_dns::lookups).iter().sum::<usize>(), 1);
}
