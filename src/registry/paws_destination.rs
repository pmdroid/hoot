//! Bind the portable Paws archive to one administrator-reviewed HTTPS origin.
//! No other plugin, route, credential declaration or planner can be rewritten.
use super::*;
use serde_json::Value;

const TEMPLATE: &str = "https://paws-configure.invalid";
const ACCESS: &str = "/manifest.json/access/plugins/0";
const ROUTES: [(&str, &str, &str, &str); 7] = [
    ("connection", "GET", "read", "/connection"),
    ("status", "GET", "read", "/issues/{identifier}"),
    ("create", "POST", "write", "/issues"),
    ("link_start", "POST", "write", "/links/start"),
    ("link_exchange", "POST", "write", "/links/exchange"),
    ("link_current", "GET", "read", "/links/current"),
    ("link_revoke", "POST", "write", "/links/revoke"),
];

pub(super) fn pending(data: &Value) -> bool {
    data["manifest.json"]["id"] == "paws"
        && data
            .pointer(ACCESS)
            .is_some_and(|access| access["origins"] == json!([TEMPLATE]))
}

pub(super) fn bind(payload: &[u8], input: &str) -> Result<Vec<u8>> {
    archive::decode(payload)?;
    let mut data: Value = serde_json::from_slice(payload)?;
    ensure!(pending(&data), "archive does not accept a destination");
    let raw = input.trim().strip_suffix('/').unwrap_or(input.trim());
    ensure!(raw.len() <= 180, "origin is too long");
    broker::manifest::origin(raw)?;
    let url = url::Url::parse(raw)?;
    let host = url.host_str().context("missing host")?;
    ensure!(
        !host.trim_end_matches('.').ends_with(".invalid"),
        "invalid destination"
    );
    let access = data.pointer_mut(ACCESS).context("missing access")?;
    ensure!(
        access["plugin"] == "paws"
            && access["credential"]["kind"] == "api_key"
            && access["credential"]["headers"]
                == json!([{"name":"Authorization","field":"api_key","prefix":"Bearer "}])
            && access["routeFields"].as_array().is_none_or(Vec::is_empty)
            && access["noteLinks"]
                .as_object()
                .is_none_or(serde_json::Map::is_empty),
        "unsupported Paws credentials or route settings"
    );
    let ops = access["operations"].as_object_mut().context("operations")?;
    ensure!(ops.len() == ROUTES.len(), "unexpected Paws operations");
    for (name, method, mode, path) in ROUTES {
        let op = ops.get_mut(name).context("missing operation")?;
        ensure!(
            op["origin"] == TEMPLATE
                && op["route"] == format!("/api/integrations/hoot/v1{path}")
                && op["method"] == method
                && op["access"] == mode
                && op["max_bytes"] == 4096
                && ["graphql", "mcp", "mcp_tool", "text"]
                    .iter()
                    .all(|k| op[k].is_null())
                && (op["argument_path"] == true) == (name == "status"),
            "unsupported Paws operation"
        );
        op["origin"] = json!(raw);
    }
    access["origins"] = json!([raw]);
    let bound = serde_json::to_vec(&data)?;
    archive::decode(&bound)?;
    Ok(bound)
}
