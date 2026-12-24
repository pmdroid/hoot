use super::{native_tool_schema, schema};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub(super) enum NativeInput {
    Portable(schema::Shape),
    Standard(Box<jsonschema::Validator>),
}

impl NativeInput {
    pub(super) fn portable(raw: &Value) -> Option<(Value, Self)> {
        let projected = native_tool_schema(raw, false)?;
        let shape = schema::Shape::compile_native(&projected).ok()?;
        let parameters = native_tool_schema(raw, true)?;
        if parameters != projected {
            return Self::standard(&parameters);
        }
        Some((parameters, Self::Portable(shape)))
    }

    pub(super) fn standard(raw: &Value) -> Option<(Value, Self)> {
        if raw["type"] != "object"
            || !raw["properties"].is_object()
            || raw
                .get("additionalProperties")
                .is_some_and(|value| !value.is_boolean())
            || serde_json::to_vec(raw).ok()?.len() > 64 * 1024
            || !bounded_schema(raw, 0, &mut 4096)
            || !local_references(raw)
        {
            return None;
        }
        let mut parameters = raw.clone();
        parameters["additionalProperties"] = Value::Bool(false);
        let validator = jsonschema::options()
            .with_pattern_options(
                jsonschema::PatternOptions::regex()
                    .size_limit(256 * 1024)
                    .dfa_size_limit(64 * 1024),
            )
            .build(&parameters)
            .ok()?;
        parameters.as_object_mut()?.remove("$schema");
        Some((parameters, Self::Standard(Box::new(validator))))
    }

    pub(super) fn compile(raw: &Value) -> Option<(Value, Self)> {
        Self::portable(raw).or_else(|| Self::standard(raw))
    }

    pub(super) fn check(&self, value: &Value) -> bool {
        match self {
            Self::Portable(shape) => shape.check(value),
            Self::Standard(validator) => {
                value.is_object()
                    && bounded_input(value, 0, &mut 2048)
                    && serde_json::to_vec(value).is_ok_and(|args| args.len() <= 16 * 1024)
                    && validator.is_valid(value)
            }
        }
    }
}

fn bounded_input(value: &Value, depth: usize, left: &mut usize) -> bool {
    if depth > 20 || *left == 0 {
        return false;
    }
    *left -= 1;
    match value {
        Value::Array(items) => items
            .iter()
            .all(|item| bounded_input(item, depth + 1, left)),
        Value::Object(fields) => fields
            .values()
            .all(|item| bounded_input(item, depth + 1, left)),
        _ => true,
    }
}

fn bounded_schema(schema: &Value, depth: usize, left: &mut usize) -> bool {
    if depth > 40 || *left == 0 {
        return false;
    }
    *left -= 1;
    match schema {
        Value::Array(items) => items
            .iter()
            .all(|item| bounded_schema(item, depth + 1, left)),
        Value::Object(fields) => fields.iter().all(|(key, value)| match key.as_str() {
            "$ref" => value
                .as_str()
                .is_some_and(|value| reference_name(value).is_some()),
            "$schema" => {
                depth == 0
                    && matches!(
                        value.as_str(),
                        Some(
                            "http://json-schema.org/draft-07/schema#"
                                | "https://json-schema.org/draft-07/schema#"
                                | "https://json-schema.org/draft/2019-09/schema"
                                | "https://json-schema.org/draft/2020-12/schema"
                        )
                    )
            }
            "$defs" | "definitions" if depth != 0 => false,
            "$id" | "$anchor" | "$dynamicAnchor" | "$dynamicRef" | "$recursiveAnchor"
            | "$recursiveRef" | "x-mcp-header" => false,
            _ => bounded_schema(value, depth + 1, left),
        }),
        _ => true,
    }
}

fn reference_name(reference: &str) -> Option<(&str, &str)> {
    let (group, name) = reference.strip_prefix("#/")?.split_once('/')?;
    (matches!(group, "$defs" | "definitions")
        && !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte)))
    .then_some((group, name))
}

fn local_references(root: &Value) -> bool {
    let mut edges = BTreeMap::new();
    for group in ["$defs", "definitions"] {
        if let Some(definitions) = root[group].as_object() {
            for (name, schema) in definitions {
                if edges.len() >= 64 || !same_input_refs(root, schema, &mut Vec::new(), &mut 256) {
                    return false;
                }
                let mut links = Vec::new();
                collect_refs(schema, &mut links);
                edges.insert((group, name.as_str()), links);
            }
        }
    }
    edges.iter().all(|(&definition, links)| {
        links
            .iter()
            .filter(|&&link| reaches_ref(link, definition, &edges, &mut BTreeSet::new()))
            .take(2)
            .count()
            <= 1
    })
}

type RefName<'a> = (&'a str, &'a str);

fn collect_refs<'a>(schema: &'a Value, links: &mut Vec<RefName<'a>>) {
    match schema {
        Value::Object(fields) => {
            links.extend(
                fields
                    .get("$ref")
                    .and_then(Value::as_str)
                    .and_then(reference_name),
            );
            for value in fields.values() {
                collect_refs(value, links);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_refs(item, links);
            }
        }
        _ => {}
    }
}

fn reaches_ref<'a>(
    from: RefName<'a>,
    target: RefName<'a>,
    edges: &BTreeMap<RefName<'a>, Vec<RefName<'a>>>,
    visited: &mut BTreeSet<RefName<'a>>,
) -> bool {
    from == target
        || (visited.insert(from)
            && edges.get(&from).is_some_and(|links| {
                links
                    .iter()
                    .any(|&next| reaches_ref(next, target, edges, visited))
            }))
}

fn same_input_refs<'a>(
    root: &'a Value,
    schema: &'a Value,
    seen: &mut Vec<&'a str>,
    left: &mut usize,
) -> bool {
    if *left == 0 {
        return false;
    }
    *left -= 1;
    if let Some(reference) = schema["$ref"].as_str() {
        let Some((group, name)) = reference_name(reference) else {
            return false;
        };
        if seen.contains(&reference) || seen.len() >= 8 || root[group].get(name).is_none() {
            return false;
        }
        seen.push(reference);
        if !same_input_refs(root, &root[group][name], seen, left) {
            return false;
        }
        seen.pop();
    }
    for keyword in ["not", "if", "then", "else"] {
        if let Some(branch) = schema.get(keyword)
            && !same_input_refs(root, branch, seen, left)
        {
            return false;
        }
    }
    let conditionals = ["allOf", "anyOf", "oneOf"]
        .into_iter()
        .filter_map(|keyword| schema[keyword].as_array())
        .flatten();
    let dependencies = ["dependentSchemas", "dependencies"]
        .into_iter()
        .filter_map(|keyword| schema[keyword].as_object())
        .flat_map(|map| map.values());
    conditionals
        .chain(dependencies)
        .all(|branch| same_input_refs(root, branch, seen, left))
}

#[test]
fn standard_native_schema_validates_recursive_local_maps_and_rejects_external_refs() {
    use serde_json::json;
    let raw = json!({
        "$schema":"https://json-schema.org/draft/2020-12/schema",
        "type":"object",
        "properties":{"select":{"$ref":"#/$defs/Selection"}},
        "$defs":{"Selection":{"type":"object","propertyNames":{"type":"string"},
            "additionalProperties":{"anyOf":[{"type":"boolean"},{"$ref":"#/$defs/Selection"}]}
        }}
    });
    let (_, validator) = NativeInput::standard(&raw).unwrap();
    assert!(validator.check(&json!({"select":{"issues":{"id":true}}})));
    assert!(!validator.check(&json!({"select":{"issues":{"id":3}}})));
    assert!(!validator.check(&json!({"other":true})));
    let mut external = raw.clone();
    external["properties"]["select"]["$ref"] = json!("https://schema.example/selection");
    assert!(NativeInput::standard(&external).is_none());
    let mut branching = raw.clone();
    branching["$defs"]["Selection"]["additionalProperties"] =
        json!({"allOf":[{"$ref":"#/$defs/Selection"},{"$ref":"#/$defs/Selection"}]});
    assert!(NativeInput::standard(&branching).is_none());
    let mut cycle = raw;
    cycle["$defs"]["Selection"] =
        json!({"anyOf":[{"$ref":"#/$defs/Selection"},{"type":"boolean"}]});
    assert!(NativeInput::standard(&cycle).is_none());
}
