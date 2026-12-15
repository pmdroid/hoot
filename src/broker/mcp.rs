//! Stateless MCP only. The declared version controls both request headers.
//! The caller applies the original HTTP deadline and byte limit to the entire frame.
use reqwest::RequestBuilder;
use serde_json::Value;

pub(super) fn negotiate(req: RequestBuilder, version: Option<&str>) -> RequestBuilder {
    match version {
        Some(v) => req
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", v),
        None => req.header("Accept", "application/json"),
    }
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

pub(super) fn tool_name(name: &str) -> bool {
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
