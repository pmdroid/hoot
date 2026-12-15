use super::*;
use crate::tools::*;
use axum::{
    Json, Router,
    http::{HeaderMap, Method, Uri},
};

#[test]
fn github_targets_stay_inside_the_selected_repo() {
    for name in [
        "..",
        "../repo",
        "org/repo",
        "a#b",
        "repo?x",
        "https://other",
    ] {
        assert!(!repo(name))
    }
    for file in [
        "../.env",
        "src/../../foo",
        "prod/.env.local",
        "secret.key",
        "/etc/passwd",
        "key.pem",
    ] {
        assert!(!path(file))
    }
    assert!(path("src/main.rs"));
    assert!(!git_ref("../main"));
    assert!(
        !Action::Code(GhSearch {
            repo: "hoot".into(),
            query: "test repo:elsewhere/private".into()
        })
        .valid()
    );
    assert!(excerpt(&json!({"type":"file","encoding":"base64","content":STANDARD.encode("-----BEGIN PRIVATE KEY-----")})).is_err());
}
async fn fake(method: Method, uri: Uri, headers: HeaderMap) -> Json<Value> {
    assert_eq!(method, Method::GET);
    assert_eq!(headers["authorization"], "Bearer github-test");
    let row = json!({"number":42,"title":"Fix","state":"open","head":{"sha":"abcdef","repo":{"url":"omit"}},"body":"body","private":"omit","html_url":"omit","_links":{"self":"omit"}});
    Json(match uri.path() {
        "/user/installations" => json!({"installations":[{"id":7,"account":{"login":"acme"}}]}),
        "/user/installations/7/repositories" => {
            json!({"repositories":[{"owner":{"login":"acme"},"name":"hoot","default_branch":"main"}]})
        }
        "/search/code" => {
            assert!(uri.query().unwrap().contains("repo%3Aacme%2Fhoot"));
            json!({"total_count":1,"items":[{"path":"src/lib.rs","repository":{"full_name":"acme/hoot"}}]})
        }
        "/repos/acme/hoot/contents/src/lib.rs" => {
            json!({"encoding":"base64","type":"file","path":"src/lib.rs","content":STANDARD.encode("one\ntwo\nthree")})
        }
        "/repos/acme/hoot/pulls" | "/repos/acme/hoot/issues" => json!([row]),
        "/repos/acme/hoot/issues/42" | "/repos/acme/hoot/pulls/42" => row,
        "/repos/acme/hoot/pulls/42/files" => {
            json!([{"filename":"src/lib.rs","status":"modified","changes":5,"patch":"omit","raw_url":"omit"}])
        }
        "/repos/acme/hoot/commits/abcdef/check-runs" => {
            json!({"total_count":1,"check_runs":[{"name":"test","status":"completed","conclusion":"success","output":{"text":"omit"}}]})
        }
        _ => panic!("unexpected path"),
    })
}
#[tokio::test]
async fn github_tools_read_only_installed_repositories() -> Result<()> {
    let _guard = crate::providers::apps::LOG_TEST.lock().await;
    use Action::*;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut client = crate::providers::new(reqwest::Client::builder().no_proxy().build()?);
    client.github_endpoint = Some(format!("http://{}", listener.local_addr()?));
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().fallback(fake))
            .await
            .unwrap()
    });
    let key = "Bearer github-test";
    verify(&client, key, "acme").await?;
    assert!(verify(&client, key, "other").await.is_err());
    let num = GhNumber {
        repo: "hoot".into(),
        number: 42,
    };
    let list = GhList {
        repo: "hoot".into(),
        state: None,
    };
    for (action, expected) in [
        (Repos(GhRepos { page: None }), "hoot"),
        (
            Code(GhSearch {
                repo: "hoot".into(),
                query: "example".into(),
            }),
            "src/lib.rs",
        ),
        (
            ReadFile(GhFile {
                repo: "hoot".into(),
                path: "src/lib.rs".into(),
                start_line: Some(2),
                git_ref: None,
            }),
            "two",
        ),
        (Pulls(list.clone()), "Fix"),
        (Pull(num.clone()), "abcdef"),
        (PullFiles(num.clone()), "src/lib.rs"),
        (
            Checks(GhChecks {
                repo: "hoot".into(),
                git_ref: "abcdef".into(),
            }),
            "success",
        ),
        (GhIssues(list), "Fix"),
        (GhIssue(num.clone()), "body"),
    ] {
        let result = query(&client, key, "acme", &action).await?.data.to_string();
        assert!(
            result.contains(expected) && !result.contains("omit"),
            "{result}"
        );
    }
    // The plugin keeps the shapes the native provider returned.
    let pull = query(&client, key, "acme", &Pull(num.clone())).await?;
    assert_eq!(pull.link, "https://github.com/acme/hoot/pull/42");
    assert_eq!(
        pull.data,
        json!({"summary":{"number":42,"title":"Fix","state":"open","author":null,"updated":null},
            "body":"body","draft":null,"merged":null,"head_sha":"abcdef","base":null,"changed_files":null})
    );
    let files = query(&client, key, "acme", &PullFiles(num.clone())).await?;
    assert_eq!(
        files.data,
        json!({"files":[{"path":"src/lib.rs","status":"modified","changes":5}],"limit":20})
    );
    let repos = query(&client, key, "acme", &Repos(GhRepos { page: None })).await?;
    assert_eq!(
        repos.data,
        json!({"owner":"acme","page":1,"possibly_more":false,"repositories":[{"repo":"hoot","default_branch":"main"}]})
    );
    assert!(
        query(
            &client,
            key,
            "acme",
            &Pull(GhNumber {
                repo: "other".into(),
                number: 42
            })
        )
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
                Json(
                    json!([{"id":6,"account":{"login":"other"}},{"id":7,"account":{"login":"acme"}}]),
                )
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
            (Method::GET, "/repos/acme/hoot/issues/7") => {
                assert_eq!(auth, "Bearer installation-test");
                Json(json!({"number":7,"title":"Bug","body":"Steps","user":{"login":"octo"}}))
            }
            _ => panic!("unexpected GitHub request"),
        }
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut client = crate::providers::new(reqwest::Client::builder().no_proxy().build()?);
    client.github_endpoint = Some(format!("http://{}", listener.local_addr()?));
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().fallback(endpoint))
            .await
            .unwrap()
    });
    assert!(
        installation::prepare(&client, "missing", "123", &pem)
            .await
            .is_err()
    );
    let key = installation::prepare(&client, "acme", "123", &pem).await?;
    verify(&client, &key, "acme").await?;
    assert!(verify(&client, &key, "wrong").await.is_err());
    let result = query(
        &client,
        &key,
        "acme",
        &Action::Repos(GhRepos { page: None }),
    )
    .await?;
    assert_eq!(result.data["repositories"][0]["repo"], "hoot");
    let issue = Action::GhIssue(GhNumber {
        repo: "hoot".into(),
        number: 7,
    });
    let result = query(&client, &key, "acme", &issue).await?;
    assert_eq!(result.data["summary"]["author"], "octo");
    assert_eq!(result.data["body"], "Steps");
    assert_eq!(result.link, "https://github.com/acme/hoot/issues/7");
    let other = Action::GhIssue(GhNumber {
        repo: "private".into(),
        number: 7,
    });
    assert!(query(&client, &key, "acme", &other).await.is_err());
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
    use Action::*;
    let seen = Seen::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut client = crate::providers::new(reqwest::Client::builder().no_proxy().build()?);
    client.github_endpoint = Some(format!("http://{}", listener.local_addr()?));
    let record = seen.clone();
    let app = Router::new().fallback(move |uri: Uri| large(record.clone(), uri));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let key = "Bearer github-test";

    // Discovery pages through the installation.
    let first = query(&client, key, "acme", &Repos(GhRepos { page: Some(1) })).await?;
    assert_eq!(first.data["possibly_more"], true);
    assert_eq!(first.data["repositories"].as_array().unwrap().len(), 30);
    let second = query(&client, key, "acme", &Repos(GhRepos { page: Some(2) })).await?;
    assert_eq!(second.data["possibly_more"], false);
    assert_eq!(second.data["repositories"][0]["repo"], "hoot");

    // A repository on neither page is refused before any repository read.
    seen.lock().unwrap().clear();
    let unapproved = ReadFile(GhFile {
        repo: "secret".into(),
        path: "big.txt".into(),
        start_line: None,
        git_ref: None,
    });
    assert!(query(&client, key, "acme", &unapproved).await.is_err());
    assert!(seen.lock().unwrap().iter().all(|p| p.starts_with("/user/")));

    // Membership found on the second page; the excerpt is clipped.
    let file = |start| {
        ReadFile(GhFile {
            repo: "hoot".into(),
            path: "big.txt".into(),
            start_line: Some(start),
            git_ref: None,
        })
    };
    let excerpt = query(&client, key, "acme", &file(1)).await?.data;
    assert_eq!(excerpt["long_lines_clipped"], true);
    assert_eq!(excerpt["more"], true);
    assert_eq!(excerpt["sha"], "abc");
    let text = excerpt["text"].as_str().unwrap();
    assert!(text.starts_with(&format!("{}\n", "é".repeat(500))));
    assert_eq!(text.lines().count(), 120);
    assert!(text.ends_with("line 120\n"));
    let tail = query(&client, key, "acme", &file(190)).await?.data;
    assert_eq!(tail["more"], false);
    assert_eq!(tail["long_lines_clipped"], false);
    assert_eq!(tail["text"].as_str().unwrap().lines().count(), 11);

    // Patches are removed in Rust, so a large diff still fits the plugin.
    let num = GhNumber {
        repo: "hoot".into(),
        number: 42,
    };
    let files = query(&client, key, "acme", &PullFiles(num)).await?.data;
    assert_eq!(files["files"].as_array().unwrap().len(), 20);
    assert!(!files.to_string().contains("+++"));

    // Near the bound the plugin projects; above it the read fails cleanly.
    let list = GhList {
        repo: "hoot".into(),
        state: None,
    };
    let issues = query(&client, key, "acme", &GhIssues(list.clone())).await?;
    assert_eq!(issues.data["items"].as_array().unwrap().len(), 10);
    assert_eq!(issues.data["possibly_more"], true);
    assert!(issues.data.to_string().len() < 4096);
    let Err(error) = query(&client, key, "acme", &Pulls(list)).await else {
        panic!("oversized response accepted");
    };
    assert_eq!(error.to_string(), "GitHub response too large");
    server.abort();
    Ok(())
}

#[tokio::test]
async fn github_bundle_accepts_input_up_to_the_quickjs_limit() -> Result<()> {
    let read = |padding: usize| {
        json!({"operation":"search","args":{},"results":[
            {"total_count":1,"incomplete_results":false,"items":[{"path":"src/lib.rs"}],"padding":"x".repeat(padding)}
        ]})
    };
    let near = read(2 * 1024 * 1024 - 256);
    assert!(serde_json::to_vec(&near)?.len() <= 2 * 1024 * 1024);
    let step = crate::plugins::run(&PLUGIN, near).await?;
    assert_eq!(step["done"]["data"]["paths"], json!(["src/lib.rs"]));
    assert!(
        crate::plugins::run(&PLUGIN, read(2 * 1024 * 1024))
            .await
            .is_err()
    );
    // The host refuses reads the plugin did not declare.
    assert!(plan("contents_raw", json!({})).await.is_err());
    Ok(())
}

#[test]
fn shrink_drops_hypermedia_and_patches() {
    let mut v = json!([{"filename":"a","patch":"+x","blob_url":"u","url":"u",
        "_links":{"self":"u"},"head":{"repo":{"name":"hoot","html_url":"u"}}}]);
    shrink(&mut v);
    assert_eq!(v, json!([{"filename":"a","head":{"repo":{"name":"hoot"}}}]));
}

#[test]
fn github_handler_ids_stay_stable() {
    // plugins/github/tools.ts binds the public tool names to these IDs.
    // Renaming one breaks that mapping, so change both together.
    let ids: Vec<_> = SPECS.iter().map(|s| s.operation).collect();
    assert_eq!(
        ids,
        [
            "repositories",
            "search",
            "contents",
            "pulls",
            "issues",
            "pull",
            "issue",
            "files",
            "checks"
        ]
    );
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
                (Method::GET, "/repos/acme/hoot/issues/7") => {
                    reads.fetch_add(1, Ordering::SeqCst);
                    json!({"number":7,"title":"Bug","body":"Steps"})
                }
                _ => panic!("unexpected GitHub request"),
            })
        }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let mut client = crate::providers::new(reqwest::Client::builder().no_proxy().build()?);
    client.github_endpoint = Some(format!("http://{}", listener.local_addr()?));
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().fallback(handler))
            .await
            .unwrap()
    });
    let issue = Action::GhIssue(GhNumber {
        repo: "hoot".into(),
        number: 7,
    });
    let app = installation::prepare(&client, "acme", "123", &pem).await?;
    for key in ["Bearer github-test", app.as_str()] {
        revoked.store(false, Ordering::SeqCst);
        let before = reads.load(Ordering::SeqCst);
        assert_eq!(
            query(&client, key, "acme", &issue).await?.data["body"],
            "Steps"
        );
        // The repository leaves the installation before the next call.
        revoked.store(true, Ordering::SeqCst);
        assert!(query(&client, key, "acme", &issue).await.is_err());
        assert_eq!(reads.load(Ordering::SeqCst), before + 1);
        // A restricted path is refused before any request.
        let secret = Action::ReadFile(GhFile {
            repo: "hoot".into(),
            path: "config/.env".into(),
            start_line: None,
            git_ref: None,
        });
        assert!(query(&client, key, "acme", &secret).await.is_err());
    }
    server.abort();
    Ok(())
}
