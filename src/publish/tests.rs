use super::*;
use crate::sandbox::seed::{Binding, DiskId, JobKind, Target};
use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

const BASE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const TREE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const COMMIT: &str = "cccccccccccccccccccccccccccccccccccccccc";
const REPO: &str = "owner/repo";
const TITLE: &str = "Improve the greeting";
const BODY: &str = "Ask @octocat or `@types/node`.\r\n\nPart of PAS-1";

fn changes() -> (Tree, Binding, Patch) {
    let baseline = Tree {
        nodes: BTreeMap::from([(
            "old.txt".to_owned(),
            Node::File {
                executable: false,
                content: b"before\n".to_vec(),
            },
        )]),
    };
    let manifest = baseline.manifest();
    let binding = Binding {
        job: Uuid::new_v4(),
        kind: JobKind::Interactive,
        disk: DiskId(Uuid::new_v4()),
        target: Target {
            provider: "github_code".into(),
            repository: REPO.into(),
            connection: "shared".into(),
            connection_revision: 1,
            connection_digest: "read".into(),
            policy_revision: 1,
        },
        commit: BASE.into(),
        archive_sha256: String::new(),
        manifest_digest: manifest.digest(),
        manifest,
        guidance: Default::default(),
    };
    let patch = Patch {
        format: verify::FORMAT,
        base: verify::Base {
            commit: BASE.into(),
            manifest_digest: binding.manifest_digest.clone(),
        },
        ops: vec![
            Op::Add {
                path: "hello.md".into(),
                new: verify::Content::Text {
                    executable: false,
                    text: "hello\n".into(),
                },
            },
            Op::Rename {
                from: "old.txt".into(),
                path: "new.txt".into(),
                old_mode: tree::MODE_FILE,
                sha256: tree::sha256(b"before\n"),
                mode: tree::MODE_EXECUTABLE,
            },
        ],
    };
    (baseline, binding, patch)
}

#[test]
fn check_both_sides_of_renames_and_reapply_to_a_clean_tree() {
    let (mut tree, binding, patch) = changes();
    for protected in [
        ".GiTHuB/workflows/run.yml",
        ".circleci/config.yml",
        "a/.git/hooks/run",
        "Jenkinsfile",
        ".buildkite/test",
    ] {
        for source in [true, false] {
            let mut changed = patch.clone();
            let Op::Rename { from, path, .. } = &mut changed.ops[1] else {
                unreachable!()
            };
            *(if source { from } else { path }) = protected.into();
            assert!(check_patch(&changed).is_err());
            assert!(entries(&changed, &tree, &binding).is_err());
        }
    }
    tree.nodes.clear();
    assert!(entries(&patch, &tree, &binding).is_err());
}

#[derive(Default)]
struct Provider {
    writes: Vec<(String, Value)>,
    head: Option<String>,
    pr: Option<Value>,
    // Lose the first POST /pulls before it commits, then the retry's
    // response after it commits. No other operation should be repeated.
    lose_first_pr: bool,
    diverge: bool,
}

type Shared = Arc<Mutex<Provider>>;
async fn route(
    State(state): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, Json<Value>) {
    assert_eq!(headers["authorization"], "Bearer fixture_repository_token");
    if uri.path() == "/user" {
        return (StatusCode::OK, Json(json!({"login":"token-owner"})));
    }
    let path = uri.path().strip_prefix("/repos/owner/repo").unwrap();
    let mut state = state.lock().unwrap();
    if method == Method::GET {
        let data = match path {
            "/labels" => json!([{"name":"bug"},{"name":"area:ui"}]),
            "" => json!({"full_name":REPO,"id":7,"permissions":{"push":true},
                "default_branch":"main","disabled":false,"archived":false}),
            "/git/ref/heads/main" => {
                json!({"ref":"refs/heads/main","object":{"type":"commit","sha":BASE}})
            }
            p if p.starts_with("/git/ref/heads/hoot/") => {
                if state.head.is_none() {
                    return (StatusCode::NOT_FOUND, Json(Value::Null));
                }
                json!({"ref":p.strip_prefix("/git/ref/").map(|suffix|format!("refs/{suffix}")),"object":{"type":"commit","sha":state.head}})
            }
            p if p == format!("/git/commits/{BASE}") => json!({"sha":BASE,"tree":{"sha":BASE}}),
            "/pulls" => {
                assert!(uri.query().unwrap().contains("state=all"));
                json!(state.pr.iter().collect::<Vec<_>>())
            }
            _ => panic!("unexpected read {path}"),
        };
        return (StatusCode::OK, Json(data));
    }
    assert_eq!(method, Method::POST);
    let payload: Value = serde_json::from_slice(&body).unwrap();
    state.writes.push((path.into(), payload.clone()));
    let created = match path {
        "/git/trees" => json!({"sha": TREE}),
        "/git/commits" => {
            json!({"sha":COMMIT,"parents":[{"sha":BASE}],"tree":{"sha":TREE},"message":payload["message"]})
        }
        "/git/refs" => {
            assert!(state.head.is_none());
            state.head = Some(if state.diverge { BASE } else { COMMIT }.into());
            return (StatusCode::BAD_GATEWAY, Json(Value::Null));
        }
        "/pulls" => {
            if !std::mem::take(&mut state.lose_first_pr) {
                assert!(state.pr.is_none());
                state.pr = Some(json!({
                    "number":19,"state":"open","title":payload["title"],"body":payload["body"],
                    "head":{"repo":{"id":7},"ref":payload["head"],"sha":state.head},
                    "base":{"repo":{"id":7},"ref":payload["base"],"sha":BASE}
                }));
            }
            return (StatusCode::BAD_GATEWAY, Json(Value::Null));
        }
        "/issues/19/labels" => {
            return (StatusCode::OK, Json(json!([])));
        }
        "/issues/19/assignees" => {
            let known: Vec<_> = payload["assignees"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|login| *login != "stranger")
                .map(|login| json!({"login":login}))
                .collect();
            json!({"assignees":known})
        }
        _ => panic!("unexpected write {path}"),
    };
    (StatusCode::CREATED, Json(created))
}

pub(crate) async fn connect(app: &mut App) -> impl Fn() -> usize + use<> {
    let state = Shared::default();
    let url = mock(state.clone()).await;
    app.broker_endpoint = Some(url.strip_suffix("/repos/owner/repo").unwrap().to_owned());
    move || state.lock().unwrap().writes.len()
}

async fn mock(state: Shared) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().fallback(route).with_state(state);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("{origin}/repos/{REPO}")
}

#[tokio::test]
async fn one_commit_branch_and_pr_even_when_both_responses_are_lost() -> Result<()> {
    for lose_first_pr in [false, true] {
        let state = Arc::new(Mutex::new(Provider {
            lose_first_pr,
            ..Default::default()
        }));
        let api = github::Client {
            scope: github::Scope::Mock { allowed: true },
            http: &reqwest::Client::new(),
            token: zeroize::Zeroizing::new("fixture_repository_token".into()),
            repository: REPO,
            endpoint: mock(state.clone()).await,
        };
        let name = branch(Uuid::nil());
        let review = github::Review {
            id: Uuid::nil(),
            repository_id: 7,
            base: BASE,
            target: "main",
            branch: &name,
            title: TITLE,
            body: BODY,
            requester: None,
        };
        let (tree, binding, patch) = changes();
        let updates = entries(&patch, &tree, &binding)?;
        let commit = api.prepare(&review, updates).await?;
        assert_eq!(api.open(&review, &commit).await?, 19);
        // Reconciliation after PR submission is read-only.
        assert_eq!(api.open(&review, &commit).await?, 19);
        let provider = state.lock().unwrap();
        let writes = &provider.writes;
        assert_eq!(writes.len(), 4 + usize::from(lose_first_pr));
        assert_eq!(
            writes[0].1,
            json!({"base_tree":BASE,"tree":[
                {"path":"hello.md","mode":"100644","type":"blob","content":"hello\n"},
                {"path":"old.txt","mode":"100644","type":"blob","sha":null},
                {"path":"new.txt","mode":"100755","type":"blob","content":"before\n"}
            ]})
        );
        assert_eq!(writes[1].1["parents"], json!([BASE]));
        assert_eq!(writes[1].1["tree"], TREE);
        assert_eq!(
            writes[2].1,
            json!({"ref":format!("refs/heads/{name}"),"sha":COMMIT})
        );
        assert_eq!(writes[3].1["title"], TITLE);
        assert_eq!(writes[3].1["base"], "main");
        assert_eq!(writes[3].1["head"], name);
        assert_eq!(
            writes[3].1["body"],
            format!(
                "Ask @\u{200b}octocat or `@types/node`.\n\nPart of PAS-1\n\n\
                 Written by Hoot, an AI agent, for a request in Slack.\n\n\
                 <!-- hoot-proposal:{} -->",
                Uuid::nil()
            )
        );
    }
    Ok(())
}

#[tokio::test]
async fn labels_must_exist_and_the_token_owner_is_assigned_by_default() -> Result<()> {
    let state = Shared::default();
    let api = github::Client {
        scope: github::Scope::Mock { allowed: true },
        http: &reqwest::Client::new(),
        token: zeroize::Zeroizing::new("fixture_repository_token".into()),
        repository: REPO,
        endpoint: mock(state.clone()).await,
    };
    let names = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    api.known_labels(&names(&["BUG"])).await?;
    let refused = api.known_labels(&names(&["bug", "nope"])).await;
    assert_eq!(
        refused.unwrap_err().to_string(),
        "unknown label nope; this repository has: bug, area:ui"
    );
    assert_eq!(api.tag(19, &names(&["bug"]), &[]).await, None);
    assert_eq!(
        state.lock().unwrap().writes,
        [
            ("/issues/19/labels".to_owned(), json!({"labels":["bug"]})),
            (
                "/issues/19/assignees".to_owned(),
                json!({"assignees":["token-owner"]})
            ),
        ]
    );
    assert_eq!(
        api.tag(19, &[], &names(&["stranger"])).await.as_deref(),
        Some("GitHub did not assign stranger.")
    );
    Ok(())
}

#[tokio::test]
async fn changed_base_revocation_and_divergent_refs_fail_closed() -> Result<()> {
    let state = Arc::new(Mutex::new(Provider {
        diverge: true,
        ..Default::default()
    }));
    let mut api = github::Client {
        scope: github::Scope::Mock { allowed: true },
        http: &reqwest::Client::new(),
        token: zeroize::Zeroizing::new("fixture_repository_token".into()),
        repository: REPO,
        endpoint: mock(state.clone()).await,
    };
    let name = branch(Uuid::nil());
    let mut review = github::Review {
        id: Uuid::nil(),
        repository_id: 7,
        base: COMMIT,
        target: "main",
        branch: &name,
        title: TITLE,
        body: BODY,
        requester: None,
    };
    assert!(conflict(&api.open(&review, COMMIT).await.unwrap_err()));
    review.base = BASE;
    api.scope = github::Scope::Mock { allowed: false };
    assert!(api.open(&review, COMMIT).await.is_err());
    assert!(state.lock().unwrap().writes.is_empty());
    api.scope = github::Scope::Mock { allowed: true };
    assert!(conflict(&api.open(&review, COMMIT).await.unwrap_err()));
    assert_eq!(state.lock().unwrap().writes.len(), 1);
    // No retry can force-update the unrelated branch or open a PR for it.
    assert!(api.open(&review, COMMIT).await.is_err());
    assert_eq!(state.lock().unwrap().writes.len(), 1);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_callbacks_cannot_publish_twice(db: sqlx::PgPool) -> Result<()> {
    let id = Uuid::new_v4();
    let name = branch(id);
    let review = github::Review {
        id,
        repository_id: 7,
        base: BASE,
        target: "main",
        branch: &name,
        title: TITLE,
        body: BODY,
        requester: None,
    };
    let result = Uuid::new_v4();
    let digest = changes().2.digest()?;
    let (a, b) = tokio::join!(
        claim(&db, &review, result, Uuid::new_v4(), &digest),
        claim(&db, &review, result, Uuid::new_v4(), &digest)
    );
    assert_ne!(a.is_ok(), b.is_ok());
    assert!(
        claim(&db, &review, result, Uuid::new_v4(), &digest)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn a_pushed_branch_opens_one_pull_request_against_the_default_branch() -> Result<()> {
    let state = Shared::default();
    let api = github::Client {
        scope: github::Scope::Mock { allowed: true },
        http: &reqwest::Client::new(),
        token: zeroize::Zeroizing::new("fixture_repository_token".into()),
        repository: REPO,
        endpoint: mock(state.clone()).await,
    };
    assert!(
        api.open_branch(Uuid::nil(), "hoot/typo", TITLE, BODY, None)
            .await
            .is_err()
    );
    assert!(
        api.open_branch(Uuid::nil(), "main", TITLE, BODY, Some("Ada @x [L](u)\nB"))
            .await
            .is_err()
    );
    state.lock().unwrap().head = Some(COMMIT.into());
    for _ in 0..2 {
        assert_eq!(
            api.open_branch(
                Uuid::nil(),
                "hoot/typo",
                TITLE,
                BODY,
                Some("Ada @x [L](u)\nB")
            )
            .await?,
            19
        );
    }
    let provider = state.lock().unwrap();
    assert_eq!(provider.writes.len(), 1);
    assert_eq!(provider.writes[0].1["head"], "hoot/typo");
    assert_eq!(provider.writes[0].1["base"], "main");
    let body = provider.writes[0].1["body"].as_str().unwrap();
    assert!(
        body.contains("for a request by Ada x LuB in Slack."),
        "{body}"
    );
    Ok(())
}
