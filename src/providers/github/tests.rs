use super::{Client, apps::Summary};
use crate::broker::Broker;
use anyhow::Result;
use axum::{
    Json, Router,
    http::{HeaderMap, Method, StatusCode, Uri},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

async fn query(client: &Client, key: &str, op: &str, args: Value) -> Result<Summary> {
    client
        .broker()
        .connected_read("github", op, args, &json!({"owner":"acme"}), key)
        .await
}

async fn fake(method: Method, uri: Uri, headers: HeaderMap) -> (StatusCode, Json<Value>) {
    assert_eq!(method, Method::GET);
    assert_eq!(headers["authorization"], "Bearer github-test");
    let row = json!({"number":42,"title":"Fix","state":"open","head":{"sha":"abcdef","repo":{"url":"omit"}},"body":"body","private":"omit","html_url":"omit","_links":{"self":"omit"}});
    if uri.path() == "/repos/acme/hoot/actions/runs" {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"message":"Resource not accessible by integration"})),
        );
    }
    let body = match uri.path() {
        "/user/installations" => {
            json!({"installations":[{"id":u64::MAX,"account":{"login":"acme"}}]})
        }
        "/user/installations/18446744073709551615/repositories" => {
            json!({"repositories":[{"owner":{"login":"acme"},"name":"hoot","default_branch":"main"}]})
        }
        "/search/code" => {
            assert!(uri.query().unwrap().contains("repo%3Aacme%2Fhoot"));
            json!({"total_count":1,"items":[{"path":"src/lib.rs","repository":{"full_name":"acme/hoot"}}]})
        }
        "/repos/acme/hoot/contents/src/lib.rs" => {
            json!({"encoding":"base64","type":"file","path":"src/lib.rs","content":STANDARD.encode("one\ntwo\nthree")})
        }
        "/repos/acme/hoot/commits/main" => {
            json!({"sha":"abcdef0123456789abcdef0123456789abcdef01"})
        }
        "/repos/acme/hoot/pulls" | "/repos/acme/hoot/issues" => json!([row]),
        "/repos/acme/hoot/issues/42" | "/repos/acme/hoot/pulls/42" => row,
        "/repos/acme/hoot/pulls/42/files" => {
            json!([{"filename":"src/lib.rs","status":"modified","changes":5,"patch":"omit","raw_url":"omit"}])
        }
        "/repos/acme/hoot/commits/abcdef/check-runs" => {
            json!({"total_count":1,"check_runs":[{"id":1,"head_sha":"abcdef0123456789abcdef0123456789abcdef01","name":"test","status":"completed","conclusion":"success","output":{"text":"omit"}}]})
        }
        "/repos/acme/hoot/actions/workflows" => {
            json!({"total_count":1,"workflows":[{"id":454547110,"name":"CI","path":".github/workflows/ci.yml","state":"active"}]})
        }
        "/repos/acme/hoot/actions/runs/49616421435" => {
            json!({"id":49616421435u64,"workflow_id":454547110,"name":"CI","run_number":128,"run_attempt":1,"event":"pull_request","head_branch":"feat","head_sha":"abcdef0123456789abcdef0123456789abcdef01","pull_requests":[{"base":{"ref":"main"}}],"status":"completed","conclusion":"success","created_at":"2026-12-15T18:33:58Z","run_started_at":"2026-12-15T18:33:58Z","updated_at":"2026-12-15T18:34:09Z","html_url":"omit"})
        }
        "/repos/acme/hoot/actions/runs/49170469580/attempts/2" => {
            json!({"id":49170469580u64,"run_attempt":2,"head_sha":"abcdef0123456789abcdef0123456789abcdef01","status":"completed","conclusion":"success","run_started_at":"2026-12-13T23:13:45Z","updated_at":"2026-12-13T23:23:58Z","html_url":"omit"})
        }
        "/repos/acme/hoot/actions/runs/49170469580/attempts/2/jobs" => {
            json!({"total_count":1,"jobs":[{"id":151260277575u64,"run_id":49170469580u64,"run_attempt":2,"head_sha":"abcdef0123456789abcdef0123456789abcdef01","name":"job-1","status":"completed","conclusion":"success","started_at":"2026-12-13T23:13:52Z","completed_at":"2026-12-13T23:20:18Z","html_url":"omit","steps":[]}]})
        }
        "/repos/acme/hoot/actions/jobs/151260277575" => {
            json!({"id":151260277575u64,"run_id":49170469580u64,"run_attempt":1,"head_sha":"abcdef0123456789abcdef0123456789abcdef01","name":"job-1","status":"completed","conclusion":"failure","started_at":"2026-12-13T22:09:41Z","completed_at":"2026-12-13T22:11:10Z","html_url":"omit","steps":[{"number":5,"name":"Run setup","status":"completed","conclusion":"failure"}]})
        }
        _ => panic!("unexpected path"),
    };
    (StatusCode::OK, Json(body))
}
#[tokio::test]
async fn github_tools_read_only_installed_repositories() -> Result<()> {
    let _guard = crate::providers::apps::LOG_TEST.lock().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut client = crate::providers::new(reqwest::Client::builder().no_proxy().build()?);
    client.plugin_endpoint = Some(format!("http://{}", listener.local_addr()?));
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().fallback(fake))
            .await
            .unwrap()
    });
    let key = "Bearer github-test";
    client
        .broker()
        .test_connection("github", key, "acme")
        .await?;
    assert!(
        client
            .broker()
            .test_connection("github", key, "other")
            .await
            .is_err()
    );
    let num = json!({"repo":"hoot","number":42});
    let list = json!({"repo":"hoot"});
    let att = json!({"repo":"hoot","run_id":"49170469580","attempt":2});
    let job_args = json!({"repo":"hoot","job_id":"151260277575"});
    for (op, args, expected) in [
        ("repositories", json!({}), "hoot"),
        (
            "search",
            json!({"repo":"hoot","query":"example"}),
            "src/lib.rs",
        ),
        (
            "contents",
            json!({"repo":"hoot","path":"src/lib.rs","start_line":2}),
            "two",
        ),
        ("pulls", list.clone(), "Fix"),
        ("pull", num.clone(), "abcdef"),
        ("files", num.clone(), "src/lib.rs"),
        (
            "checks",
            json!({"repo":"hoot","git_ref":"abcdef"}),
            "success",
        ),
        ("workflows", list.clone(), "CI"),
        ("run", json!({"repo":"hoot","run_id":"49616421435"}), "main"),
        ("attempt", att.clone(), "success"),
        ("jobs", att.clone(), "job-1"),
        ("job", job_args.clone(), "Run setup"),
        ("issues", list, "Fix"),
        ("issue", num.clone(), "body"),
    ] {
        let result = query(&client, key, op, args).await?.data.to_string();
        assert!(
            result.contains(expected) && !result.contains("omit"),
            "{result}"
        );
    }
    // The plugin keeps the shapes the native provider returned.
    let pull = query(&client, key, "pull", num.clone()).await?;
    assert_eq!(pull.link, "https://github.com/acme/hoot/pull/42");
    assert_eq!(
        pull.data,
        json!({"summary":{"number":42,"title":"Fix","state":"open","author":null,"updated":null},
            "merge_commit_sha":null,"merged_at":null,
            "body":"body","draft":null,"merged":null,"head_sha":"abcdef","head_ref":null,
            "base":null,"changed_files":null,"requested_reviewers":[],"requested_teams":[],
            "mergeable":null,"mergeable_state":null})
    );
    let run_id = json!({"repo":"hoot","run_id":"49616421435"});
    let run = query(&client, key, "run", run_id).await?;
    assert_eq!(
        run.link,
        "https://github.com/acme/hoot/actions/runs/49616421435"
    );
    let att_link = "https://github.com/acme/hoot/actions/runs/49170469580/attempts/2";
    assert_eq!(
        query(&client, key, "attempt", att.clone()).await?.link,
        att_link
    );
    assert_eq!(query(&client, key, "jobs", att).await?.link, att_link);
    assert_eq!(
        query(&client, key, "job", job_args).await?.link,
        "https://github.com/acme/hoot/actions/runs"
    );
    let runs_args =
        json!({"repo":"hoot","start":"2026-12-15T00:00:00Z","end":"2026-12-15T23:59:59Z"});
    assert!(query(&client, key, "runs", runs_args).await.is_err());
    let chk = query(
        &client,
        key,
        "checks",
        json!({"repo":"hoot","git_ref":"abcdef"}),
    )
    .await?;
    assert_eq!(chk.data["counts"]["success"], 1);
    let files = query(&client, key, "files", num.clone()).await?;
    assert_eq!(
        files.data,
        json!({"files":[{"path":"src/lib.rs","status":"modified","changes":5}],"limit":20})
    );
    let repos = query(&client, key, "repositories", json!({})).await?;
    assert_eq!(
        repos.data,
        json!({"owner":"acme","page":1,"possibly_more":false,"repositories":[{"repo":"hoot","default_branch":"main"}]})
    );
    assert!(
        query(&client, key, "pull", json!({"repo":"other","number":42}))
            .await
            .is_err()
    );
    server.abort();
    Ok(())
}

#[tokio::test]
async fn app_installation_uses_jwt_and_read_only_tokens() -> Result<()> {
    use rsa::{
        RsaPrivateKey,
        pkcs1::{EncodeRsaPrivateKey, LineEnding},
    };
    let _guard = crate::providers::apps::LOG_TEST.lock().await;
    let pem = RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048)?.to_pkcs1_pem(LineEnding::LF)?;
    async fn endpoint(
        method: Method,
        uri: Uri,
        headers: HeaderMap,
        body: axum::body::Bytes,
    ) -> Json<Value> {
        let auth = headers["authorization"].to_str().unwrap();
        match (method, uri.path()) {
            (Method::GET, "/app/installations") => {
                assert!(auth.starts_with("Bearer ey"));
                let query = uri.query().unwrap();
                assert!(query.contains("per_page=100"));
                if query.contains("page=2") {
                    Json(json!([{"id":7,"account":{"login":"acme"}}]))
                } else {
                    Json(Value::Array(
                        (100..200)
                            .map(|id| json!({"id":id,"account":{"login":format!("other-{id}")}}))
                            .collect(),
                    ))
                }
            }
            (Method::POST, "/app/installations/7/access_tokens") => {
                assert!(auth.starts_with("Bearer ey"));
                let req: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(
                    req,
                    json!({"permissions":{"contents":"read","issues":"read","pull_requests":"read","checks":"read"}})
                );
                Json(json!({"token":"installation-test"}))
            }
            (Method::GET, "/installation/repositories") => {
                assert_eq!(auth, "Bearer installation-test");
                Json(json!({"repositories":[{"name":"hoot","owner":{"login":"acme"}}]}))
            }
            (Method::GET, "/repos/acme/hoot/labels") => {
                assert_eq!(auth, "Bearer installation-test");
                Json(json!([{"name":"bug","description":"Broken"}]))
            }
            _ => panic!("unexpected GitHub request"),
        }
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut client = crate::providers::new(reqwest::Client::builder().no_proxy().build()?);
    client.plugin_endpoint = Some(format!("http://{}", listener.local_addr()?));
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().fallback(endpoint))
            .await
            .unwrap()
    });
    assert!(
        crate::broker::connection::prepare(&client, "github", "missing", "123", &pem)
            .await
            .is_err()
    );
    let key = crate::broker::connection::prepare(&client, "github", "acme", "123", &pem).await?;
    let test = client
        .broker()
        .test_connection("github", &key, "acme")
        .await?;
    assert_eq!(
        test.data,
        json!({"items":[{"full_name":"acme/hoot","description":null}]})
    );
    assert!(
        client
            .broker()
            .test_connection("github", &key, "wrong")
            .await
            .is_err()
    );
    let result = query(&client, &key, "repositories", json!({})).await?;
    assert_eq!(result.data["repositories"][0]["repo"], "hoot");
    let result = query(&client, &key, "labels", json!({"repo":"hoot"})).await?;
    assert_eq!(result.data["labels"][0]["name"], "bug");
    assert_eq!(result.link, "https://github.com/acme/hoot");
    assert!(
        query(&client, &key, "labels", json!({"repo":"private"}))
            .await
            .is_err()
    );
    server.abort();
    Ok(())
}

type Seen = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

// Two pages of installed repositories, a long file and responses near the
// shared REST bound. Every request path is recorded.
async fn large(seen: Seen, uri: Uri) -> Json<Value> {
    seen.lock().unwrap().push(uri.path().into());
    let query = uri.query().unwrap_or_default();
    let brief = |n: usize, body: usize| {
        json!({"number":n,"title":"Fix","state":"open","body":"b".repeat(body),
            "user":{"login":"octo","avatar_url":"x".repeat(2000)},"labels_url":"x".repeat(2000)})
    };
    Json(match uri.path() {
        "/user/installations" => json!({"installations":[{"id":7,"account":{"login":"acme"}}]}),
        "/user/installations/7/repositories" if query.contains("page=1") => {
            let rows: Vec<_> = (0..30)
                .map(|i| json!({"owner":{"login":"acme"},"name":format!("r{i}"),"default_branch":"main"}))
                .collect();
            json!({ "repositories": rows })
        }
        "/user/installations/7/repositories" if query.contains("page=2") => {
            json!({"repositories":[{"owner":{"login":"acme"},"name":"hoot","default_branch":"main"}]})
        }
        "/user/installations/7/repositories" => json!({"repositories":[]}),
        "/repos/acme/hoot/commits/main" => {
            json!({"sha":"abcdef0123456789abcdef0123456789abcdef01"})
        }
        "/repos/acme/hoot/contents/big.txt" => {
            let mut text = format!("{}\n", "é".repeat(600));
            for i in 2..=200 {
                text.push_str(&format!("line {i}\n"));
            }
            json!({"encoding":"base64","type":"file","path":"big.txt","sha":"abc","content":STANDARD.encode(text)})
        }
        // About 1.9 MiB, nearly all of it patches the plugin never sees.
        "/repos/acme/hoot/pulls/42/files" => Value::Array(
            (0..20)
                .map(|i| json!({"filename":format!("f{i}"),"status":"modified","changes":1,"patch":"+".repeat(95_000)}))
                .collect(),
        ),
        // Just under 1 MiB of bodies the plugin must accept and clip.
        "/repos/acme/hoot/issues" => {
            Value::Array((1..=20).map(|n| brief(n, 51_500)).collect())
        }
        // Over 1 MiB after hypermedia is removed.
        "/repos/acme/hoot/pulls" => Value::Array((1..=20).map(|n| brief(n, 60_000)).collect()),
        _ => panic!("unexpected path"),
    })
}

#[tokio::test]
async fn github_plugin_handles_pages_excerpts_and_large_payloads() -> Result<()> {
    let _guard = crate::providers::apps::LOG_TEST.lock().await;
    let seen = Seen::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut client = crate::providers::new(reqwest::Client::builder().no_proxy().build()?);
    client.plugin_endpoint = Some(format!("http://{}", listener.local_addr()?));
    let record = seen.clone();
    let app = Router::new().fallback(move |uri: Uri| large(record.clone(), uri));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let key = "Bearer github-test";

    // Discovery pages through the installation.
    let first = query(&client, key, "repositories", json!({"page":1})).await?;
    assert_eq!(first.data["possibly_more"], true);
    assert_eq!(first.data["repositories"].as_array().unwrap().len(), 30);
    let second = query(&client, key, "repositories", json!({"page":2})).await?;
    assert_eq!(second.data["possibly_more"], false);
    assert_eq!(second.data["repositories"][0]["repo"], "hoot");

    // A repository on neither page is refused before any repository read.
    seen.lock().unwrap().clear();
    assert!(
        query(
            &client,
            key,
            "contents",
            json!({"repo":"secret","path":"big.txt"})
        )
        .await
        .is_err()
    );
    assert!(seen.lock().unwrap().iter().all(|p| p.starts_with("/user/")));

    // Membership found on the second page; the excerpt is clipped.
    let file = |start| json!({"repo":"hoot","path":"big.txt","start_line":start});
    let excerpt = query(&client, key, "contents", file(1)).await?.data;
    assert_eq!(excerpt["long_lines_clipped"], true);
    assert_eq!(excerpt["more"], true);
    assert_eq!(excerpt["sha"], "abc");
    let text = excerpt["text"].as_str().unwrap();
    assert!(text.starts_with(&format!("{}\n", "é".repeat(500))));
    assert_eq!(text.lines().count(), 120);
    assert!(text.ends_with("line 120\n"));
    let tail = query(&client, key, "contents", file(190)).await?.data;
    assert_eq!(tail["more"], false);
    assert_eq!(tail["long_lines_clipped"], false);
    assert_eq!(tail["text"].as_str().unwrap().lines().count(), 11);

    // Patches are removed in Rust, so a large diff still fits the plugin.
    let files = query(&client, key, "files", json!({"repo":"hoot","number":42}))
        .await?
        .data;
    assert_eq!(files["files"].as_array().unwrap().len(), 20);
    assert!(!files.to_string().contains("+++"));

    // Near the bound the plugin projects; above it the read fails cleanly.
    let list = json!({"repo":"hoot"});
    let issues = query(&client, key, "issues", list.clone()).await?;
    assert_eq!(issues.data["items"].as_array().unwrap().len(), 10);
    assert_eq!(issues.data["possibly_more"], true);
    assert!(issues.data.to_string().len() < 4096);
    let Err(error) = query(&client, key, "pulls", list).await else {
        panic!("oversized response accepted");
    };
    assert_eq!(error.to_string(), "response too large");
    server.abort();
    Ok(())
}

#[tokio::test]
async fn github_bundle_accepts_input_up_to_the_quickjs_limit() -> Result<()> {
    let plugin = crate::broker::bundled_source("github").unwrap();
    let read = |padding: usize| {
        json!({"operation":"search","args":{},"results":[
            {"total_count":1,"incomplete_results":false,"items":[{"path":"src/lib.rs"}],"padding":"x".repeat(padding)}
        ]})
    };
    let near = read(2 * 1024 * 1024 - 256);
    assert!(serde_json::to_vec(&near)?.len() <= 2 * 1024 * 1024);
    let step = crate::plugins::run(&plugin, near).await?;
    assert_eq!(step["done"]["data"]["paths"], json!(["src/lib.rs"]));
    assert!(
        crate::plugins::run(&plugin, read(2 * 1024 * 1024))
            .await
            .is_err()
    );
    assert!(broker_unknown().await.is_err());
    Ok(())
}
async fn broker_unknown() -> Result<Summary> {
    Broker::stateless(reqwest::Client::new())
        .connected_read(
            "github",
            "contents_raw",
            json!({}),
            &json!({"owner":"acme"}),
            "Bearer test",
        )
        .await
}
/// Every call rechecks installation membership with fresh credentials. Neither
/// an earlier call nor another replica's result authorizes the next one, so a
/// job resumed on a second server sees access revoked in between.
#[tokio::test]
async fn access_revoked_between_calls_is_rechecked_in_both_modes() -> Result<()> {
    use rsa::{
        RsaPrivateKey,
        pkcs1::{EncodeRsaPrivateKey, LineEnding},
    };
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    let _guard = crate::providers::apps::LOG_TEST.lock().await;
    let pem = RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048)?.to_pkcs1_pem(LineEnding::LF)?;
    let revoked = Arc::new(AtomicBool::new(false));
    let reads = Arc::new(AtomicUsize::new(0));
    let (state, count) = (revoked.clone(), reads.clone());
    let handler = move |method: Method, uri: Uri| {
        let (revoked, reads) = (state.load(Ordering::SeqCst), count.clone());
        async move {
            let repos = if revoked {
                json!({"repositories":[{"name":"other","owner":{"login":"acme"}}]})
            } else {
                json!({"repositories":[{"name":"hoot","owner":{"login":"acme"}}]})
            };
            Json(match (method, uri.path()) {
                (Method::GET, "/user/installations") => {
                    json!({"installations":[{"id":7,"account":{"login":"acme"}}]})
                }
                (Method::GET, "/app/installations") => json!([{"id":7,"account":{"login":"acme"}}]),
                (Method::POST, "/app/installations/7/access_tokens") => {
                    json!({"token":"installation-test"})
                }
                (
                    Method::GET,
                    "/user/installations/7/repositories" | "/installation/repositories",
                ) => repos,
                (Method::GET, "/repos/acme/hoot/labels") => {
                    reads.fetch_add(1, Ordering::SeqCst);
                    json!([{"name":"bug","description":"Broken"}])
                }
                _ => panic!("unexpected GitHub request"),
            })
        }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut client = crate::providers::new(reqwest::Client::builder().no_proxy().build()?);
    client.plugin_endpoint = Some(format!("http://{}", listener.local_addr()?));
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().fallback(handler))
            .await
            .unwrap()
    });
    let labels = json!({"repo":"hoot"});
    let app = crate::broker::connection::prepare(&client, "github", "acme", "123", &pem).await?;
    for key in ["Bearer github-test", app.as_str()] {
        revoked.store(false, Ordering::SeqCst);
        let before = reads.load(Ordering::SeqCst);
        assert_eq!(
            query(&client, key, "labels", labels.clone()).await?.data["labels"][0]["name"],
            "bug"
        );
        // The repository leaves the installation before the next call.
        revoked.store(true, Ordering::SeqCst);
        assert!(query(&client, key, "labels", labels.clone()).await.is_err());
        assert_eq!(reads.load(Ordering::SeqCst), before + 1);
        // A restricted path is refused before any request.
        assert!(
            query(
                &client,
                key,
                "contents",
                json!({"repo":"hoot","path":"config/.env"})
            )
            .await
            .is_err()
        );
    }
    server.abort();
    Ok(())
}
