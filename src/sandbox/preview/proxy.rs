//! Terminate HTTP and both WebSocket handshakes at the host. Never forward
//! raw headers, credentials, cookies, redirects, or a client-selected host.
use super::*;
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Version},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use hyper_util::rt::TokioIo;
use tokio::sync::OwnedSemaphorePermit;
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{
        handshake::derive_accept_key,
        protocol::{Role, WebSocketConfig},
    },
};

const REQUEST: usize = 2 * 1024 * 1024;
const RESPONSE: usize = 8 * 1024 * 1024;
const WS_FRAME: usize = 512 * 1024;
const WS_TOTAL: usize = 32 * 1024 * 1024;

fn single<'a>(headers: &'a HeaderMap, key: &str) -> Option<&'a str> {
    let mut iter = headers.get_all(key).iter();
    let value = iter.next()?.to_str().ok()?;
    iter.next().is_none().then_some(value)
}

pub(super) fn allowed(req: &Request, origin: &str) -> bool {
    let h = req.headers();
    let safe = matches!(*req.method(), Method::GET | Method::HEAD);
    if !safe
        && !matches!(
            *req.method(),
            Method::PUT | Method::POST | Method::PATCH | Method::DELETE
        )
    {
        return false;
    }
    if h.contains_key("service-worker")
        || h.contains_key("sec-websocket-extensions") && !h.contains_key("upgrade")
        || req.uri().path().starts_with("//")
        || req.uri().path().contains('\\')
    {
        return false;
    }
    if h.contains_key("origin") || !safe || h.contains_key("upgrade") {
        if single(h, "origin") != Some(origin) {
            return false;
        }
        if h.contains_key("sec-fetch-site") && single(h, "sec-fetch-site") != Some("same-origin") {
            return false;
        }
    } else if h.contains_key("sec-fetch-site")
        && !matches!(single(h, "sec-fetch-site"), Some("same-origin" | "none"))
        && (req.uri().path_and_query().is_none_or(|p| p.as_str() != "/")
            || single(h, "sec-fetch-mode") != Some("navigate"))
    {
        return false;
    }
    true
}

pub(super) async fn forward(
    app: &App,
    grant: Arc<Grant>,
    actor: String,
    req: Request,
    permit: OwnedSemaphorePermit,
) -> Response {
    let upgrade = req.headers().contains_key(header::UPGRADE);
    let limit = Duration::from_secs(if upgrade { 5 } else { 15 });
    let result = timeout(limit, async {
        if upgrade {
            websocket(app, grant, actor, req, permit).await
        } else {
            let _permit = permit;
            http(&grant.link, req).await
        }
    })
    .await;
    match result {
        Ok(Ok(r)) => r,
        Ok(Err(code)) => code.into_response(),
        Err(_) => StatusCode::GATEWAY_TIMEOUT.into_response(),
    }
}

async fn http(link: &Link, req: Request) -> Result<Response, StatusCode> {
    let (parts, body) = req.into_parts();
    let bytes = to_bytes(body, REQUEST)
        .await
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    let mut request = hyper::Request::builder()
        .method(parts.method)
        .uri(parts.uri.path_and_query().map_or("/", |path| path.as_str()))
        .header(header::HOST, "127.0.0.1")
        .header(header::CONNECTION, "close");
    for name in [
        header::ACCEPT,
        header::CONTENT_TYPE,
        header::ACCEPT_LANGUAGE,
        header::RANGE,
    ] {
        if let Some(value) = parts.headers.get(&name) {
            request = request.header(name, value)
        }
    }
    let request = request
        .body(Body::from(bytes))
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    let stream = link.open().await.map_err(|_| StatusCode::GONE)?;
    let bad = StatusCode::BAD_GATEWAY;
    let (mut sender, connection) = hyper::client::conn::http1::Builder::new()
        .max_buf_size(32768)
        .handshake(TokioIo::new(stream))
        .await
        .map_err(|_| bad)?;
    // Poll together so client disconnect, timeout or revocation also drops
    // the transport, even if the upstream is blocked on a write.
    let response = async {
        let reply = sender.send_request(request).await.map_err(|_| bad)?;
        let (parts, body) = reply.into_parts();
        if parts.status.is_informational() {
            return Err(bad);
        }
        let bytes = to_bytes(Body::new(body), RESPONSE).await.map_err(|_| bad)?;
        let mut r = Response::builder().status(parts.status);
        for name in [
            header::CONTENT_TYPE,
            header::CONTENT_LANGUAGE,
            header::CONTENT_RANGE,
            header::ACCEPT_RANGES,
        ] {
            if let Some(value) = parts.headers.get(&name) {
                r = r.header(name, value)
            }
        }
        r.body(Body::from(bytes)).map_err(|_| bad)
    };
    tokio::pin!(response);
    tokio::select! {
        result=&mut response=>result,
        result=connection=>{result.map_err(|_|bad)?;response.await}
    }
}

fn handshake(req: &Request) -> Option<String> {
    let h = req.headers();
    let key = single(h, "sec-websocket-key")?;
    (req.method() == Method::GET
        && req.version() == Version::HTTP_11
        && single(h, "connection")?
            .split(',')
            .any(|v| v.trim().eq_ignore_ascii_case("upgrade"))
        && single(h, "upgrade")?.eq_ignore_ascii_case("websocket")
        && single(h, "sec-websocket-version") == Some("13")
        && STANDARD.decode(key).ok()?.len() == 16
        && !h.contains_key(header::TRANSFER_ENCODING)
        && !h.contains_key(header::CONTENT_LENGTH))
    .then(|| derive_accept_key(key.as_bytes()))
}

fn config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_frame_size(Some(WS_FRAME))
        .max_message_size(Some(WS_FRAME))
        .max_write_buffer_size(2 * WS_FRAME)
}

async fn websocket(
    app: &App,
    grant: Arc<Grant>,
    actor: String,
    mut req: Request,
    permit: OwnedSemaphorePermit,
) -> Result<Response, StatusCode> {
    let accept = handshake(&req).ok_or(StatusCode::BAD_REQUEST)?;
    let stream = grant.link.open().await.map_err(|_| StatusCode::GONE)?;
    let uri = format!(
        "ws://127.0.0.1{}",
        req.uri().path_and_query().map_or("/", |p| p.as_str())
    );
    let (mut guest, _) = client_async_with_config(uri, stream, Some(config()))
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    let upgrade = hyper::upgrade::on(&mut req);
    let app = app.clone();
    tokio::spawn(async move {
        let _permit = permit;
        let relay = async {
            let Ok(Ok(io)) = timeout(CHECK, upgrade).await else {
                return;
            };
            let mut client =
                WebSocketStream::from_raw_socket(TokioIo::new(io), Role::Server, Some(config()))
                    .await;
            let mut remaining = WS_TOTAL;
            loop {
                let step = async {
                    tokio::select! {
                        msg = client.next() => {
                            let msg = msg?.ok()?;
                            remaining = remaining.checked_sub(msg.len().max(128))?;
                            guest.send(msg).await.ok()
                        },
                        msg = guest.next() => {
                            let msg = msg?.ok()?;
                            remaining = remaining.checked_sub(msg.len().max(128))?;
                            client.send(msg).await.ok()
                        },
                    }
                };
                if !matches!(timeout(Duration::from_secs(30), step).await, Ok(Some(()))) {
                    break;
                }
            }
        };
        tokio::select! {
            _=grant.cancelled()=>{},
            _=relay=>{},
            _=async {
                loop{
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    if !grant.authorize(&app,&actor).await {break}
                }
            }=>{}
        }
    });
    Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(header::CONNECTION, "Upgrade")
        .header(header::UPGRADE, "websocket")
        .header(header::SEC_WEBSOCKET_ACCEPT, accept)
        .body(Body::empty())
        .map_err(|_| StatusCode::BAD_REQUEST)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn handshake_rejects_malformed_or_ambiguous_keys() {
        let mut req = Request::builder()
            .header("connection", "keep-alive, Upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
            .body(Body::empty())
            .unwrap();
        assert!(handshake(&req).is_some());
        req.headers_mut()
            .append("sec-websocket-key", HeaderValue::from_static("duplicate"));
        assert!(handshake(&req).is_none());
        req.headers_mut()
            .insert("sec-websocket-key", HeaderValue::from_static("bad"));
        assert!(handshake(&req).is_none());
    }
}
