//! MCP operation validation and transport. Routing headers come from the validated request.
//! The caller applies the original HTTP deadline and byte limit to the entire frame.
mod discovery;
mod hosted;
pub(super) use hosted::{AUTO, hosted};
pub(super) const SDK_VERSION: &str = "2026-07-28";
pub(crate) mod reads;
use reqwest::RequestBuilder;
use serde_json::Value;

pub(super) fn negotiate(
    req: RequestBuilder,
    version: Option<&str>,
    body: Option<&Value>,
) -> RequestBuilder {
    let Some(version) = version else {
        return req.header("Accept", "application/json");
    };
    let req = req.header("Accept", "application/json, text/event-stream");
    if version == AUTO {
        return req;
    }
    modern_headers(req, body)
}

fn modern_headers(req: RequestBuilder, body: Option<&Value>) -> RequestBuilder {
    let req = req.header("MCP-Protocol-Version", SDK_VERSION);
    let Some(body) = body else {
        return req;
    };
    let Some(method) = body["method"].as_str() else {
        return req;
    };
    let req = req.header("Mcp-Method", method);
    if method == "tools/call"
        && let Some(name) = body["params"]["name"].as_str().filter(|s| tool_name(s))
    {
        return req.header("Mcp-Name", name);
    }
    req
}

/// One complete event, possibly split across several data lines. Comments and
/// control fields have no payload. Never silently discard a second response.
pub(super) fn single_event(body: &[u8]) -> Option<Value> {
    let text = std::str::from_utf8(body)
        .ok()?
        .trim_start_matches('\u{feff}');
    let mut data = String::new();
    let mut complete = false;
    for line in text.lines() {
        if line.is_empty() {
            complete |= !data.is_empty();
        } else if let Some(value) = line.strip_prefix("data:") {
            if complete {
                return None;
            }
            data.push_str(value.strip_prefix(' ').unwrap_or(value));
            data.push('\n');
        }
    }
    if !complete {
        return None;
    }
    serde_json::from_str::<Value>(&data)
        .ok()
        .filter(Value::is_object)
}

pub(crate) fn tool_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
}

// A dynamic target is always a write, regardless of server annotations.
pub(super) fn permitted(
    request: &Value,
    access: super::manifest::Access,
    pinned: Option<&str>,
) -> bool {
    use super::manifest::Access;
    if request["jsonrpc"] != "2.0" || request["id"] != 1 {
        return false;
    }
    match request["method"].as_str() {
        Some("tools/list") => access == Access::Read && pinned.is_none(),
        Some("tools/call") => request["params"]["name"].as_str().is_some_and(|name| {
            tool_name(name) && pinned.map_or(access == Access::Write, |expected| expected == name)
        }),
        _ => false,
    }
}

#[test]
fn dynamic_mcp_calls_require_write_access() {
    use super::manifest::Access::{Read, Write};
    let mut req = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"lookup"}});
    assert!(permitted(&req, Read, Some("lookup")));
    assert!(!permitted(&req, Read, None));
    req["params"]["name"] = Value::from("create");
    assert!(!permitted(&req, Read, Some("lookup")));
    assert!(!permitted(&req, Write, Some("lookup")));
    assert!(permitted(&req, Write, None));
    req["method"] = Value::from("tools/list");
    assert!(permitted(&req, Read, None));
    assert!(!permitted(&req, Write, None));
    req["method"] = Value::from("initialize");
    assert!(!permitted(&req, Read, None));
}

/// Keep external URLs out of errors, tracing, planner results and Rig context.
#[derive(PartialEq, Eq)]
pub(crate) struct Login(pub(crate) Vec<url::Url>, pub(crate) Option<Continuation>);

#[derive(PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Continuation {
    pub ids: Vec<String>,
    pub state: Option<String>,
    pub pollable: bool,
}

impl std::fmt::Display for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MCP requires external authorization")
    }
}
impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}
impl std::error::Error for Login {}

fn login_url(params: &Value, d: &super::Declaration) -> Option<url::Url> {
    if params["mode"] != "url" {
        return None;
    }
    let raw = params["url"].as_str()?;
    if raw.len() > 2048 || raw.contains(['<', '>', '|', '\\', '`']) {
        return None;
    }
    let url = url::Url::parse(raw).ok()?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.as_str() != raw
    {
        return None;
    }
    let trusted = d.origins.contains(&url.origin().ascii_serialization())
        || matches!(&d.credential,super::manifest::Credential::Oauth2{authorization_url,..}
            if url::Url::parse(authorization_url).is_ok_and(|a|a.origin()==url.origin()));
    trusted.then_some(url)
}

fn login(value: &Value, d: &super::Declaration) -> Option<Login> {
    let mut urls = Vec::new();
    let mut ids = Vec::new();
    let mut pollable = true;
    if value["result"]["resultType"] == "input_required" {
        for (id, request) in value["result"]["inputRequests"].as_object()? {
            if id.is_empty() || id.len() > 256 {
                return None;
            }
            ids.push(id.clone());
            pollable &= request["params"]["elicitationId"] == *id;
            if request["method"] != "elicitation/create" || urls.len() >= 4 {
                return None;
            }
            urls.push(login_url(&request["params"], d)?);
        }
    } else {
        for params in value["error"]["data"]["elicitations"].as_array()? {
            if urls.len() >= 4 {
                return None;
            }
            urls.push(login_url(params, d)?);
        }
    }
    let state = value["result"].get("requestState").map(|s| {
        s.as_str()
            .filter(|v| !v.is_empty() && v.len() <= 32768)
            .map(str::to_owned)
    });
    if matches!(state, Some(None)) {
        return None;
    }
    let continuation = (!ids.is_empty()).then_some(Continuation {
        ids,
        state: state.flatten(),
        pollable,
    });
    (!urls.is_empty()).then_some(Login(urls, continuation))
}

pub(super) fn check_reply(
    value: &Value,
    d: &super::Declaration,
    status: reqwest::StatusCode,
) -> Result<(), super::Failure> {
    use super::Failure;
    use anyhow::anyhow;
    let code = value["error"]["code"].as_i64();
    if let Some(code) = code
        && value["jsonrpc"] == "2.0"
    {
        tracing::warn!(
            event = "plugin.mcp",
            plugin = d.plugin,
            reason = "mcp_error",
            code,
            status = status.as_u16(),
            "MCP request failed"
        );
    }
    if value["jsonrpc"] != "2.0"
        || value["id"] != 1
        || (value.get("error").is_some() && value.get("result").is_some())
    {
        return Err(Failure::Unknown(anyhow!("invalid MCP response")));
    }
    if value["result"]["resultType"] == "input_required" || code == Some(-32042) {
        if let Some(login) = login(value, d) {
            return Err(Failure::Rejected(login.into()));
        }
        tracing::warn!(
            event = "plugin.mcp",
            plugin = d.plugin,
            reason = "unsupported_elicitation",
            "MCP input unavailable"
        );
        return Err(Failure::Rejected(anyhow!("unsupported MCP input")));
    }
    if value.get("error").is_some() {
        return Err(Failure::Rejected(anyhow!("MCP request failed")));
    }
    Ok(())
}

/// Scan each byte once, even when a server keeps the POST stream open.
/// Ignore keepalives and notifications. Never execute server requests.
#[derive(Default)]
pub(super) struct Events {
    start: usize,
    scanned: usize,
    line: usize,
}

impl Events {
    pub(super) fn next_reply(&mut self, body: &[u8]) -> Result<Option<Value>, super::Failure> {
        let bad = || super::Failure::Unknown(anyhow::anyhow!("invalid MCP event"));
        while self.scanned < body.len() {
            let i = self.scanned;
            self.scanned += 1;
            if body[i] != b'\n' {
                continue;
            }
            let blank = matches!(&body[self.line..i], b"" | b"\r");
            self.line = self.scanned;
            if !blank {
                continue;
            }
            let event = &body[self.start..self.scanned];
            self.start = self.scanned;
            if !event.split(|b| *b == b'\n').any(|line| {
                line.strip_prefix(b"data:")
                    .is_some_and(|v| !v.trim_ascii().is_empty())
            }) {
                continue;
            }
            let value = single_event(event).ok_or_else(bad)?;
            if value["jsonrpc"] == "2.0"
                && value.get("id").is_none()
                && value["method"]
                    .as_str()
                    .is_some_and(|m| m.starts_with("notifications/"))
            {
                continue;
            }
            if value.get("method").is_some() {
                return Err(bad());
            }
            return Ok(Some(value));
        }
        Ok(None)
    }
}
