use super::*;
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;

#[test]
fn plain_memory_edit_is_exact_and_keeps_markdown() {
    let text = "# Plan\n\n- first thing\n- another thing\n";
    assert_eq!(changed(text, Change::Replace("")).unwrap(), "");
    assert_eq!(
        changed(text, Change::Append("### Later\n")).unwrap(),
        format!("{text}### Later\n")
    );
    assert_eq!(
        changed(
            text,
            Change::Edit {
                old: "first thing",
                new: "`first`"
            }
        )
        .unwrap(),
        "# Plan\n\n- `first`\n- another thing\n"
    );
    for (body, old) in [
        ("a🦉a🦉a", "a🦉a"),
        (text, ""),
        (text, "missing"),
        (text, "thing"),
    ] {
        assert_eq!(
            changed(body, Change::Edit { old, new: "" }),
            Err(Error::Conflict)
        );
    }
    assert!(validate("See [the docs](https://example.test/a).").is_ok());
    assert_eq!(
        validate("https://actor:secret@example.test/path"),
        Err(Error::Invalid)
    );
    assert_eq!(validate(&"x".repeat(MAX_BYTES + 1)), Err(Error::Invalid));
}

// Declared noteLinks are display metadata, not a memory filter: a channel
// document keeps a matching URL without checking grants or plugin state.
#[test]
fn plain_memory_keeps_declared_note_links_without_grants() {
    let registry = crate::broker::Registry::bundled();
    let mut checked = 0;
    for declaration in registry.declarations() {
        for template in declaration.note_links.keys() {
            let url: String = template
                .split('/')
                .map(|segment| match segment.split_once('{') {
                    Some((prefix, _)) => format!("{prefix}42"),
                    None => segment.to_owned(),
                })
                .collect::<Vec<_>>()
                .join("/");
            let note = format!("- Tracker: {url}\n");
            assert_eq!(
                changed("", Change::Append(&note)).unwrap(),
                note,
                "{template}"
            );
            checked += 1;
        }
    }
    assert!(checked > 0, "bundled plugins declare note links");
}

async fn request(
    app: &App,
    headers: &HeaderMap,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(path);
    *req.headers_mut().unwrap() = headers.clone();
    req = req.header("content-type", "application/json");
    let body = body.map_or_else(Body::empty, |v| Body::from(v.to_string()));
    let res = crate::web::router(app.clone())
        .oneshot(req.body(body).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 256 * 1024).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn plain_memory_dashboard_lists_empty_documents_without_leaking_channels(
    pool: PgPool,
) -> anyhow::Result<()> {
    let mut app = crate::fixtures::app(pool).await;
    let slack = std::sync::Arc::new(crate::fixtures::FakeSlack::default());
    *slack.channel_members.lock().unwrap() = Some(vec![("C1".into(), "U2".into())]);
    app.slack = slack;
    sqlx::query("UPDATE workspace SET active=true")
        .execute(&app.db)
        .await?;
    sqlx::query("INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode)
        VALUES('T1',1,'C1','Engineering',true,1,'mentions'),('T1',1,'C3','Private',true,2,'mentions')")
        .execute(&app.db).await?;
    let mut headers = crate::auth::test_headers(&app, "U2").await;
    let path = "/api/channels/C1/memory-document";
    let (_, list) = request(&app, &headers, "GET", "/api/memory/channels", None).await;
    assert_eq!(list, json!({"channels":[{"id":"C1","name":"Engineering"}]}));
    let (status, empty) = request(&app, &headers, "GET", path, None).await;
    assert_eq!(status, StatusCode::OK, "{empty}");
    assert_eq!(
        empty,
        json!({"channel":"C1","channel_name":"Engineering","markdown":"","revision":0,"can_edit":true})
    );
    let (status, _) = request(
        &app,
        &headers,
        "GET",
        "/api/channels/C3/memory-document",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let input = json!({"markdown":"# Plan\n\n- Review the initial state.","revision":0});
    let (a, b) = tokio::join!(
        request(&app, &headers, "PUT", path, Some(input.clone())),
        request(&app, &headers, "PUT", path, Some(input.clone())),
    );
    let success = if a.0 == StatusCode::OK {
        assert_eq!(b.0, StatusCode::CONFLICT, "{b:?}");
        a
    } else {
        assert_eq!(a.0, StatusCode::CONFLICT, "{a:?}");
        b
    };
    assert_eq!(success.0, StatusCode::OK, "{success:?}");
    assert_eq!(success.1["markdown"], input["markdown"]);
    assert_eq!(success.1["revision"], 1);
    let row: (i64, Vec<u8>) =
        sqlx::query_as("SELECT revision,sealed_markdown FROM memory_documents")
            .fetch_one(&app.db)
            .await?;
    assert_eq!(row.0, 1);
    assert!(!row.1.windows(4).any(|part| part == b"Plan"));
    // The one save that won is recorded with the member who made it, and
    // without any of the document's text.
    let changes = "/api/channels/C1/memory-changes";
    let (status, history) = request(&app, &headers, "GET", changes, None).await;
    assert_eq!(status, StatusCode::OK, "{history}");
    let at = history["changes"][0]["at"].as_str().unwrap();
    assert!(chrono::DateTime::parse_from_rfc3339(at).is_ok());
    assert_eq!(
        history,
        json!({"channel":"C1","changes":[{"revision":1,"at":at,"actor":"U2","source":"dashboard",
            "kind":"replace","bytes_before":0,"bytes_after":input["markdown"].as_str().unwrap().len()}]})
    );
    let (status, _) = request(
        &app,
        &headers,
        "GET",
        "/api/channels/C3/memory-changes",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    headers.remove("x-csrf-token");
    let (status, _) = request(
        &app,
        &headers,
        "PUT",
        path,
        Some(json!({"markdown":"overwrite","revision":1})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (_, history) = request(&app, &headers, "GET", changes, None).await;
    assert_eq!(history["changes"].as_array().unwrap().len(), 1);
    let (status, doc) = request(&app, &headers, "GET", path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(doc["revision"], 1);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn plain_memory_dm_is_verified_private_and_deduplicated(pool: PgPool) -> anyhow::Result<()> {
    let app = crate::fixtures::app(pool).await;
    sqlx::query("UPDATE workspace SET active=true")
        .execute(&app.db)
        .await?;
    let event = |id: usize, actor: &str, addr: &str, text: &str| crate::Event {
        event_id: format!("Ev{id}"),
        team_id: app.config.team_id.clone(),
        channel: addr.into(),
        root: "100.000001".into(),
        actor: actor.into(),
        ts: format!("10{id}.000001"),
        text: text.into(),
        mention: false,
    };
    let write = event(
        1,
        "U2",
        "D1",
        "Remember # A private preference\n\nI like tea.",
    );
    assert!(
        direct_message(&app, &write)
            .await?
            .unwrap()
            .starts_with("Updated")
    );
    assert!(direct_message(&app, &write).await?.is_none());
    for (id, actor, addr) in [(2, "U1", "D1"), (3, "U2", "D2")] {
        assert!(
            direct_message(&app, &event(id, actor, addr, "Show memory.md"))
                .await?
                .unwrap()
                .contains("empty")
        );
    }
    assert!(
        direct_message(&app, &event(4, "U77", "D1", "Show memory.md"))
            .await?
            .is_none()
    );
    let before = direct_message(&app, &event(5, "U2", "D1", "Show memory.md"))
        .await?
        .unwrap();
    assert_eq!(before.matches("I like tea.").count(), 1);
    assert!(
        direct_message(&app, &event(6, "U2", "D1", "Forget that I like tea."))
            .await?
            .unwrap()
            .starts_with("Updated")
    );
    let after = direct_message(&app, &event(7, "U2", "D1", "Show memory.md"))
        .await?
        .unwrap();
    assert!(after.contains("# A private preference") && !after.contains("I like tea."));
    let revision: i64 = sqlx::query_scalar("SELECT revision FROM memory_documents")
        .fetch_one(&app.db)
        .await?;
    assert_eq!(revision, 2);

    let tail = "\n\nThe end of the private document.";
    let markdown = "x".repeat(MAX_BYTES - tail.len()) + tail;
    let replace = format!("Replace MEMORY.md:\n{markdown}");
    assert!(
        direct_message(&app, &event(8, "U2", "D1", &replace))
            .await?
            .unwrap()
            .starts_with("Updated")
    );
    assert_eq!(
        direct_message(&app, &event(9, "U2", "D1", "Show memory.md")).await?,
        Some(format!("Your private MEMORY.md:\n\n{markdown}"))
    );
    // A private document keeps no record that names its owner.
    let recorded: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_changes")
        .fetch_one(&app.db)
        .await?;
    assert_eq!(recorded, 0);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn plain_memory_history_keeps_only_recent_changes(pool: PgPool) -> anyhow::Result<()> {
    let app = crate::fixtures::app(pool).await;
    sqlx::query("UPDATE workspace SET active=true")
        .execute(&app.db)
        .await?;
    let scope = Scope::channel(&app, "C1").unwrap();
    for revision in 0..HISTORY + 3 {
        let mut tx = app.db.begin().await?;
        let author = Author {
            actor: "U2",
            source: Source::Dashboard,
            kind: "replace",
        };
        let text = format!("Note {revision}");
        scope
            .change_by(
                &app,
                &mut tx,
                revision,
                Change::Replace(&text),
                Some(author),
            )
            .await
            .unwrap();
        tx.commit().await?;
    }
    let kept: (i64, i64, i64) =
        sqlx::query_as("SELECT count(*),min(revision),max(revision) FROM memory_changes")
            .fetch_one(&app.db)
            .await?;
    assert_eq!(kept, (HISTORY, 4, HISTORY + 3));
    Ok(())
}

#[test]
fn project_and_thread_erasure_is_not_a_memory_edit() {
    for text in [
        "forget this project",
        "Forget the project.",
        "please forget this thread",
        "forget our project history",
    ] {
        assert!(!requested(text), "{text}");
    }
    for text in [
        "forget that I prefer short replies",
        "forget the project note in MEMORY.md",
        "remember the project codename is Owl",
    ] {
        assert!(requested(text), "{text}");
    }
}
