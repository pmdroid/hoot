//! Previews on the ports of one Tailscale name that the dashboard shares.
use super::*;

const NAME: &str = "hoot.tail1234.ts.net";

async fn tailnet(db: sqlx::PgPool, ports: &str) -> Result<(App, Arc<Fake>)> {
    let (mut app, fake, _) = configured(db).await?;
    Arc::get_mut(&mut app.config).unwrap().public_url = format!("https://{NAME}");
    app.previews = Arc::new(Manager::tailnet(&app.config.public_url, None, Some(ports))?);
    Ok((app, fake))
}

/// Publishes a preview and returns its job, authority and opening path.
async fn on_port(app: &App, fake: &Arc<Fake>, root: &str) -> Result<(Job, String, String)> {
    let (job, _, _) = publish(app, fake, root, TIMING.lifetime).await?;
    let answer: String = sqlx::query_scalar("SELECT answer FROM queue_runs WHERE id=$1")
        .bind(job.id)
        .fetch_one(&app.db)
        .await?;
    let url = url::Url::parse(&answer)?;
    let authority = format!("{NAME}:{}", url.port().unwrap());
    Ok((job, authority, url.path().into()))
}

async fn status(app: &App, host: &str, path: &str, cookie: &str) -> StatusCode {
    request(app, host, path, cookie).await.status()
}

async fn sign_in(app: &App, authority: &str, open: &str) -> Result<String> {
    let port = authority.rsplit(':').next().unwrap();
    let redirect = request(app, authority, open, "").await;
    assert_eq!(redirect.status(), StatusCode::SEE_OTHER);
    let challenge = cookie(&redirect, &format!("__Host-hoot-preview-login-{port}="));
    let login = url::Url::parse(redirect.headers()["location"].to_str()?)?;
    let nonce = app
        .previews
        .nonce(&login.query_pairs().next().unwrap().1)
        .unwrap();
    let url = app.previews.ticket(app, &nonce, "T1", "U1").await.unwrap();
    let path = url.strip_prefix(&format!("https://{authority}")).unwrap();
    let signed_in = request(app, authority, path, &challenge).await;
    assert_eq!(signed_in.headers()["location"], "/");
    assert_eq!(
        signed_in.headers()["clear-site-data"],
        "\"cache\", \"storage\""
    );
    Ok(cookie(&signed_in, &format!("__Host-hoot-preview-{port}=")))
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn each_port_has_its_own_preview_and_sign_in(db: sqlx::PgPool) -> Result<()> {
    let (app, fake) = tailnet(db, "9000,9001").await?;
    let (_, one, open_one) = on_port(&app, &fake, "601.000001").await?;
    assert!(!app.previews.full());
    let (_, two, open_two) = on_port(&app, &fake, "602.000001").await?;
    assert_eq!(
        (one.as_str(), two.as_str()),
        (&*format!("{NAME}:9000"), &*format!("{NAME}:9001"))
    );

    // Every port is taken, so another preview fails instead of sharing one.
    assert!(app.previews.full());
    let third = claim(&app, "603.000001").await?;
    let mut session = open(&app, &fake, &third).await.unwrap();
    let (link, revision) = (demo().await?, revision(&app).await?);
    assert!(
        Grant::prepare(&app, &third, &mut session, revision, link, TIMING.lifetime)
            .await
            .is_err()
    );
    session.close().await;

    // Only the link in Slack starts a sign-in, and only on its own port.
    assert_eq!(status(&app, &one, "/", "").await, StatusCode::FORBIDDEN);
    assert_eq!(status(&app, &one, &open_two, "").await, StatusCode::GONE);
    let session_one = sign_in(&app, &one, &open_one).await?;
    let session_two = sign_in(&app, &two, &open_two).await?;

    // The browser sends both cookies to both ports.
    let both = format!("{session_one}; {session_two}");
    let again = request(&app, &one, &open_one, &both).await;
    assert_eq!(again.headers()["location"], "/");
    for (authority, session) in [(&one, &session_two), (&two, &session_one)] {
        let path = "/api/session";
        assert_eq!(
            status(&app, authority, path, session).await,
            StatusCode::FORBIDDEN
        );
        let page = request(&app, authority, path, &both).await;
        assert_eq!(page.status(), StatusCode::OK);
        assert_eq!(to_bytes(page.into_body(), 100).await?, "demo");
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_reused_port_never_opens_through_the_old_link(db: sqlx::PgPool) -> Result<()> {
    let (app, fake) = tailnet(db, "9000").await?;
    let (job, port, old) = on_port(&app, &fake, "611.000001").await?;
    let session = sign_in(&app, &port, &old).await?;
    let mut next = Binding::new(&job, HOST, Mode::Scratch, None).unwrap();
    next.run_id = Uuid::new_v4();
    app.previews.release(&next).await?;
    assert_eq!(status(&app, &port, &old, &session).await, StatusCode::GONE);
    timeout(Duration::from_secs(3), async {
        while app.previews.full() {
            tokio::time::sleep(Duration::from_millis(10)).await
        }
    })
    .await?;

    let (_, reused, new) = on_port(&app, &fake, "612.000001").await?;
    assert_eq!(reused, port);
    assert_eq!(status(&app, &port, &old, &session).await, StatusCode::GONE);
    // The old session's cookie has the same name and still opens nothing.
    assert_eq!(
        status(&app, &port, "/", &session).await,
        StatusCode::FORBIDDEN
    );
    assert_ne!(sign_in(&app, &port, &new).await?, session);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_port_carries_websockets_and_refuses_funnel(db: sqlx::PgPool) -> Result<()> {
    let (app, fake) = tailnet(db, "9000,9001").await?;
    let (_, port, open) = on_port(&app, &fake, "621.000001").await?;
    let session = sign_in(&app, &port, &open).await?;
    assert_eq!(
        status(&app, &port, "/api/session", &session).await,
        StatusCode::OK
    );

    for (host, expected) in [
        (format!("{NAME}:9001"), StatusCode::GONE),
        (format!("{NAME}:9002"), StatusCode::MISDIRECTED_REQUEST),
        (
            "other.tail1234.ts.net:9000".into(),
            StatusCode::MISDIRECTED_REQUEST,
        ),
    ] {
        assert_eq!(
            status(&app, &host, &open, &session).await,
            expected,
            "{host}"
        );
    }
    let send = async |host: &str, path: &str, headers: &[(&str, &str)]| {
        let mut req = Request::builder()
            .uri(path)
            .header("host", host)
            .header("x-forwarded-proto", "https")
            .header("cookie", &session);
        for (key, value) in headers {
            req = req.header(*key, *value);
        }
        let req = req.body(Body::empty()).unwrap();
        let router = crate::web::router(app.clone());
        router.oneshot(req).await.unwrap().status()
    };
    assert_eq!(
        send(&port, &open, &[("tailscale-funnel-request", "?1")]).await,
        StatusCode::FORBIDDEN
    );

    // The dashboard keeps its name and refuses its preview neighbours.
    let own = send(NAME, "/api/session", &[("sec-fetch-site", "same-origin")]).await;
    assert_ne!(own, StatusCode::FORBIDDEN);
    let origin = format!("https://{port}");
    for headers in [("origin", origin.as_str()), ("sec-fetch-site", "same-site")] {
        assert_eq!(
            send(NAME, "/api/session", &[headers]).await,
            StatusCode::FORBIDDEN
        );
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let router = crate::web::router(app.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut req = format!("ws://{addr}/updates").into_client_request()?;
    for (key, value) in [
        ("host", port.as_str()),
        ("origin", &origin),
        ("cookie", &session),
        ("x-forwarded-proto", "https"),
    ] {
        req.headers_mut().insert(key, value.parse()?);
    }
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await?;
    ws.send(Message::text("update")).await?;
    assert_eq!(
        timeout(Duration::from_secs(3), ws.next()).await?.unwrap()?,
        Message::text("update")
    );
    server.abort();
    Ok(())
}
