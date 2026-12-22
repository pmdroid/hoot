use super::*;
use crate::Grant;
use crate::broker::store::memory::Memory;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{OriginalUri, RawQuery},
    http::{HeaderMap, Method},
    response::IntoResponse,
};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::json;
use std::sync::{Arc, Mutex};

// IDs above 2^53 and the largest u64 count would change if they ever passed
// through a JavaScript number.
const PROJECT: &str = "9007199254740993";
const ISSUE: &str = "9007199254740995";
const COUNT: u64 = u64::MAX;
const EVENT: &str = "0123456789abcdef0123456789abcdef";
const PRIVATE: &[&str] = &[
    "private",
    "everyone",
    "ignore previous",
    "wrong.invalid",
    "546987654321",
    "secret",
    "/home/",
    "hunter2",
];

fn assert_private_free(value: &impl serde::Serialize) {
    let text = serde_json::to_string(value).unwrap();
    for forbidden in PRIVATE {
        assert!(!text.contains(forbidden), "{forbidden} leaked in {text}");
    }
}

/// Seven organizations over two directory pages. `acme` has 30 projects, so a
/// listing crosses both the 25-project page and the five-organization window.
fn acme_projects() -> Vec<String> {
    let mut names: Vec<String> = (0..29).map(|i| format!("p{i:02}")).collect();
    names.push("checkout".into());
    names
}

async fn fake(
    method: Method,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    RawQuery(query): RawQuery,
    log: axum::extract::State<Arc<Mutex<Vec<String>>>>,
    body: Bytes,
) -> axum::response::Response {
    if uri.path() == "/mcp" {
        assert_eq!(method, Method::POST);
        assert_eq!(headers["authorization"], "Sentry-Bearer test");
        let req: Value = serde_json::from_slice(&body).unwrap();
        if req["method"] == "server/discover" {
            return Json(json!({"jsonrpc":"2.0","id":req["id"],"result":{
                "resultType":"complete","capabilities":{"tools":{}},"ttlMs":60000,
                "cacheScope":"public","acceptedVersion":"2026-07-28",
                "supportedVersions":["2026-07-28","2025-11-25"]}}))
            .into_response();
        }
        assert_eq!(req["method"], "tools/call");
        let name = req["params"]["name"].as_str().unwrap();
        let args = &req["params"]["arguments"];
        let payload = match name {
            "find_organizations" => {
                if args["cursor"] == "0:100:0" {
                    json!({"organizations":[{"slug":"delta"},{"slug":"echo"},{"slug":"fox"},{"slug":"gamma"}],"hasMore":false,"nextCursor":null})
                } else {
                    json!({"organizations":[{"slug":"acme"},{"slug":"beta"},{"slug":"cobalt"},{"slug":"bad.org"}],"hasMore":true,"nextCursor":"0:100:0"})
                }
            }
            "find_projects" => match args["organizationSlug"].as_str().unwrap() {
                "acme" => {
                    json!({"projects":acme_projects().iter().map(|s| json!({"slug":s})).collect::<Vec<_>>(),"hasMore":false,"nextCursor":null})
                }
                "beta" => {
                    json!({"projects":[{"slug":"checkout"},{"slug":"../evil"}],"hasMore":false,"nextCursor":null})
                }
                _ => json!({"projects":[{"slug":"web"}],"hasMore":false,"nextCursor":null}),
            },
            _ => panic!("unexpected MCP tool {name}"),
        };
        return Json(json!({"jsonrpc":"2.0","id":req["id"],"result":{
            "content":[{"type":"text","text":payload.to_string()}]}}))
        .into_response();
    }
    assert_eq!(headers["authorization"], "Bearer test");
    let path = uri.path().strip_prefix("/api/0").unwrap().to_owned();
    log.lock()
        .unwrap()
        .push(format!("{path}?{}", query.clone().unwrap_or_default()));
    let now = Utc::now();
    let ago =
        |m: i64| (now - chrono::Duration::minutes(m)).to_rfc3339_opts(SecondsFormat::Millis, true);
    let page = |rows: Value| Json(rows).into_response();
    let issue = json!({
        "id": ISSUE, "project": {"id": PROJECT, "slug": "checkout"},
        "title": "TypeError: secret token hunter2 for private@example.com",
        "metadata": {"type": "TypeError", "value": "private value"},
        "culprit": "/home/app/private.py", "count": COUNT,
        "lifetime": {"count": "546987654321"}, "permalink": "https://wrong.invalid",
        "level": "error", "status": "unresolved",
        "firstSeen": "2026-12-01T15:00:00.123456Z", "lastSeen": "2026-12-01T15:29:59Z",
    });
    match path.as_str() {
        "/organizations/" if query.is_none() => (
            [(
                "link",
                r#"<https://example.invalid>; rel="next"; results="true"; cursor="0:100:0""#,
            )],
            Json(json!([{"slug":"acme"},{"slug":"beta"},{"slug":"cobalt"},{"slug":"bad.org"}])),
        )
            .into_response(),
        "/organizations/" => {
            assert_eq!(query.as_deref(), Some("cursor=0%3A100%3A0"));
            page(json!([{"slug":"delta"},{"slug":"echo"},{"slug":"fox"},{"slug":"gamma"}]))
        }
        "/organizations/acme/projects/" => page(json!(
            acme_projects()
                .iter()
                .map(|s| json!({"slug": s}))
                .collect::<Vec<_>>()
        )),
        "/organizations/beta/projects/" => page(json!([{"slug":"checkout"},{"slug":"../evil"}])),
        p if p.starts_with("/organizations/") && p.ends_with("/projects/") => {
            page(json!([{"slug":"web"}]))
        }
        "/projects/acme/checkout/environments/" => {
            page(json!([{"name":"prod"},{"name":"staging"},{"name":"None"}]))
        }
        "/projects/acme/checkout/" => {
            page(json!({"id": PROJECT, "slug": "checkout", "organization": {"slug": "acme"}}))
        }
        "/projects/acme/checkout/environments/prod/" => page(json!({"name":"prod"})),
        "/organizations/acme/issues/" => page(json!([issue])),
        p if p == format!("/organizations/acme/issues/{ISSUE}/") => page(issue),
        p if p == format!("/projects/acme/checkout/events/{EVENT}/") => page(json!({
            "eventID": EVENT, "groupID": ISSUE,
            "tags": [{"key":"environment","value":"prod"},{"key":"user","value":"private"}],
            "message": "secret message",
            "contexts": {"browser": {"name": "private"}},
            "entries": [{"type":"exception","data":{"values":[{"stacktrace":{"frames":[
                {"inApp":true,"filename":"/home/app/private/web.py","absPath":"/home/app/private/web.py","lineNo":9007199254740993u64,"function":"handler","vars":{"password":"hunter2"},"context":[[1,"secret"]]},
                {"inApp":false,"filename":"/usr/lib/site-packages/requests.py","function":"send"},
                {"inApp":true,"filename":"C:\\home\\private\\checkout.py","lineNo":42,"function":"charge card for private@example.com","vars":{"token":"secret"}}
            ]}}]}}]
        })),
        "/organizations/acme/events/" => page(json!({"data":[
            {"id": EVENT, "issue.id": 9007199254740995u64, "timestamp": "2026-12-01T15:10:00+00:00", "error.type": "TypeError", "release": "web-1.2.3", "message": "secret"},
            {"id": "not-an-event", "issue.id": "-4", "timestamp": "yesterday", "error.type": "private <@everyone>", "release": "x".repeat(200)},
        ]})),
        "/projects/acme/checkout/releases/" => page(json!([
            {"version": "web@1.2.3", "dateCreated": ago(10), "authors": [{"email": "private@example.com"}]},
            {"version": "😀".repeat(150), "dateCreated": (now - chrono::Duration::minutes(5)).with_timezone(&chrono::FixedOffset::east_opt(7200).unwrap()).to_rfc3339()},
            {"version": "stale", "dateCreated": ago(120)},
            {"version": "undated", "dateCreated": "yesterday"},
            {"version": "missing"},
        ])),
        _ => panic!("unexpected path {path}"),
    }
}

struct Mock {
    client: Broker,
    log: Arc<Mutex<Vec<String>>>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.server.abort();
    }
}

/// A fixed Sentry API with private text in every field the plugin must drop.
async fn mock() -> Result<Mock> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let client = Broker::new(
        super::Registry::bundled(),
        Arc::new(Memory::default()),
        super::tests::client(),
    )
    .guarded(Allow)
    .with_rewrite(&format!("http://{}", listener.local_addr()?));
    let log = Arc::new(Mutex::new(Vec::new()));
    let router = Router::new().fallback(fake).with_state(log.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Ok(Mock {
        client,
        log,
        server,
    })
}

struct Allow;
#[async_trait::async_trait]
impl Guard for Allow {
    async fn check(&self) -> Result<()> {
        Ok(())
    }
}
fn grant(all: bool) -> Grant {
    Grant {
        plugin: "sentry".into(),
        connection: "shared".into(),
        operation: crate::Access::Read,
        revision: 1,
        approved: true,
        resource: if all {
            json!(crate::Source::all_projects())
        } else {
            json!({"org":"acme","project":"checkout","project_id":PROJECT,"environment":"prod"})
        },
        capabilities: vec![
            "sentry".into(),
            if all { "sentry_all" } else { "sentry_fixed" }.into(),
        ],
    }
}
impl Mock {
    async fn call(
        &self,
        g: &Grant,
        operation: &str,
        args: Value,
    ) -> Result<crate::providers::apps::Summary> {
        self.client
            .scoped_read("sentry", operation, args, Some(g), "test")
            .await
    }
}

/// The label the host renders for a link the bundle returned.
fn label(link: &str, g: &Grant) -> Option<String> {
    scoped::citation(link, std::slice::from_ref(g))
}

fn named<'a>(log: &'a [String], prefix: &str) -> &'a str {
    log.iter().rev().find(|l| l.starts_with(prefix)).unwrap()
}

fn window(url: &str) -> i64 {
    let url = Url::parse(&format!("http://h{url}")).unwrap();
    let get = |k: &str| {
        url.query_pairs()
            .find(|(n, _)| n == k)
            .map(|(_, v)| DateTime::parse_from_rfc3339(&v).unwrap())
            .unwrap()
    };
    (get("end") - get("start")).num_minutes()
}

#[tokio::test]
async fn project_pages_resume_inside_and_across_organizations() -> Result<()> {
    let mock = mock().await?;
    let w = grant(true);
    let mut after = None;
    let mut seen = vec![];
    let mut cursors = vec![];
    loop {
        let page = mock.call(&w, "projects", json!({"after":after})).await?;
        assert!(page.link.is_empty());
        let projects = page.data["projects"].as_array().unwrap();
        assert!(projects.len() <= 25);
        seen.extend(projects.iter().map(|p| p.as_str().unwrap().to_owned()));
        after = page.data["next_cursor"].as_str().map(str::to_owned);
        match &after {
            Some(c) => cursors.push(c.clone()),
            None => break,
        }
    }
    // 25 of acme's sorted projects, the last five, then the remaining
    // organizations, which need a second window after five organizations.
    assert_eq!(cursors, ["0:25", "5:0"]);
    let mut expected: Vec<String> = {
        let mut acme = acme_projects();
        acme.sort();
        acme.iter().map(|p| format!("acme/{p}")).collect()
    };
    expected.extend(
        [
            "beta/checkout",
            "cobalt/web",
            "delta/web",
            "echo/web",
            "fox/web",
            "gamma/web",
        ]
        .map(String::from),
    );
    assert_eq!(seen, expected);

    let search = |query: &str, after: Option<&str>| {
        mock.call(&w, "projects", json!({"query":query,"after":after}))
    };
    let found = search("CHECKOUT", None).await?;
    assert_eq!(
        found.data,
        json!({"projects":["acme/checkout","beta/checkout"],"next_cursor":"5:0"})
    );
    let rest = search("checkout", Some("5:0")).await?;
    assert_eq!(rest.data, json!({"projects":[],"next_cursor":null}));
    // A stale offset past the end of an organization's directory resumes after it.
    let stale = search("web", Some("1:1999")).await?;
    assert_eq!(
        stale.data["projects"],
        json!(["cobalt/web", "delta/web", "echo/web", "fox/web"])
    );
    for bad in ["8:0", "0:x", "0:2001"] {
        assert!(search("", Some(bad)).await.is_err());
    }

    let data = mock
        .call(&w, "environments", json!({"project":"acme/checkout"}))
        .await?
        .data;
    assert_eq!(
        data,
        json!({"project":"acme/checkout","environments":["prod","staging"]})
    );
    Ok(())
}

#[tokio::test]
async fn restricted_connections_see_only_their_project_and_environment() -> Result<()> {
    let mock = mock().await?;
    let mut w = grant(false);
    assert_eq!(
        mock.call(&w, "projects", json!({})).await?.data["projects"],
        json!(["acme/checkout"])
    );
    assert_eq!(
        mock.call(&w, "environments", json!({"project":"acme/checkout"}))
            .await?
            .data["environments"],
        json!(["prod"])
    );
    for (op, args) in [
        ("environments", json!({"project":"acme/web"})),
        ("details", json!({"issue_id":ISSUE,"environment":"staging"})),
        ("releases", json!({"project":"other/checkout","minutes":30})),
        ("configure", json!({})),
    ] {
        assert!(mock.call(&w, op, args).await.is_err());
    }
    w.approved = false;
    assert!(
        mock.call(&w, "issues", json!({"minutes":30}))
            .await
            .is_err()
    );
    assert!(mock.log.lock().unwrap().is_empty());
    w.approved = true;
    let summary = mock.call(&w, "issues", json!({"minutes":30})).await?;
    assert_eq!(
        summary.data["issues"][0],
        json!({"id":ISSUE,"title":"Type error","count":COUNT.to_string(),"citation":format!("https://acme.sentry.io/issues/{ISSUE}/?project={PROJECT}&environment=prod")})
    );
    let row = summary.data["issues"][0]["citation"].as_str().unwrap();
    assert_eq!(label(row, &w), Some(format!("Sentry #{ISSUE}")));
    assert_private_free(&summary.data);
    Ok(())
}

/// Every Sentry Rig tool on an all-project connection, through the bundle.
#[tokio::test]
async fn rig_tools_project_only_shareable_fields() -> Result<()> {
    let mock = mock().await?;
    let w = grant(true);
    let project = "acme/checkout";
    let prod = "prod";
    let summary = mock
        .call(
            &w,
            "issues",
            json!({"project":project,"environment":prod,"minutes":30}),
        )
        .await?;
    assert_eq!(
        summary.data["issues"],
        json!([{"id":ISSUE,"category":"Type error","count":COUNT.to_string()}])
    );
    assert_eq!(
        summary.link,
        format!("https://acme.sentry.io/issues/?project={PROJECT}&environment=prod")
    );
    assert_eq!(label(&summary.link, &w).as_deref(), Some("Sentry issues"));
    assert_eq!(
        window(named(
            &mock.log.lock().unwrap(),
            "/organizations/acme/issues/"
        )),
        30
    );
    assert_private_free(&summary.data);

    let summary = mock
        .call(
            &w,
            "details",
            json!({
                "issue_id": ISSUE,
                "project": project,
                "environment": prod,
            }),
        )
        .await?;
    assert_eq!(
        summary.data,
        json!({"issue":ISSUE,"category":"Type error","level":"error","status":"unresolved",
            "first_release":null,"last_release":null,
            "first_seen":"2026-12-01T15:00:00.123456Z","last_seen":"2026-12-01T15:29:59Z",
            "count":COUNT.to_string()})
    );
    assert_eq!(
        summary.link,
        format!("https://acme.sentry.io/issues/{ISSUE}/?project={PROJECT}&environment=prod")
    );
    // The host labels the link from reviewed data. The ID stays exact.
    assert_eq!(label(&summary.link, &w), Some(format!("Sentry #{ISSUE}")));
    assert_eq!(
        label(&summary.link, &grant(false)),
        label(&summary.link, &w)
    );
    assert_private_free(&summary.data);

    let summary = mock
        .call(
            &w,
            "stack",
            json!({
                "project": project,
                "environment": prod,
                "issue_id": ISSUE,
                "event_id": EVENT,
            }),
        )
        .await?;
    assert_eq!(
        summary.data,
        json!({"event":EVENT,"in_app_frames":[
            {"file":"checkout.py","line":42,"function":"[redacted]"},
            {"file":"web.py","line":null,"function":"handler"}
        ]})
    );
    assert_private_free(&summary.data);
    // The wrong environment tag is a scope mismatch, not an empty trace.
    let staging = mock
        .call(
            &w,
            "stack",
            json!({
                "project": project,
                "environment": "staging",
                "issue_id": ISSUE,
                "event_id": EVENT,
            }),
        )
        .await;
    assert!(staging.is_err());

    let summary = mock
        .call(
            &w,
            "events",
            json!({
                "project": project,
                "environment": prod,
                "start":"2026-12-01T10:00:00-05:00","end":"2026-12-01T15:15:00Z",
                "query": "TypeError",
            }),
        )
        .await?;
    assert_eq!(
        summary.data["events"],
        json!([
            {"event_id":EVENT,"issue_id":ISSUE,"timestamp":"2026-12-01T15:10:00+00:00","type":"TypeError","release":"web-1.2.3"}
        ])
    );
    let events = named(&mock.log.lock().unwrap(), "/organizations/acme/events/").to_owned();
    assert_eq!(window(&events), 15);
    assert_eq!(summary.data["coverage"]["start"], "2026-12-01T15:00:00Z");
    assert_eq!(summary.data["coverage"]["status"], "partial");
    assert_eq!(events.matches("field=").count(), 5);
    assert!(events.contains("per_page=10") && events.contains("environment=prod"));
    assert!(events.contains(&format!("project={PROJECT}")));
    assert_private_free(&summary.data);

    let summary = mock
        .call(
            &w,
            "releases",
            json!({
                "minutes": 60,
                "project": project,
            }),
        )
        .await?;
    let releases = summary.data["project_releases"].as_array().unwrap();
    assert_eq!(releases.len(), 2);
    assert_eq!(releases[0]["version"], "web@1.2.3");
    assert_eq!(releases[1]["version"], "😀".repeat(100));
    for release in releases {
        let created = release["created"].as_str().unwrap();
        assert!(created.ends_with('Z'));
        let age = Utc::now() - DateTime::parse_from_rfc3339(created)?.with_timezone(&Utc);
        assert!(age <= chrono::Duration::minutes(60));
    }
    assert_eq!(
        summary.link,
        format!("https://acme.sentry.io/releases/?project={PROJECT}")
    );
    assert_eq!(label(&summary.link, &w).as_deref(), Some("Sentry releases"));
    let url = named(
        &mock.log.lock().unwrap(),
        "/projects/acme/checkout/releases/",
    )
    .to_owned();
    assert!(url.contains("per_page=25") && !url.contains("environment"));
    assert_private_free(&summary.data);
    Ok(())
}
