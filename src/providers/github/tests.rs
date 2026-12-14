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
    let row = json!({"number":42,"title":"Fix","state":"open","head":{"sha":"abcdef"},"body":"body","private":"omit"});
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
            json!([{"filename":"src/lib.rs","changes":5,"patch":"omit"}])
        }
        "/repos/acme/hoot/commits/abcdef/check-runs" => {
            json!({"check_runs":[{"name":"test","status":"completed","conclusion":"success"}]})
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
        (GhIssue(num), "body"),
    ] {
        let result = query(&client, key, "acme", &action).await?.data.to_string();
        assert!(result.contains(expected) && !result.contains("omit"));
    }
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
