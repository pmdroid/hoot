//! Real Axum, PostgreSQL, HTTP and WebSockets over the same byte stream
//! used by virtio. The fixture replaces only the VM and Slack identity.
use super::*;
use crate::sandbox::preview::{Grant, Manager};
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
    response::Response,
};
use futures_util::{SinkExt, StreamExt};
use hoot_sandbox_protocol::{
    OperationId,
    preview::{self, Link},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
use tower::ServiceExt;

fn cookie(response: &Response, key: &str) -> String {
    let value = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|s| s.starts_with(key))
        .unwrap();
    for attr in ["Secure", "Path=/", "HttpOnly", "SameSite=Lax"] {
        assert!(value.contains(attr))
    }
    assert!(!value.contains("Domain"));
    value.split(';').next().unwrap().into()
}

async fn request(app: &App, host: &str, path: &str, cookie: &str) -> Response {
    crate::web::router(app.clone())
        .oneshot(
            Request::builder()
                .uri(path)
                .header("Host", host)
                .header("X-Forwarded-Proto", "https")
                .header("Cookie", cookie)
                .header("Authorization", "Bearer secret")
                .header("X-Forwarded-For", "hidden")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn login(app: &App, host: &str) -> Result<String> {
    let redirect = request(app, host, "/", "__Host-fake=bad").await;
    assert_eq!(redirect.status(), StatusCode::SEE_OTHER);
    let challenge = cookie(&redirect, "__Host-hoot-preview-login=");
    let login = url::Url::parse(redirect.headers()["location"].to_str()?)?;
    let nonce = app
        .previews
        .nonce(&login.query_pairs().next().unwrap().1)
        .unwrap();
    assert!(app.previews.ticket(app, &nonce, "T2", "U1").await.is_none());
    assert!(app.previews.ticket(app, &nonce, "T1", "U3").await.is_none());
    let url = app.previews.ticket(app, &nonce, "T1", "U1").await.unwrap();
    let path = url.strip_prefix(&format!("https://{host}")).unwrap();
    let authenticated = request(app, host, path, &challenge).await;
    assert_eq!(
        request(app, host, path, &challenge).await.status(),
        StatusCode::FORBIDDEN
    );
    Ok(cookie(&authenticated, "__Host-hoot-preview="))
}

async fn demo() -> Result<Link> {
    let (host, mut guest) = tokio::io::duplex(16384);
    tokio::spawn(async move {
        let (op, port) = preview::registration(&mut guest).await.unwrap();
        assert_eq!((op.as_str(), port), ("demo", 3000));
        let mut n = 0;
        let _ = preview::serve(
            guest,
            || true,
            move |stream| {
                n += 1;
                tokio::spawn(demo_connection(stream, n == 1));
                true
            },
        )
        .await;
    });
    Ok(Link::connect(host, &OperationId::new("demo").unwrap(), 3000).await?)
}

async fn demo_connection(mut stream: preview::Stream, http: bool) {
    if http {
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n") {
            bytes.push(stream.read_u8().await.unwrap());
        }
        let text = String::from_utf8(bytes).unwrap().to_lowercase();
        assert!(text.starts_with("get /api/session http/1.1"));
        for name in ["authorization", "cookie", "forwarded", "secret", "ticket"] {
            assert!(!text.contains(name))
        }
        let response = concat!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n",
            "Set-Cookie: bad=1\r\nAccess-Control-Allow-Origin: *\r\n",
            "Content-Length: 4\r\n\r\ndemo"
        );
        stream.write_all(response.as_bytes()).await.unwrap();
        stream.shutdown().await.unwrap();
    } else {
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        while let Some(Ok(msg)) = socket.next().await {
            if socket.send(msg).await.is_err() {
                break;
            }
        }
    }
}

async fn publish(
    app: &App,
    fake: &Arc<Fake>,
    root: &str,
    lifetime: Duration,
) -> Result<(Job, Uuid, String)> {
    let job = claim(app, root).await?;
    let mut session = open(app, fake, &job).await.unwrap();
    let vm = session.id();
    let (mut tunnel, mut closed) = tokio::sync::oneshot::channel::<()>();
    session.tunnels.spawn(async move { tunnel.closed().await });
    assert_eq!(
        closed.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    );
    let grant = Grant::prepare(
        app,
        &job,
        &mut session,
        revision(app).await?,
        demo().await?,
        lifetime,
    )
    .await?;
    assert_eq!(
        closed.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Closed)
    );
    assert!(session.tunnels.is_empty());
    let url = grant.publish(app.clone(), session);
    sqlx::query(
        "UPDATE queue_runs SET stage='sent',answer=$2,reply_seq=2,reply_ts='500.000002',
        lease_until=NULL,token=NULL WHERE id=$1",
    )
    .bind(job.id)
    .bind(&url)
    .execute(&app.db)
    .await?;
    Ok((job, vm, url::Url::parse(&url)?.host_str().unwrap().into()))
}

async fn configured(db: sqlx::PgPool) -> Result<(App, Arc<Fake>, Arc<FakeSlack>)> {
    let mut app = setup(db).await?;
    let slack = Arc::new(FakeSlack::default());
    *slack.channel_members.lock().unwrap() =
        Some(vec![("C1".into(), "U1".into()), ("C1".into(), "U2".into())]);
    app.slack = slack.clone();
    app.previews = Arc::new(Manager::new(
        &app.config.public_url,
        "demo.example.net".into(),
    )?);
    toggle(&app, true).await?;
    sqlx::query("UPDATE channel_settings SET sandbox_previews=true")
        .execute(&app.db)
        .await?;
    Ok((app, Arc::new(Fake::default()), slack))
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn private_preview_after_delivery_and_revoked_socket(db: sqlx::PgPool) -> Result<()> {
    let (app, fake, _) = configured(db).await?;
    let (_, vm, host) = publish(&app, &fake, "501.000001", TIMING.lifetime).await?;
    let session = login(&app, &host).await?;
    let r = request(
        &app,
        &host,
        "/api/session",
        &format!("parent=bad; {session}; dashboard=secret"),
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert!(!r.headers().contains_key("set-cookie"));
    assert!(!r.headers().contains_key("access-control-allow-origin"));
    assert_eq!(to_bytes(r.into_body(), 100).await?, "demo");
    let (_, _, other) = publish(&app, &fake, "502.000001", TIMING.lifetime).await?;
    assert_eq!(
        request(&app, &other, "/api/session", &session)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let mut cold = app.clone();
    cold.previews = Arc::new(Manager::new(
        &app.config.public_url,
        "demo.example.net".into(),
    )?);
    assert_eq!(
        request(&cold, &host, "/", &session).await.status(),
        StatusCode::GONE
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let router = crate::web::router(app.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut req = format!("ws://{addr}/updates").into_client_request()?;
    for (key, value) in [
        ("host", host.clone()),
        ("origin", format!("https://{host}")),
        ("cookie", session.clone()),
        ("x-forwarded-proto", "https".into()),
    ] {
        req.headers_mut().insert(key, value.parse()?);
    }
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await?;
    ws.send(Message::text("update")).await?;
    assert_eq!(
        timeout(Duration::from_secs(3), ws.next()).await?.unwrap()?,
        Message::text("update")
    );
    toggle(&app, false).await?;
    assert!(
        timeout(Duration::from_secs(6), ws.next())
            .await?
            .is_none_or(|r| r.is_err())
    );
    // Connections are cut off immediately, before the asynchronous VM
    // shutdown has confirmed that it released the reservation.
    timeout(Duration::from_secs(3), async {
        while fake.holds(vm) || vm_state(&app, vm).await.unwrap() != "stopped" {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    assert_eq!(
        request(&app, &host, "/", &session).await.status(),
        StatusCode::GONE
    );
    server.abort();
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn preview_deadline_reclaim_and_failed_refresh(db: sqlx::PgPool) -> Result<()> {
    let (app, fake, slack) = configured(db).await?;
    let (mut job, vm, host) = publish(&app, &fake, "503.000001", TIMING.lifetime).await?;
    job.id = Uuid::new_v4();
    app.previews.release(&job).await?;
    assert!(!fake.holds(vm));
    assert_eq!(
        request(&app, &host, "/", "").await.status(),
        StatusCode::GONE
    );
    let (_, vm, host) = publish(&app, &fake, "504.000001", Duration::from_secs(1)).await?;
    timeout(Duration::from_secs(4), async {
        while fake.holds(vm) {
            let _ = request(&app, &host, "/", "").await;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await?;
    let (_, vm, host) = publish(&app, &fake, "505.000001", TIMING.lifetime).await?;
    let session = login(&app, &host).await?;
    slack.offline.store(true, Ordering::Relaxed);
    app.previews.expire_members();
    assert_eq!(
        request(&app, &host, "/", &session).await.status(),
        StatusCode::GONE
    );
    timeout(Duration::from_secs(3), async {
        while fake.holds(vm) {
            tokio::time::sleep(Duration::from_millis(10)).await
        }
    })
    .await?;
    Ok(())
}
