//! One host-owned Streamable HTTP session per approved operation. A session
//! never crosses a principal, destination, grant change or retry.
use super::super::{
    Declaration, Failure, Guard, Planned, ResponseKind, receive_page, response_body, send_failure,
    status_failure,
};
use anyhow::anyhow;
use reqwest::{RequestBuilder, StatusCode, header::HeaderValue};
use serde_json::{Value, json};
use std::time::Duration;

pub(in crate::broker) const HOSTED: &str = "streamable-http";
const VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26"];
const SESSION: &str = "mcp-session-id";

fn invalid() -> Failure {
    Failure::Rejected(anyhow!("invalid MCP handshake"))
}

fn copy(req: &RequestBuilder) -> Result<RequestBuilder, Failure> {
    req.try_clone().ok_or_else(invalid)
}

fn session_id(headers: &reqwest::header::HeaderMap) -> Result<Option<HeaderValue>, Failure> {
    let mut values = headers.get_all(SESSION).iter();
    let Some(id) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some()
        || !(1..=1024).contains(&id.len())
        || !id.as_bytes().iter().all(u8::is_ascii_graphic)
    {
        return Err(invalid());
    }
    let mut id = id.clone();
    id.set_sensitive(true);
    Ok(Some(id))
}

async fn initialize(mut req: RequestBuilder) -> Result<(RequestBuilder, bool), Failure> {
    let mut response = copy(&req)?
        .json(&json!({
            "jsonrpc":"2.0","id":0,"method":"initialize",
            "params":{"protocolVersion":VERSIONS[0],"capabilities":{},
                "clientInfo":{"name":"Hoot","version":env!("CARGO_PKG_VERSION")}}
        }))
        .send()
        .await
        .map_err(|e| send_failure(e, true))?;
    if !response.status().is_success() {
        return Err(status_failure(&response, None, true));
    }
    let session = session_id(response.headers())?;
    let reply = response_body(&mut response, 64 * 1024, ResponseKind::Handshake).await?;
    let result = &reply["result"];
    let version = result["protocolVersion"]
        .as_str()
        .filter(|v| VERSIONS.contains(v))
        .ok_or_else(invalid)?;
    if reply["jsonrpc"] != "2.0"
        || reply["id"] != 0
        || reply.get("error").is_some()
        || !result["capabilities"]["tools"].is_object()
    {
        return Err(invalid());
    }
    req = req.header("MCP-Protocol-Version", version);
    let stateful = session.is_some();
    if let Some(id) = session {
        req = req.header(SESSION, id);
    }
    let ack = copy(&req)?
        .json(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
        .send()
        .await
        .map_err(|e| send_failure(e, true))?;
    if !ack.status().is_success() {
        return Err(status_failure(&ack, None, true));
    }
    if ack.status() != StatusCode::ACCEPTED && ack.status() != StatusCode::NO_CONTENT {
        return Err(invalid());
    }
    Ok((req, stateful))
}

pub(in crate::broker) async fn hosted(
    declaration: &Declaration,
    guard: Option<&dyn Guard>,
    req: RequestBuilder,
    plan: &Planned,
) -> Result<(Value, String), Failure> {
    let mut body = plan.body.clone().ok_or_else(invalid)?;
    // The planner uses the current SDK envelope. The negotiated protocol
    // carries capabilities in initialize and version in HTTP headers.
    body["params"]
        .as_object_mut()
        .ok_or_else(invalid)?
        .remove("_meta");
    let end = tokio::time::Instant::now() + plan.timeout;
    let (req, stateful) = tokio::time::timeout_at(end, async {
        if let Some(g) = guard {
            g.check().await.map_err(Failure::Rejected)?;
        }
        let session = initialize(req).await?;
        if let Some(g) = guard {
            g.check().await.map_err(Failure::Rejected)?;
        }
        Ok::<_, Failure>(session)
    })
    .await
    .map_err(|_| Failure::Rejected(anyhow!("MCP handshake timed out")))??;
    let remaining = end.saturating_duration_since(tokio::time::Instant::now());
    if remaining.is_zero() {
        return Err(invalid());
    }
    let result = receive_page(
        copy(&req)?.json(&body),
        plan.max_bytes,
        remaining,
        ResponseKind::Hosted(declaration),
        declaration
            .connection
            .as_ref()
            .and_then(|c| c.exhausted_header.as_deref()),
    )
    .await;
    // Session termination is best effort. A 405 or timeout must never
    // change the receipt or trigger another tools/call.
    if stateful {
        let (client, request) = req.build_split();
        if let Ok(mut request) = request {
            *request.method_mut() = reqwest::Method::DELETE;
            let until = end.min(tokio::time::Instant::now() + Duration::from_millis(250));
            let _ = tokio::time::timeout_at(until, client.execute(request)).await;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_ids_are_bounded_sensitive_and_unambiguous() {
        let mut headers = reqwest::header::HeaderMap::new();
        assert!(matches!(session_id(&headers), Ok(None)));
        for invalid in ["", "with spaces", &"x".repeat(1025)] {
            headers.insert(SESSION, HeaderValue::from_str(invalid).unwrap());
            assert!(session_id(&headers).is_err());
        }
        headers.insert(SESSION, HeaderValue::from_static("opaque"));
        assert!(matches!(session_id(&headers), Ok(Some(id)) if id.is_sensitive()));
        headers.append(SESSION, HeaderValue::from_static("second"));
        assert!(session_id(&headers).is_err());
    }

    #[test]
    fn split_events_finish_without_eof_and_reject_server_requests() {
        let mut events = super::super::Events::default();
        let frame = b": ping\n\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\r\n\r\n";
        for n in 1..frame.len() {
            assert!(matches!(events.next_reply(&frame[..n]), Ok(None)));
        }
        assert!(matches!(events.next_reply(frame), Ok(Some(reply)) if reply["id"] == 1));
        let callback =
            b"data: {\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"sampling/createMessage\"}\n\n";
        assert!(
            super::super::Events::default()
                .next_reply(callback)
                .is_err()
        );
    }
}
