//! Negotiate with a side-effect-free request before dispatching any tool.
//! Cache only the revision. Neither credentials nor server data are retained.
use super::{SDK_VERSION, modern_headers};
use crate::broker::{Failure, ResponseKind, response_body, send_failure, status_failure};
use anyhow::anyhow;
use reqwest::{RequestBuilder, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

pub(super) const PREVIOUS: &str = "2025-11-25";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Revision {
    Latest,
    Previous,
}

type Key = [u8; 32];
type Cache = HashMap<Key, (Revision, Instant)>;
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Mutex::default);

pub(super) fn forget(key: Key) {
    if let Ok(mut cache) = CACHE.lock() {
        cache.remove(&key);
    }
}

fn invalid() -> Failure {
    Failure::Rejected(anyhow!(
        "invalid MCP discovery response or unsupported version"
    ))
}

fn select(reply: &Value, status: StatusCode) -> Result<Revision, Failure> {
    let bad_request = status == StatusCode::BAD_REQUEST;
    if reply["jsonrpc"] != "2.0" {
        return if bad_request {
            Ok(Revision::Previous)
        } else {
            Err(invalid())
        };
    }
    if reply.get("error").is_some() && reply.get("result").is_some() {
        return Err(invalid());
    }
    let versions = match reply["error"]["code"].as_i64() {
        Some(-32022) => &reply["error"]["data"]["supported"],
        Some(-32601) => return Ok(Revision::Previous),
        Some(-32099..=-32000) => return Err(invalid()),
        _ if bad_request => return Ok(Revision::Previous),
        None if reply["id"] == 0 && reply.get("error").is_none() => {
            &reply["result"]["supportedVersions"]
        }
        _ => return Err(invalid()),
    };
    let versions = versions.as_array().ok_or_else(invalid)?;
    if versions.iter().any(|v| v == SDK_VERSION) {
        Ok(Revision::Latest)
    } else if versions.iter().any(|v| v == PREVIOUS) {
        Ok(Revision::Previous)
    } else {
        Err(invalid())
    }
}

pub(super) async fn resolve(
    req: &RequestBuilder,
    plugin: &str,
) -> Result<(Revision, Key), Failure> {
    let probe = json!({"jsonrpc":"2.0","id":0,"method":"server/discover","params":{"_meta":{
        "io.modelcontextprotocol/protocolVersion":SDK_VERSION,
        "io.modelcontextprotocol/clientInfo":{"name":"Hoot","version":env!("CARGO_PKG_VERSION")},
        "io.modelcontextprotocol/clientCapabilities":{}
    }}});
    let (client, request) = modern_headers(req.try_clone().ok_or_else(invalid)?, Some(&probe))
        .json(&probe)
        .build_split();
    let request = request.map_err(|_| invalid())?;
    let mut digest = Sha256::new();
    for part in [plugin.as_bytes(), request.url().as_str().as_bytes()]
        .into_iter()
        .chain(
            request
                .headers()
                .iter()
                .flat_map(|(name, value)| [name.as_str().as_bytes(), value.as_bytes()]),
        )
    {
        digest.update(part.len().to_be_bytes());
        digest.update(part);
    }
    let key: Key = digest.finalize().into();
    if let Ok(cache) = CACHE.lock()
        && let Some(&(version, until)) = cache.get(&key)
        && until > Instant::now()
    {
        return Ok((version, key));
    }
    let mut response = client
        .execute(request)
        .await
        .map_err(|e| send_failure(e, true))?;
    let status = response.status();
    if !status.is_success() && status != StatusCode::BAD_REQUEST {
        return Err(status_failure(&response, None, true));
    }
    let reply = response_body(&mut response, 64 * 1024, ResponseKind::Discovery).await?;
    let revision = select(&reply, status)?;
    if let Ok(mut cache) = CACHE.lock() {
        let now = Instant::now();
        if cache.len() >= 512 {
            cache.retain(|_, (_, end)| *end > now);
        }
        if cache.len() < 512 {
            cache.insert(key, (revision, now + Duration::from_secs(900)));
        }
    }
    Ok((revision, key))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn supports_exactly_two_revisions_and_prefers_latest() {
        let result = |versions: Value| {
            json!({"jsonrpc":"2.0","id":0,"result":{
                "acceptedVersion":SDK_VERSION,"supportedVersions":versions
            }})
        };
        for (versions, expected) in [
            (json!([PREVIOUS, SDK_VERSION]), Revision::Latest),
            (json!([PREVIOUS]), Revision::Previous),
        ] {
            assert!(matches!(select(&result(versions),StatusCode::OK),Ok(v) if v==expected));
        }
        for versions in [
            json!([]),
            json!(["2025-06-18", "2025-03-26"]),
            json!(["future"]),
            Value::Null,
        ] {
            assert!(select(&result(versions), StatusCode::OK).is_err());
        }
        let error = |code: i32| json!({"jsonrpc":"2.0","id":0,"error":{"code":code,"data":{"supported":[PREVIOUS]}}});
        assert!(matches!(
            select(&error(-32022), StatusCode::BAD_REQUEST),
            Ok(Revision::Previous)
        ));
        assert!(select(&error(-32020), StatusCode::BAD_REQUEST).is_err());
        assert!(matches!(
            select(&error(-32601), StatusCode::OK),
            Ok(Revision::Previous)
        ));
    }
}
