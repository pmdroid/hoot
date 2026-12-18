use super::*;
use crate::{auth, web};
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Request},
};
use serde_json::Value;
use std::sync::Arc;
use tower::ServiceExt;

async fn request(app: &App, headers: &HeaderMap, method: &str, path: &str, status: u16) -> Value {
    let uri = if path.starts_with("/api/") {
        path.to_owned()
    } else {
        format!("/api/memory{path}")
    };
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    *req.headers_mut() = headers.clone();
    let response = web::router(app.clone()).oneshot(req).await.unwrap();
    assert_eq!(response.status(), status);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    }
}

async fn seed(app: &App, source: Source, n: u128) {
    let key = source.scope.key(&app.config).unwrap();
    let mut denied = source.clone();
    denied.team_id = "T2".into();
    let version = |revision, markdown: &str, sources| Version {
        origins: vec![],
        revision,
        title: "Checkout ownership".into(),
        markdown: markdown.into(),
        link: None,
        sources,
        updated_at: if revision == 1 {
            "2025-01-01T00:00:00Z"
        } else {
            "2025-01-02T00:00:00Z"
        }
        .parse()
        .unwrap(),
        expires_at: source.expires_at,
    };
    let mut sources = vec![source.clone()];
    if n == 4 {
        sources.push(denied.clone());
    }
    let file = File {
        id: Uuid::from_u128(n),
        path: if n == 1 {
            PATH.into()
        } else {
            format!("private/file-{n}.md")
        },
        learned_at: source.verified_at,
        current: version(
            3,
            "**Checkout** belongs to the synthetic team. [hidden name](https://hidden.example)",
            sources,
        ),
        history: vec![
            version(2, "Restricted revision.", vec![denied]),
            version(1, "Earlier summary.", vec![source.clone()]),
        ],
    };
    let row = crypto::Row::seal(&app.config, &key, &file).unwrap();
    sqlx::query("INSERT INTO note_scopes(scope) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(&key)
        .execute(&app.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO note_files(scope,id,revision,expires_at,sealed) VALUES ($1,$2,$3,$4,$5)",
    )
    .bind(key)
    .bind(row.id)
    .bind(row.revision)
    .bind(row.expires_at)
    .bind(row.sealed)
    .execute(&app.db)
    .await
    .unwrap();
}

#[sqlx::test]
#[ignore = "requires disposable PostgreSQL"]
async fn member_reads(db: PgPool) {
    let (mut app, mut s) = setup(db).await;
    let slack = Arc::new(fixtures::FakeSlack::default());
    app.slack = slack.clone();
    *slack.channel_members.lock().unwrap() =
        Some(vec![("C1".into(), "U2".into()), ("C3".into(), "U3".into())]);
    let owner = auth::admin_headers(&app).await;
    let alice = auth::test_headers(&app, "U2").await;
    let bob = auth::test_headers(&app, "U3").await;
    s.verified_at = "2025-01-01T00:00:00Z".parse().unwrap();
    s.run = Uuid::from_u128(42);
    seed(&app, s.clone(), 1).await;
    seed(
        &app,
        Source {
            scope: scope("C3", 2),
            ..s.clone()
        },
        2,
    )
    .await;
    seed(
        &app,
        Source {
            scope: Scope::Personal {
                sender: "U2".into(),
                account: "private".into(),
            },
            ..s.clone()
        },
        3,
    )
    .await;
    seed(&app, s.clone(), 4).await;
    seed(
        &app,
        Source {
            expires_at: Utc::now() - Duration::days(1),
            ..s.clone()
        },
        5,
    )
    .await;
    // Rolling upgrade: rebuild the seeded legacy envelopes into keyed path
    // lookups and revision rows before the dashboard opens the current file.
    for upgraded in [
        scope("C1", 1),
        scope("C3", 2),
        Scope::Personal {
            sender: "U2".into(),
            account: "private".into(),
        },
    ] {
        rebuild(&app, &upgraded).await.unwrap();
    }
    sqlx::query("INSERT INTO queue_threads(team_id,generation,channel,root,scope_revision) VALUES ('T1',1,'C1','100.000001',1)").execute(&app.db).await.unwrap();
    sqlx::query("INSERT INTO queue_runs(id,team_id,generation,channel,root,scope_revision,actor,ts,text,cutoff,model_revision,model,tools,org,project,project_id,environment,admitted)
        VALUES ($1,'T1',1,'C1','100.000001',1,'U2','100.000001','',1,1,'',true,'','','','',true)")
        .bind(s.run).execute(&app.db).await.unwrap();
    let sample: Value =
        serde_json::from_str(include_str!("../../../tests/fixtures/memory.json")).unwrap();
    let path = format!("/{}", Uuid::from_u128(1));
    let history = format!(
        "{path}/revisions/{}",
        sample["document"]["revisions"][0]["id"].as_str().unwrap()
    );
    request(&app, &HeaderMap::new(), "GET", "", 403).await;
    assert_eq!(request(&app, &alice, "GET", "", 200).await, sample["page"]);
    assert_eq!(
        request(
            &app,
            &alice,
            "GET",
            "?q=Synthetic&topic=services&channel=C1&limit=1",
            200
        )
        .await,
        sample["page"]
    );
    assert_eq!(
        request(&app, &alice, "GET", &path, 200).await,
        sample["document"]
    );
    assert_eq!(
        request(&app, &alice, "GET", &history, 200).await,
        sample["revision"]
    );
    for q in [
        "?q=hidden",
        "?channel=C3",
        "?topic=private",
        "?q=restricted",
    ] {
        assert_eq!(request(&app, &alice, "GET", q, 200).await, sample["empty"]);
    }
    let aggregate = "/api/channels/C1/memory-document";
    let doc = request(&app, &alice, "GET", aggregate, 200).await;
    assert_eq!(doc["channel"], "C1");
    assert_eq!(doc["sections"].as_array().unwrap().len(), 1);
    let named = request(&app, &alice, "GET", "?limit=1&channel_names=true", 200).await;
    assert_eq!(named["channel_names"].as_object().unwrap().len(), 1);
    assert_eq!(named["channel_names"]["C1"], doc["channel_name"]);
    assert!(named["channel_names"].get("C3").is_none());
    let section = &doc["sections"][0];
    assert_eq!(section["id"], Uuid::from_u128(1).to_string());
    assert_eq!(section["markdown"], sample["document"]["markdown"]);
    assert!(section.get("path").is_none() && section.get("history").is_none());
    assert_eq!(doc["truncated"], false);
    for actor in [&owner, &bob] {
        request(&app, actor, "GET", aggregate, 404).await;
    }
    request(&app, &alice, "GET", "/api/channels/D1/memory-document", 404).await;
    let second = request(&app, &bob, "GET", "", 200).await;
    assert_eq!(second["total"], 1);
    assert_eq!(second["items"][0]["channel"], "C3");
    assert_eq!(request(&app, &owner, "GET", "", 200).await, sample["empty"]);
    for user in [&owner, &bob] {
        for url in [&path, &history] {
            assert_eq!(
                request(&app, user, "GET", url, 404).await,
                sample["missing"]
            );
        }
    }
    let mut foreign = app.clone();
    foreign.config = Arc::new(crate::Config {
        team_id: "T2".into(),
        ..fixtures::config()
    });
    seed(
        &foreign,
        Source {
            team_id: "T2".into(),
            ..s.clone()
        },
        6,
    )
    .await;
    let tag = crypto::tag(&app.config, ("dashboard", Uuid::from_u128(1), 2)).unwrap();
    let hidden = Uuid::from_slice(&tag[..16]).unwrap();
    assert_eq!(
        request(
            &app,
            &alice,
            "GET",
            &format!("{path}/revisions/{hidden}"),
            404
        )
        .await,
        sample["missing"]
    );
    for n in 2..=6 {
        assert_eq!(
            request(
                &app,
                &alice,
                "GET",
                &format!("/{}", Uuid::from_u128(n)),
                404
            )
            .await,
            sample["missing"]
        );
    }
    for method in ["PUT", "PATCH", "POST", "DELETE"] {
        for url in ["", &path, &history] {
            request(&app, &owner, method, url, 405).await;
        }
    }
    request(&app, &alice, "GET", "?limit=0", 400).await;
    request(&app, &alice, "GET", "/services%2Fgoembed.md", 404).await;
    seed(&app, s, 7).await;
    let page = request(&app, &alice, "GET", "?offset=1&limit=1", 200).await;
    assert_eq!(page["total"], 2);
    assert_eq!(page["items"][0]["id"], Uuid::from_u128(7).to_string());
    slack
        .channel_members
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .clear();
    assert_eq!(request(&app, &alice, "GET", "", 200).await, sample["empty"]);
    request(&app, &alice, "GET", &history, 404).await;
    *slack.channel_members.lock().unwrap() = None;
    sqlx::query("UPDATE channel_grants SET approved=false WHERE channel='C1'")
        .execute(&app.db)
        .await
        .unwrap();
    request(&app, &alice, "GET", &path, 404).await;
    request(&app, &alice, "GET", &history, 404).await;
}
