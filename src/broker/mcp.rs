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
