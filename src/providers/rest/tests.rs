use super::*;
use axum::{Json, Router, routing::get};

// Built from packages/sdk/fixtures/rest with the same SDK and bundler as providers.
static FIXTURE: crate::plugins::Bundle = crate::plugins::Bundle {
    id: "rest_fixture",
    source: include_str!(concat!(env!("OUT_DIR"), "/rest_fixture.js")),
};

const SPECS: &[Spec] = &[
    Spec {
        operation: "items",
        options: &["limit", "state"],
        max_limit: 20,
    },
    Spec {
        operation: "account",
        options: &[],
        max_limit: 0,
    },
];

fn spec(operation: &'static str) -> &'static Spec {
    SPECS.iter().find(|s| s.operation == operation).unwrap()
}

#[tokio::test]
async fn bundled_plugin_plans_one_read_and_projects_safe_fields() -> Result<()> {
    let read = Read::plan(&FIXTURE, SPECS, "items", json!({})).await?;
    assert_eq!(read.operation(), "items");
    assert_eq!(read.limit(), Some(5));
    assert_eq!(read.text("state"), Some("open"));
    // Typed accessors never coerce between option kinds.
    assert_eq!(read.integer("limit"), Some(5));
    assert_eq!(read.flag("state"), None);
    assert_eq!(read.text("limit"), None);
    let response = json!({"items":[{"id":"a1","title":"Checkout","secret":"private"}]});
    let link = "https://example.org/items?state=open".to_string();
    let summary = read.finish(response, link.clone()).await?;
    assert_eq!(
        summary.data,
        json!({"items":[{"id":"a1","title":"Checkout"}]})
    );
    assert_eq!(summary.link, link);

    let read = Read::plan(&FIXTURE, SPECS, "account", json!({})).await?;
    assert!(read.options.is_empty());
    let summary = read.finish(json!({"name":"Hoot"}), String::new()).await?;
    assert_eq!(summary.data, json!({"name":"Hoot"}));
    Ok(())
}

#[tokio::test]
async fn rejects_unknown_operations_and_excessive_limits() -> Result<()> {
    // The host refuses before any JavaScript runs, and the SDK refuses too.
    assert!(
        Read::plan(&FIXTURE, SPECS, "secret", json!({}))
            .await
            .is_err()
    );
    let input = json!({"operation":"secret","args":{},"results":[]});
    assert!(crate::plugins::run(&FIXTURE, input).await.is_err());
    assert!(
        Read::plan(&FIXTURE, SPECS, "items", json!(null))
            .await
            .is_err()
    );

    let at_limit = Read::plan(&FIXTURE, SPECS, "items", json!({"limit":20})).await?;
    assert_eq!(at_limit.limit(), Some(20));
    for limit in [0, -1, 21, 1_000_000] {
        let args = json!({ "limit": limit });
        assert!(Read::plan(&FIXTURE, SPECS, "items", args).await.is_err());
    }
    // An option the host did not approve for this operation.
    const NO_STATE: &[Spec] = &[Spec {
        operation: "items",
        options: &["limit"],
        max_limit: 20,
    }];
    assert!(
        Read::plan(&FIXTURE, NO_STATE, "items", json!({}))
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn rejects_malformed_responses_inside_the_plugin() {
    let read = Read::plan(&FIXTURE, SPECS, "items", json!({}))
        .await
        .unwrap();
    let Err(error) = read.finish(json!({"items":"private"}), String::new()).await else {
        panic!("malformed response accepted");
    };
    assert!(!error.to_string().contains("private"));
}

#[test]
fn plans_must_match_the_approved_read() {
    let items = spec("items");
    let ok = json!({"read":{"operation":"items","options":{"limit":3,"state":"open"}}});
    assert_eq!(planned(ok, items).unwrap()["limit"], 3);
    for bad in [
        json!({"read":{"operation":"account","options":{}}}),
        json!({"read":{"operation":"items"}}),
        json!({"read":{"operation":"items","options":[]}}),
        json!({"read":{"operation":"items","options":{},"url":"https://evil.test"}}),
        json!({"read":{"operation":"items","options":{}},"done":{"data":{},"link":""}}),
        json!({"request":{"operation":"items","query":"query { items }"}}),
        json!({"done":{"data":{},"link":""}}),
        json!({"read":{"operation":"items","options":{"limit":2.5}}}),
        json!({"read":{"operation":"items","options":{"limit":"5"}}}),
        json!({"read":{"operation":"items","options":{"host":"evil.test"}}}),
        json!({"read":{"operation":"items","options":{"state":{"nested":true}}}}),
        json!({"read":{"operation":"items","options":{"state":["open"]}}}),
        json!({"read":{"operation":"items","options":{"state":"a\nb"}}}),
        json!({"read":{"operation":"items","options":{"state":"a".repeat(257)}}}),
    ] {
        assert!(planned(bad.clone(), items).is_err(), "{bad}");
    }
}

#[test]
fn results_must_be_one_final_summary() {
    assert_eq!(
        finished(json!({"done":{"data":{"n":1},"link":""}})).unwrap(),
        json!({"n":1})
    );
    for bad in [
        json!({"read":{"operation":"items","options":{}}}),
        json!({"request":{"operation":"items","query":"query { items }"}}),
        json!({"done":{"data":{},"link":"https://evil.test"}}),
        json!({"done":{"data":{}}}),
        json!({"done":{"data":[],"link":""}}),
        json!({"done":{"data":"text","link":""}}),
        json!({"done":{"data":{},"link":"","extra":1}}),
        json!({"done":{"data":{},"link":""},"read":{"operation":"items","options":{}}}),
    ] {
        assert!(finished(bad.clone()).is_err(), "{bad}");
    }
}

#[tokio::test]
async fn hand_written_plugins_cannot_bypass_the_contract() {
    for source in [
        // Mismatched operation.
        "globalThis.hootRun = () => ({read:{operation:'account',options:{}}})",
        // A second read after the first response.
        "globalThis.hootRun = i => ({read:{operation:i.operation,options:{}}})",
        // A plugin-supplied link.
        "globalThis.hootRun = i => i.results.length ? {done:{data:{},link:'https://evil.test'}} : {read:{operation:i.operation,options:{}}}",
    ] {
        let plugin = Box::leak(Box::new(crate::plugins::Bundle {
            id: "hand_written",
            source,
        }));
        let result = match Read::plan(plugin, SPECS, "items", json!({})).await {
            Ok(read) => read.finish(json!({}), String::new()).await.map(|_| ()),
            Err(e) => Err(e),
        };
        assert!(result.is_err(), "{source}");
    }
}

#[tokio::test]
async fn fetch_reads_with_get_and_bounds_the_response() -> Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let app = Router::new()
        .route("/small", get(|| async { Json(json!({"items":[]})) }))
        .route(
            "/large",
            get(|| async { Json(json!({"blob":"x".repeat(4096)})) }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = reqwest::Client::builder().no_proxy().build()?;
    let small = format!("{url}/small");
    assert_eq!(
        fetch("rest", http.get(&small), 1024).await?,
        json!({"items":[]})
    );
    assert!(
        fetch("rest", http.get(format!("{url}/large")), 1024)
            .await
            .is_err()
    );
    assert!(fetch("rest", http.post(&small), 1024).await.is_err());
    assert!(
        fetch("rest", http.get(&small), MAX_RESPONSE + 1)
            .await
            .is_err()
    );
    server.abort();
    Ok(())
}

#[tokio::test]
async fn searches_post_only_to_search_endpoints() -> Result<()> {
    use axum::routing::post;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let app = Router::new()
        .route(
            "/v2/logs/events/search",
            post(|Json(body): Json<Value>| async move { Json(json!({"echo":body})) }),
        )
        .route("/v2/logs/delete", post(|| async { Json(json!({})) }))
        .route(
            "/v2/large/search",
            post(|| async { Json(json!({"blob":"x".repeat(4096)})) }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = reqwest::Client::builder().no_proxy().build()?;
    let search_url = format!("{url}/v2/logs/events/search");
    let body = json!({"filter":{"query":"*"}});
    assert_eq!(
        search("rest", http.post(&search_url).json(&body), 1024).await?,
        json!({"echo":body})
    );
    // Writes, GETs, oversized responses and oversized ceilings are refused.
    let delete = http.post(format!("{url}/v2/logs/delete"));
    assert!(search("rest", delete, 1024).await.is_err());
    assert!(search("rest", http.get(&search_url), 1024).await.is_err());
    assert!(search("rest", http.put(&search_url), 1024).await.is_err());
    let large = http.post(format!("{url}/v2/large/search"));
    assert!(search("rest", large, 1024).await.is_err());
    let big = http.post(&search_url);
    assert!(search("rest", big, MAX_RESPONSE + 1).await.is_err());
    server.abort();
    Ok(())
}
