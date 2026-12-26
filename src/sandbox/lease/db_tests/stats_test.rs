//! The admin page's view of running VMs: who may read it, what the owning
//! process reports and what a host that went away looks like.
use super::*;
use crate::{auth, sandbox::stats::Measured};
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn view(app: &App, headers: &HeaderMap) -> Result<(StatusCode, Value)> {
    let mut request = Request::get("/api/workspace/sandboxes").body(Body::empty())?;
    request.headers_mut().extend(headers.clone());
    let response = crate::web::router(app.clone()).oneshot(request).await?;
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 20).await?;
    Ok((status, serde_json::from_slice(&body).unwrap_or(Value::Null)))
}

/// The page once `ready` accepts its first VM.
async fn until(app: &App, admin: &HeaderMap, ready: impl Fn(&Value) -> bool) -> Result<Value> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let (status, page) = view(app, admin).await?;
            anyhow::ensure!(status == StatusCode::OK, "{page}");
            if ready(&page["sandboxes"][0]) {
                return Ok(page);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn admins_see_every_running_vm_and_what_it_uses(db: sqlx::PgPool) -> Result<()> {
    let app = setup(db).await?;
    toggle(&app, true).await?;
    let admin = auth::admin_headers(&app).await;
    let (_, empty) = view(&app, &admin).await?;
    assert_eq!(empty, json!({"sandboxes": [], "truncated": false}));

    let fake = Arc::new(Fake::default());
    *fake.measured.lock().unwrap() = Some(Measured {
        vcpus: 2,
        cpu_usec: Some(1_000_000),
        memory_bytes: Some(700 << 20),
        memory_limit_bytes: 2304 << 20,
        disk_bytes: None,
        disk_limit_bytes: 8 << 30,
    });
    recycle::keep(
        &app,
        &fake,
        Duration::from_millis(50),
        Duration::from_secs(5),
    );
    let job = claim(&app, "800.000001").await?;
    let session = open(&app, &fake, &job).await.unwrap();

    // Members and signed-out visitors learn nothing.
    let member = auth::test_headers(&app, "U2").await;
    let (status, body) = view(&app, &member).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.get("sandboxes").is_none());
    let (status, body) = view(&app, &HeaderMap::new()).await?;
    assert!(status.is_client_error(), "{status}");
    assert!(body.get("sandboxes").is_none());

    let page = until(&app, &admin, |vm| vm["cpu_percent"].is_number()).await?;
    let vm = &page["sandboxes"][0];
    for (key, expected) in [
        ("id", json!(session.id())),
        ("host", json!(HOST)),
        ("channel", json!("C1")),
        ("channel_name", json!("one")),
        ("actor", json!(job.actor)),
        ("kind", json!("chat")),
        ("mode", json!("scratch")),
        ("state", json!("running")),
        ("reporting", json!(true)),
        ("idle_left_ms", Value::Null),
        ("vcpus", json!(2)),
        ("cpu_percent", json!(0.0)),
        ("memory_bytes", json!(700 << 20)),
        ("memory_limit_bytes", json!(2304_u64 << 20)),
        // What the host cannot measure is not made up.
        ("disk_bytes", Value::Null),
        ("disk_limit_bytes", json!(8_u64 << 30)),
    ] {
        assert_eq!(vm[key], expected, "{key}");
    }
    let left = vm["left_ms"].as_i64().unwrap();
    assert!((1..=60_000).contains(&left), "{left}");

    // Stopped VMs leave the page.
    assert!(session.close().await);
    assert_eq!(view(&app, &admin).await?.1["sandboxes"], json!([]));
    Ok(())
}

/// Any process can serve the page. One whose host went away left its last
/// figures in the row, and they must not look current.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_vm_whose_host_went_away_is_not_reporting(db: sqlx::PgPool) -> Result<()> {
    let app = setup(db).await?;
    toggle(&app, true).await?;
    let admin = auth::admin_headers(&app).await;
    let fake = Arc::new(Fake::default());
    let job = claim(&app, "801.000001").await?;
    let session = open(&app, &fake, &job).await.unwrap();
    let other = App {
        vms: Arc::default(),
        ..app.clone()
    };
    // No sample yet, but it only just started.
    let (_, page) = view(&other, &admin).await?;
    assert_eq!(page["sandboxes"][0]["reporting"], true);
    assert_eq!(page["sandboxes"][0]["left_ms"], Value::Null);

    crate::sandbox::stats::Sampler::default()
        .publish(&app, &*fake)
        .await;
    let (_, page) = view(&other, &admin).await?;
    assert!(page["sandboxes"][0]["left_ms"].is_i64());
    sqlx::query("UPDATE sandbox_vms SET stats_at=stats_at-interval '2 minutes'")
        .execute(&app.db)
        .await?;
    let (_, page) = view(&other, &admin).await?;
    assert_eq!(page["sandboxes"][0]["id"], json!(session.id()));
    assert_eq!(page["sandboxes"][0]["reporting"], false);
    assert_eq!(page["sandboxes"][0]["left_ms"], Value::Null);
    Ok(())
}
