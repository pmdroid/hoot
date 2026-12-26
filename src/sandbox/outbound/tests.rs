use super::*;
use crate::egress::fake_dns::{self, Answer};

#[tokio::test]
async fn connect_accepts_only_canonical_public_authorities_on_443() {
    let mut ok =
        &b"CONNECT REGISTRY.NPMJS.ORG:443 HTTP/1.1\r\nHost: registry.npmjs.org\r\n\r\n"[..];
    assert_eq!(
        target(&mut ok).await.unwrap().host_str(),
        Some("registry.npmjs.org")
    );
    for host in [
        "localhost:443",
        "169.254.169.254:443",
        "127.0.0.1:443",
        "10.0.0.1:443",
        "100.64.0.1:443",
        "[::1]:443",
        "[fe80::1]:443",
        "[fd00::1]:443",
        "[::ffff:127.0.0.1]:443",
        "h.local:443",
        "allowed.test:80",
        "allowed.test:443:443",
        "a@allowed.test:443",
        "https://allowed.test:443",
        "allowed.test/path:443",
        "allowed.test",
    ] {
        let input = format!("CONNECT {host} HTTP/1.1\r\n\r\n");
        assert!(target(&mut input.as_bytes()).await.is_none(), "{host}");
    }
    for input in [
        "GET / HTTP/1.1\r\n\r\n",
        "CONNECT allowed.test:443 HTTP/1.1\r\n\r\nx\r\n\r\n",
    ] {
        assert!(target(&mut input.as_bytes()).await.is_none());
    }
    assert!(target(&mut &[b'X'; HEADER + 1][..]).await.is_none());
}

#[tokio::test]
async fn every_connection_checks_all_addresses_again_before_dialing() {
    let host = "pinned.sandbox.test";
    let url = Url::parse(&format!("https://{host}")).unwrap();
    let public = "8.8.8.8".parse().unwrap();
    let local = "2606:4700:4700::1111".parse().unwrap();
    let mut many = vec![public; 17];
    many.push(local);
    fake_dns::script(
        host,
        [
            Answer::Real(vec![public]),
            Answer::Real(vec![public, "fc00::1".parse().unwrap()]),
            Answer::Real(vec![public, "169.254.169.254".parse().unwrap()]),
            Answer::Real(many),
        ],
    );
    let addresses = egress::resolve_excluding(&url, &[local]).await.unwrap();
    assert_eq!(addresses, [SocketAddr::new(public, 443)]);
    assert_eq!(fake_dns::lookups(host), 1);
    for _ in 0..3 {
        assert!(matches!(
            egress::resolve_excluding(&url, &[local]).await,
            Err(egress::Unresolved::Refused)
        ));
    }
    assert_eq!(fake_dns::lookups(host), 4);
}

#[tokio::test]
async fn tls_must_name_the_approved_site() {
    #[allow(deprecated, reason = "Match the host TLS provider in this test")]
    let provider = rustls::crypto::ring::default_provider();
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
    let mut client =
        rustls::ClientConnection::new(Arc::new(config), "public.test".try_into().unwrap()).unwrap();
    let mut buf = Vec::new();
    client.write_tls(&mut buf).unwrap();
    let url = Url::parse("https://public.test").unwrap();
    assert_eq!(client_hello(&mut buf.as_slice(), &url).await.unwrap(), buf);
    assert!(
        client_hello(
            &mut buf.as_slice(),
            &Url::parse("https://other.test").unwrap()
        )
        .await
        .is_err()
    );
    assert!(
        client_hello(&mut &b"plaintext request"[..], &url)
            .await
            .is_err()
    );
}

#[tokio::test(start_paused = true)]
async fn traffic_in_both_directions_shares_one_job_budget_and_idle_timeout() {
    let (mut client, mut a) = tokio::io::duplex(128);
    let (mut b, mut server) = tokio::io::duplex(128);
    let budget = AtomicU64::new(10);
    let transfer = async {
        let mut buf = [0; 4];
        client.write_all(b"ping").await.unwrap();
        server.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"ping");
        server.write_all(b"pong").await.unwrap();
        client.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"pong");
    };
    let start = Instant::now();
    let (result, ()) = tokio::join!(relay(&mut a, &mut b, &budget), transfer);
    result.unwrap();
    assert!(start.elapsed() >= IDLE);
    assert!(charge(&budget, 3).is_err());
    assert_eq!(budget.load(Ordering::Relaxed), 0);
    assert!(charge(&AtomicU64::new(10), 3).is_ok());
}

#[test]
fn reaching_the_download_limit_spends_the_rest_and_is_logged_once() {
    let (log, _guard) = crate::telemetry::capture::Capture::start();
    let budget = AtomicU64::new(5);
    assert!(charge(&budget, 6).is_err());
    assert!(charge(&budget, 1).is_err());
    dropped("access_revoked", &budget);
    assert_eq!(budget.load(Ordering::Relaxed), 0);
    let events = log.named("sandbox.tunnel");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["reason"], "download_limit");
    log.assert_safe(&[]);
}
