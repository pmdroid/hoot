use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use mcp_http::header::{HeaderName, HeaderValue};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub(crate) fn headers(
    schema: &Value,
    arguments: &Value,
) -> Result<HashMap<HeaderName, HeaderValue>> {
    let mut headers = HashMap::new();
    collect(schema, arguments, 0, &mut HashSet::new(), &mut headers)?;
    Ok(headers)
}

fn collect(
    schema: &Value,
    arguments: &Value,
    depth: usize,
    seen: &mut HashSet<HeaderName>,
    headers: &mut HashMap<HeaderName, HeaderValue>,
) -> Result<()> {
    ensure!(depth <= 8, "MCP routing schema is too deep");
    if let Some(annotation) = schema.get("x-mcp-header") {
        let suffix = annotation
            .as_str()
            .filter(|name| !name.is_empty())
            .context("invalid MCP routing header")?;
        let name = HeaderName::from_bytes(format!("mcp-param-{suffix}").as_bytes())?;
        ensure!(
            depth > 0
                && matches!(
                    schema["type"].as_str(),
                    Some("string" | "integer" | "boolean")
                )
                && seen.insert(name.clone()),
            "invalid or duplicate MCP routing header"
        );
        if !arguments.is_null() {
            let value = match arguments {
                Value::String(value) => value.clone(),
                Value::Number(value) if value.is_i64() || value.is_u64() => value.to_string(),
                Value::Bool(value) => value.to_string(),
                _ => anyhow::bail!("invalid MCP routing argument"),
            };
            let wrap = value.trim_matches([' ', '\t']) != value
                || value.bytes().any(|byte| !(0x20..=0x7e).contains(&byte))
                || (value.starts_with("=?base64?") && value.ends_with("?="));
            let encoded = if wrap {
                format!("=?base64?{}?=", STANDARD.encode(value.as_bytes()))
            } else {
                value
            };
            headers.insert(name, HeaderValue::from_str(&encoded)?);
        }
    }
    if let Some(properties) = schema["properties"].as_object() {
        for (name, property) in properties {
            collect(property, &arguments[name], depth + 1, seen, headers)?;
        }
    }
    Ok(())
}
