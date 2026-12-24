//! Administrator policy for approved native MCP tools. It is sealed inside the
//! catalog approval, so changing it always needs a new approval. Arguments are
//! checked before any network I/O, for reads and writes alike; read results
//! are shaped before release. Write results get a fixed minimal shaping.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Today's release limit for an approved read result.
pub(crate) const MAX_READ_RESPONSE: usize = 32 * 1024;
/// Transport ceiling for a read whose policy windows text. Fixed by Hoot.
pub(crate) const MAX_SHAPED_READ: usize = 256 * 1024;

/// Argument rules apply to every approved tool of the connection; a result
/// rule applies to every approved read.
pub(crate) const EVERY_READ: &str = "*";
/// The released window of a write result. Fixed by Hoot.
const WRITE_WINDOW: usize = 8 * 1024;
const MAX_TOOLS: usize = 64;
const MAX_RULES: usize = 32;
const MAX_DROPS: usize = 32;
const MAX_PATTERNS: usize = 64;
const MAX_POINTER: usize = 256;
const MAX_PATTERN: usize = 128;
const MAX_ONE_OF: usize = 256;
const MAX_ONE_OF_VALUE: usize = 1024;
const MIN_WINDOW: usize = 1024;
const MAX_WINDOW: usize = 30_000;

// Fixed messages: never echo an argument value, pointer or pattern.
const DENIED: &str = "MCP arguments are not allowed by the connection policy";
const UNRELEASABLE: &str = "MCP read response cannot be released";
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) enum ReadFailure {
    Denied,
    Access,
    TooLarge,
    Timeout,
    Tool,
    Changed,
    Unavailable,
}

impl std::fmt::Display for ReadFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Denied => DENIED,
            Self::Access => "MCP access denied",
            Self::TooLarge => UNRELEASABLE,
            Self::Timeout => "MCP read timed out",
            Self::Tool => "MCP tool failed",
            Self::Changed => "MCP tool changed",
            Self::Unavailable => "MCP read unavailable",
        })
    }
}

impl std::error::Error for ReadFailure {}

const BINARY: &str = "MCP read returned binary or control characters";

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NativePolicy {
    /// `*` applies to every approved read; other keys name an approved read.
    #[serde(default)]
    pub(crate) tools: BTreeMap<String, ToolPolicy>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ToolPolicy {
    #[serde(default)]
    pub(crate) arguments: Vec<ArgumentRule>,
    #[serde(default)]
    pub(crate) result: Option<ResultRule>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArgumentRule {
    /// RFC 6901 pointer; a `*` segment matches every array item/object value.
    #[serde(default)]
    pub(crate) pointer: String,
    #[serde(default)]
    pub(crate) required: bool,
    /// Exact allowed values.
    #[serde(default)]
    pub(crate) one_of: Vec<Value>,
    /// Case-insensitive `*`/`?` patterns for path-like strings.
    #[serde(default)]
    pub(crate) deny: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResultRule {
    /// Pointers removed from structured content and from JSON text items.
    #[serde(default)]
    pub(crate) drop: Vec<String>,
    /// Release a window of text instead of rejecting a large result.
    #[serde(default)]
    pub(crate) max_text_bytes: Option<usize>,
    #[serde(default)]
    pub(crate) reject_binary: bool,
}

/// The rules that apply to one approved read: `*` and the tool's own entry.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ReadPolicy {
    pub(crate) arguments: Vec<ArgumentRule>,
    pub(crate) result: ResultRule,
}

impl NativePolicy {
    /// Structural limits, also rechecked when a sealed approval is opened.
    pub(crate) fn check_limits(&self) -> Result<(), &'static str> {
        if self.tools.len() > MAX_TOOLS {
            return Err("A connection policy can have at most 64 tool entries.");
        }
        for (name, tool) in &self.tools {
            if name != EVERY_READ && !super::tool_name(name) {
                return Err("Connection policy tool keys must be \"*\" or a listed tool.");
            }
            if tool.arguments.len() > MAX_RULES {
                return Err("A connection policy tool can have at most 32 argument rules.");
            }
            for rule in &tool.arguments {
                if !valid_pointer(&rule.pointer) {
                    return Err(
                        "Argument pointers must be empty or start with \"/\", use valid ~0/~1 escapes and be at most 256 characters.",
                    );
                }
                if rule.deny.len() > MAX_PATTERNS {
                    return Err("An argument rule can have at most 64 deny patterns.");
                }
                if rule.deny.iter().any(|pattern| {
                    !(1..=MAX_PATTERN).contains(&pattern.chars().count())
                        || pattern.chars().any(char::is_control)
                }) {
                    return Err(
                        "Deny patterns must be 1 to 128 characters without control characters.",
                    );
                }
                if rule.one_of.len() > MAX_ONE_OF {
                    return Err("An argument rule can list at most 256 allowed values.");
                }
                if rule.one_of.iter().any(|value| {
                    serde_json::to_vec(value).map_or(true, |bytes| bytes.len() > MAX_ONE_OF_VALUE)
                }) {
                    return Err("Each allowed argument value must serialize to at most 1 KiB.");
                }
            }
            if let Some(result) = &tool.result {
                if result.drop.len() > MAX_DROPS {
                    return Err("A result rule can drop at most 32 pointers.");
                }
                if result
                    .drop
                    .iter()
                    .any(|pointer| pointer.is_empty() || !valid_pointer(pointer))
                {
                    return Err(
                        "Drop pointers must start with \"/\", use valid ~0/~1 escapes and be at most 256 characters.",
                    );
                }
                if result
                    .max_text_bytes
                    .is_some_and(|bytes| !(MIN_WINDOW..=MAX_WINDOW).contains(&bytes))
                {
                    return Err("max_text_bytes must be between 1024 and 30000.");
                }
            }
        }
        Ok(())
    }

    /// Approval-time check against the reviewed selection. A write's entry
    /// takes argument rules only; its result shaping is fixed by Hoot.
    pub(crate) fn validate<'a>(
        &self,
        reads: impl IntoIterator<Item = &'a str>,
        writes: impl IntoIterator<Item = &'a str>,
    ) -> Result<(), &'static str> {
        self.check_limits()?;
        let reads: BTreeSet<_> = reads.into_iter().collect();
        let writes: BTreeSet<_> = writes.into_iter().collect();
        for (name, tool) in &self.tools {
            if name == EVERY_READ || reads.contains(name.as_str()) {
                continue;
            }
            if !writes.contains(name.as_str()) {
                return Err("Connection policy entries must be \"*\" or a listed tool.");
            }
            if tool.result.is_some() {
                return Err("A write tool's policy entry cannot have a result rule.");
            }
        }
        Ok(())
    }

    /// The argument rules of `*` and the write's own entry, with Hoot's
    /// fixed result shaping: text only, credential checked, a bounded window.
    pub(crate) fn for_write(&self, name: &str) -> ReadPolicy {
        // Catalog tool names never contain `*`.
        let arguments = [EVERY_READ, name]
            .into_iter()
            .filter_map(|key| self.tools.get(key))
            .flat_map(|tool| tool.arguments.iter().cloned())
            .collect();
        ReadPolicy {
            arguments,
            result: ResultRule {
                drop: Vec::new(),
                max_text_bytes: Some(WRITE_WINDOW),
                reject_binary: false,
            },
        }
    }

    pub(crate) fn for_tool(&self, name: &str) -> ReadPolicy {
        let mut policy = ReadPolicy::default();
        for key in [EVERY_READ, name] {
            let Some(tool) = self.tools.get(key) else {
                continue;
            };
            policy.arguments.extend(tool.arguments.iter().cloned());
            if let Some(result) = &tool.result {
                let rule = &mut policy.result;
                for pointer in &result.drop {
                    if !rule.drop.contains(pointer) {
                        rule.drop.push(pointer.clone());
                    }
                }
                rule.reject_binary |= result.reject_binary;
                rule.max_text_bytes = match (rule.max_text_bytes, result.max_text_bytes) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
            }
            if key == name {
                break;
            }
        }
        policy
    }
}

impl ResultRule {
    /// Hoot, not the model or server, chooses the armed frame's ceiling.
    pub(crate) fn ceiling(&self) -> usize {
        if self.max_text_bytes.is_some() {
            MAX_SHAPED_READ
        } else {
            MAX_READ_RESPONSE
        }
    }
}

fn valid_pointer(pointer: &str) -> bool {
    if pointer.chars().count() > MAX_POINTER
        || !(pointer.is_empty() || pointer.starts_with('/'))
        || pointer.chars().any(char::is_control)
    {
        return false;
    }
    let mut chars = pointer.chars();
    while let Some(c) = chars.next() {
        if c == '~' && !matches!(chars.next(), Some('0' | '1')) {
            return false;
        }
    }
    true
}

#[derive(PartialEq)]
enum Token {
    Every,
    Key(String),
}

fn tokens(pointer: &str) -> Vec<Token> {
    if pointer.is_empty() {
        return Vec::new();
    }
    pointer
        .split('/')
        .skip(1)
        .map(|raw| {
            if raw == "*" {
                Token::Every
            } else {
                Token::Key(raw.replace("~1", "/").replace("~0", "~"))
            }
        })
        .collect()
}

fn array_index(key: &str, len: usize) -> Option<usize> {
    if key.is_empty() || (key.len() > 1 && key.starts_with('0')) {
        return None;
    }
    key.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| key.parse().ok())
        .flatten()
        .filter(|index| *index < len)
}

fn resolve<'a>(value: &'a Value, pointer: &str) -> Vec<&'a Value> {
    let mut found = vec![value];
    for token in tokens(pointer) {
        found = found
            .into_iter()
            .flat_map(|value| -> Vec<&Value> {
                match (&token, value) {
                    (Token::Every, Value::Array(items)) => items.iter().collect(),
                    (Token::Every, Value::Object(map)) => map.values().collect(),
                    (Token::Key(key), Value::Object(map)) => map.get(key).into_iter().collect(),
                    (Token::Key(key), Value::Array(items)) => array_index(key, items.len())
                        .map(|index| &items[index])
                        .into_iter()
                        .collect(),
                    _ => Vec::new(),
                }
            })
            .collect();
    }
    found
}

/// Removes every value the pointer names. Returns whether anything changed.
fn remove(value: &mut Value, tokens: &[Token]) -> bool {
    let Some((last, parents)) = tokens.split_last() else {
        return false;
    };
    fn walk<'a>(value: &'a mut Value, tokens: &[Token], out: &mut Vec<&'a mut Value>) {
        let Some((token, rest)) = tokens.split_first() else {
            out.push(value);
            return;
        };
        match (token, value) {
            (Token::Every, Value::Array(items)) => {
                items.iter_mut().for_each(|item| walk(item, rest, out));
            }
            (Token::Every, Value::Object(map)) => {
                map.values_mut().for_each(|item| walk(item, rest, out));
            }
            (Token::Key(key), Value::Object(map)) => {
                if let Some(item) = map.get_mut(key) {
                    walk(item, rest, out);
                }
            }
            (Token::Key(key), Value::Array(items)) => {
                if let Some(index) = array_index(key, items.len()) {
                    walk(&mut items[index], rest, out);
                }
            }
            _ => {}
        }
    }
    let mut targets = Vec::new();
    walk(value, parents, &mut targets);
    let mut changed = false;
    for target in targets {
        match (last, target) {
            (Token::Every, Value::Array(items)) => {
                changed |= !items.is_empty();
                items.clear();
            }
            (Token::Every, Value::Object(map)) => {
                changed |= !map.is_empty();
                map.clear();
            }
            (Token::Key(key), Value::Object(map)) => changed |= map.remove(key).is_some(),
            (Token::Key(key), Value::Array(items)) => {
                if let Some(index) = array_index(key, items.len()) {
                    items.remove(index);
                    changed = true;
                }
            }
            _ => {}
        }
    }
    changed
}

/// Lowercased, `/`-separated segments with `.` and empty segments removed.
/// Returns `None` when the value cannot be normalized safely.
fn normalize(value: &str) -> Option<Vec<String>> {
    let mut text = value.to_lowercase();
    // Decode repeatedly so double encoding cannot hide a separator or dot.
    for _ in 0..8 {
        let decoded = text
            .replace("%25", "%")
            .replace("%2e", ".")
            .replace("%2f", "/")
            .replace("%5c", "\\");
        if decoded == text {
            let text = text.replace('\\', "/");
            return Some(
                text.split('/')
                    .filter(|segment| !segment.is_empty() && *segment != ".")
                    .map(str::to_owned)
                    .collect(),
            );
        }
        text = decoded;
    }
    None
}

/// `*` matches any run of characters (including `/`), `?` one character.
fn glob(pattern: &[char], text: &[char]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, t));
            p += 1;
        } else if let Some((sp, st)) = star {
            p = sp + 1;
            t = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

fn denied(value: &str, patterns: &[Vec<char>]) -> bool {
    let Some(segments) = normalize(value) else {
        return true;
    };
    if segments.iter().any(|segment| segment == "..") {
        return true;
    }
    let whole: Vec<char> = segments.join("/").chars().collect();
    let last: Vec<char> = segments
        .last()
        .map(|segment| segment.chars().collect())
        .unwrap_or_default();
    patterns
        .iter()
        .any(|pattern| glob(pattern, &whole) || glob(pattern, &last))
}

impl ReadPolicy {
    /// Runs before any frame is armed. The error never names the value.
    pub(crate) fn check_arguments(&self, arguments: &Value) -> Result<()> {
        for rule in &self.arguments {
            let found = resolve(arguments, &rule.pointer);
            ensure!(!(found.is_empty() && rule.required), ReadFailure::Denied);
            if !rule.one_of.is_empty() {
                ensure!(
                    found.iter().all(|value| rule.one_of.contains(value)),
                    ReadFailure::Denied
                );
            }
            if !rule.deny.is_empty() {
                // Patterns get the same separator and `.` normalization.
                let patterns: Vec<Vec<char>> = rule
                    .deny
                    .iter()
                    .map(|pattern| {
                        normalize(pattern)
                            .map_or_else(|| pattern.to_lowercase(), |segments| segments.join("/"))
                            .chars()
                            .collect()
                    })
                    .collect();
                for value in found {
                    let ok = match value {
                        Value::String(text) => !denied(text, &patterns),
                        Value::Array(items) => items
                            .iter()
                            .all(|item| item.as_str().is_some_and(|text| !denied(text, &patterns))),
                        _ => false,
                    };
                    ensure!(ok, ReadFailure::Denied);
                }
            }
        }
        Ok(())
    }

    /// Shapes an already credential-checked, complete, successful payload.
    /// Without a result rule this is exactly the unshaped release.
    pub(crate) fn release(&self, payload: &Value) -> Result<Value> {
        let rule = &self.result;
        ensure!(
            serde_json::to_vec(payload)?.len() <= rule.ceiling(),
            ReadFailure::TooLarge
        );
        let mut structured = payload["structuredContent"].clone();
        let mut texts: Vec<String> = payload["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| {
                (item["type"] == "text")
                    .then(|| item["text"].as_str().map(str::to_owned))
                    .flatten()
            })
            .collect();
        if !rule.drop.is_empty() {
            let drops: Vec<Vec<Token>> = rule.drop.iter().map(|p| tokens(p)).collect();
            for pointer in &drops {
                remove(&mut structured, pointer);
            }
            for text in &mut texts {
                let Ok(mut parsed) = serde_json::from_str::<Value>(text) else {
                    continue;
                };
                let mut changed = false;
                for pointer in &drops {
                    changed |= remove(&mut parsed, pointer);
                }
                if changed {
                    *text = serde_json::to_string(&parsed)?;
                }
            }
        }
        if rule.reject_binary {
            ensure!(
                texts.iter().all(|text| !binary(text)) && !binary_value(&structured),
                BINARY
            );
        }
        if let Some(window) = rule.max_text_bytes {
            texts = shorten(texts, window);
            let size = released(&structured, &texts)?;
            if size > MAX_READ_RESPONSE {
                structured = Value::Null;
                texts.push(
                    "[Hoot omitted the structured result because it exceeded the release limit]"
                        .into(),
                );
            }
        }
        let released = json!({"structured_content": structured, "text": texts});
        ensure!(
            serde_json::to_vec(&released)?.len() <= MAX_READ_RESPONSE,
            ReadFailure::TooLarge
        );
        Ok(released)
    }
}

fn released(structured: &Value, texts: &[String]) -> Result<usize> {
    Ok(serde_json::to_vec(&json!({"structured_content": structured, "text": texts}))?.len())
}

fn control(c: char) -> bool {
    (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r')
}

fn binary(text: &str) -> bool {
    text.chars().any(control)
}

fn binary_value(value: &Value) -> bool {
    match value {
        Value::String(text) => binary(text),
        Value::Array(items) => items.iter().any(binary_value),
        Value::Object(map) => map
            .iter()
            .any(|(key, item)| binary(key) || binary_value(item)),
        _ => false,
    }
}

/// Bytes a character costs once released inside a JSON string.
fn escaped_len(c: char) -> usize {
    match c {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        c if (c as u32) < 0x20 => 6,
        c => c.len_utf8(),
    }
}

/// Keeps a combined window of text, counted as released JSON bytes
/// (escapes and per-item quotes/commas included), then a plain marker.
fn shorten(texts: Vec<String>, window: usize) -> Vec<String> {
    let mut budget = window;
    let mut omitted = 0usize;
    let mut kept = Vec::new();
    for text in texts {
        let overhead = 3;
        if budget <= overhead {
            omitted += text.len();
            continue;
        }
        let room = budget - overhead;
        let mut used = 0;
        let mut end = 0;
        for (index, c) in text.char_indices() {
            let cost = escaped_len(c);
            if used + cost > room {
                break;
            }
            used += cost;
            end = index + c.len_utf8();
        }
        omitted += text.len() - end;
        budget -= overhead + used;
        let mut text = text;
        text.truncate(end);
        kept.push(text);
    }
    if omitted > 0 {
        kept.push(format!(
            "[Hoot shortened this result: {omitted} bytes omitted]"
        ));
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Map;

    fn policy(value: Value) -> NativePolicy {
        serde_json::from_value(value).unwrap()
    }

    fn read(value: Value, tool: &str) -> ReadPolicy {
        let policy = policy(value);
        policy.check_limits().unwrap();
        policy.for_tool(tool)
    }

    fn secret_paths() -> ReadPolicy {
        read(
            json!({"tools":{"get_file_contents":{"arguments":[{
                "pointer":"/path",
                "deny":[".env",".env.*","*.pem","*.key","id_rsa*",".git",".git/*","*/.git/*"]
            }]}}}),
            "get_file_contents",
        )
    }

    #[test]
    fn old_and_empty_policies_deserialize_to_no_rules() {
        assert_eq!(policy(json!({})), NativePolicy::default());
        let read = NativePolicy::default().for_tool("anything");
        assert_eq!(read, ReadPolicy::default());
        assert_eq!(read.result.ceiling(), MAX_READ_RESPONSE);
        read.check_arguments(&json!({"path":"../.env"})).unwrap();
        assert!(
            serde_json::from_value::<NativePolicy>(json!({"tools":{"*":{"argument":[]}}})).is_err()
        );
        assert!(
            serde_json::from_value::<NativePolicy>(
                json!({"tools":{"*":{"result":{"max_bytes":1}}}})
            )
            .is_err()
        );
    }

    #[test]
    fn deny_patterns_match_whole_value_or_last_segment() {
        let read = secret_paths();
        for allowed in [
            "README.md",
            "src/main.rs",
            "docs/env.md",
            "keys/README",
            "gitignore",
        ] {
            read.check_arguments(&json!({ "path": allowed }))
                .unwrap_or_else(|_| panic!("{allowed}"));
        }
        for blocked in [
            ".env",
            "config/.ENV",
            ".env.production",
            "certs/server.pem",
            "deploy/Prod.Key",
            "home/id_rsa.pub",
            ".git/config",
            "vendor/lib/.git/HEAD",
            "./.env",
            "a//b/./.env",
            "a\\b\\server.pem",
            "/etc/../.env",
        ] {
            let error = read
                .check_arguments(&json!({ "path": blocked }))
                .unwrap_err()
                .to_string();
            assert_eq!(error, DENIED, "{blocked}");
            assert!(!error.contains(blocked));
        }
    }

    #[test]
    fn deny_patterns_are_normalized_like_values() {
        let read = read(
            json!({"tools":{"*":{"arguments":[{"pointer":"/path","deny":["/etc/*","./Secrets\\*"]}]}}}),
            "read",
        );
        for blocked in ["etc/passwd", "/etc/shadow", "secrets/token", "SECRETS\\a"] {
            assert!(
                read.check_arguments(&json!({ "path": blocked })).is_err(),
                "{blocked}"
            );
        }
        read.check_arguments(&json!({"path":"docs/etc"})).unwrap();
    }

    #[test]
    fn traversal_and_encoded_separators_are_denied() {
        let read = read(
            json!({"tools":{"*":{"arguments":[{"pointer":"/path","deny":["*.pem"]}]}}}),
            "read",
        );
        for blocked in [
            "..",
            "../secrets",
            "docs/../../etc/passwd",
            "%2e%2e/secrets",
            "docs%2f%2e%2e%2fsecrets",
            "docs%5c..%5csecrets",
            "%252e%252e/secrets",
            "..\\windows",
            "server%2Epem",
        ] {
            assert!(
                read.check_arguments(&json!({ "path": blocked })).is_err(),
                "{blocked}"
            );
        }
        read.check_arguments(&json!({"path":"docs/file..name.md"}))
            .unwrap();
        read.check_arguments(&json!({"path":"100%25.md"})).unwrap();
    }

    #[test]
    fn deny_rejects_non_strings_and_checks_every_array_item() {
        let read = read(
            json!({"tools":{"*":{"arguments":[
                {"pointer":"/path","deny":["*.key"]},
                {"pointer":"/files/*/path","deny":["*.key"]}
            ]}}}),
            "read",
        );
        read.check_arguments(&json!({})).unwrap();
        read.check_arguments(&json!({"path":["a.md","b.md"]}))
            .unwrap();
        assert!(
            read.check_arguments(&json!({"path":["a.md","b.key"]}))
                .is_err()
        );
        assert!(read.check_arguments(&json!({"path":["a.md",1]})).is_err());
        assert!(read.check_arguments(&json!({"path":7})).is_err());
        assert!(
            read.check_arguments(&json!({"path":{"nested":"a.md"}}))
                .is_err()
        );
        read.check_arguments(&json!({"files":[{"path":"a.md"},{"path":"b.md"}]}))
            .unwrap();
        assert!(
            read.check_arguments(&json!({"files":[{"path":"a.md"},{"path":"x/y.KEY"}]}))
                .is_err()
        );
    }

    #[test]
    fn one_of_pins_values_and_required_denies_missing_arguments() {
        let read = read(
            json!({"tools":{
                "*":{"arguments":[
                    {"pointer":"/owner","required":true,"one_of":["octo-org"]},
                    {"pointer":"/repo","required":true,"one_of":["hoot","docs"]}
                ]},
                "search_issues":{"arguments":[{"pointer":"/filters/*/project","one_of":[1,2]}]}
            }}),
            "search_issues",
        );
        read.check_arguments(&json!({"owner":"octo-org","repo":"docs"}))
            .unwrap();
        read.check_arguments(
            &json!({"owner":"octo-org","repo":"hoot","filters":[{"project":2},{"project":1}]}),
        )
        .unwrap();
        for denied in [
            json!({"owner":"octo-org"}),
            json!({"repo":"hoot"}),
            json!({"owner":"Octo-Org","repo":"hoot"}),
            json!({"owner":"octo-org","repo":"other"}),
            json!({"owner":["octo-org"],"repo":"hoot"}),
            json!({"owner":"octo-org","repo":"hoot","filters":[{"project":1},{"project":3}]}),
        ] {
            assert_eq!(
                read.check_arguments(&denied).unwrap_err().to_string(),
                DENIED,
                "{denied}"
            );
        }
        // The tool-specific rule does not apply to a different read.
        policy(json!({"tools":{"search_issues":{"arguments":[{"pointer":"/q","required":true}]}}}))
            .for_tool("other")
            .check_arguments(&json!({}))
            .unwrap();
    }

    #[test]
    fn pointers_follow_rfc6901_escapes_and_array_indexes() {
        let value = json!({"a/b":{"m~n":[10,20,{"x":1}]}});
        assert_eq!(resolve(&value, "/a~1b/m~0n/1"), [&json!(20)]);
        assert_eq!(resolve(&value, "/a~1b/m~0n/2/x"), [&json!(1)]);
        assert!(resolve(&value, "/a~1b/m~0n/01").is_empty());
        assert!(resolve(&value, "/a~1b/m~0n/9").is_empty());
        assert_eq!(resolve(&value, "").len(), 1);
        assert_eq!(resolve(&value, "/a~1b/*/*").len(), 3);
        assert!(!valid_pointer("path"));
        assert!(!valid_pointer("/bad~2escape"));
        assert!(!valid_pointer(&format!("/{}", "a".repeat(256))));
        assert!(valid_pointer(""));
        assert!(valid_pointer("/items/*/name"));
    }

    #[test]
    fn approval_validation_limits_keys_and_sizes() {
        let reads = ["get_file", "search"];
        let ok = |value: Value| policy(value).validate(reads, ["write_file"]);
        ok(json!({"tools":{"*":{},"get_file":{"result":{"max_text_bytes":1024}}}})).unwrap();
        ok(json!({"tools":{"write_file":{"arguments":[{"pointer":"/repo","one_of":["a"]}]}}}))
            .unwrap();
        ok(json!({"tools":{"write_file":{"result":{"reject_binary":true}}}})).unwrap_err();
        ok(json!({"tools":{"other_write":{}}})).unwrap_err();
        ok(json!({"tools":{"not selected":{}}})).unwrap_err();
        ok(json!({"tools":{"get_file":{"arguments":[{"pointer":"path"}]}}})).unwrap_err();
        ok(json!({"tools":{"get_file":{"arguments":[{"pointer":"/p","deny":[""]}]}}})).unwrap_err();
        ok(json!({"tools":{"get_file":{"arguments":[{"pointer":"/p","deny":["a".repeat(129)]}]}}}))
            .unwrap_err();
        ok(json!({"tools":{"get_file":{"arguments":[{"pointer":"/p","one_of":["a".repeat(1100)]}]}}}))
            .unwrap_err();
        ok(json!({"tools":{"get_file":{"result":{"max_text_bytes":1023}}}})).unwrap_err();
        ok(json!({"tools":{"get_file":{"result":{"max_text_bytes":30001}}}})).unwrap_err();
        ok(json!({"tools":{"get_file":{"result":{"drop":[""]}}}})).unwrap_err();
        let rules: Vec<_> = (0..33)
            .map(|i| json!({"pointer":format!("/{i}")}))
            .collect();
        ok(json!({"tools":{"get_file":{"arguments":rules}}})).unwrap_err();
        let drops: Vec<_> = (0..33).map(|i| format!("/{i}")).collect();
        ok(json!({"tools":{"get_file":{"result":{"drop":drops}}}})).unwrap_err();
        let patterns: Vec<_> = (0..65).map(|i| format!("p{i}")).collect();
        ok(json!({"tools":{"get_file":{"arguments":[{"pointer":"/p","deny":patterns}]}}}))
            .unwrap_err();
        let values: Vec<_> = (0..257).collect();
        ok(json!({"tools":{"get_file":{"arguments":[{"pointer":"/p","one_of":values}]}}}))
            .unwrap_err();
        let many: Map<String, Value> = (0..65).map(|i| (format!("t{i}"), json!({}))).collect();
        let names: Vec<String> = (0..65).map(|i| format!("t{i}")).collect();
        policy(json!({ "tools": many }))
            .validate(names.iter().map(String::as_str), [])
            .unwrap_err();
    }

    #[test]
    fn write_policy_takes_argument_rules_and_a_fixed_result_window() {
        let sealed = policy(json!({"tools":{
            "*":{"arguments":[{"pointer":"/team","required":true,"one_of":["ENG"]}],
                 "result":{"drop":["/secret"],"reject_binary":true}},
            "create_issue":{"arguments":[{"pointer":"/project","one_of":["web"]}]}
        }}));
        let write = sealed.for_write("create_issue");
        assert_eq!(write.arguments.len(), 2);
        assert!(write.result.drop.is_empty() && !write.result.reject_binary);
        assert_eq!(write.result.max_text_bytes, Some(WRITE_WINDOW));
        write
            .check_arguments(&json!({"team":"ENG","project":"web"}))
            .unwrap();
        write.check_arguments(&json!({"team":"ENG"})).unwrap();
        for denied in [
            json!({"project":"web"}),
            json!({"team":"OPS","project":"web"}),
            json!({"team":"ENG","project":"api"}),
        ] {
            assert_eq!(
                write.check_arguments(&denied).unwrap_err().to_string(),
                DENIED
            );
        }
        // Released write text is a bounded window, not a rejection.
        let released = write
            .release(
                &json!({"content":[{"type":"text","text":"x".repeat(20_000)},
                {"type":"image","data":"AAAA"}]}),
            )
            .unwrap();
        assert!(serde_json::to_vec(&released).unwrap().len() <= MAX_READ_RESPONSE);
        assert_eq!(released["text"].as_array().unwrap().len(), 2);
        assert!(!released.to_string().contains("AAAA"));
    }

    #[test]
    fn result_rules_merge_strictly() {
        let read = read(
            json!({"tools":{
                "*":{"result":{"drop":["/a"],"max_text_bytes":20000}},
                "t":{"result":{"drop":["/a","/b"],"max_text_bytes":5000,"reject_binary":true}}
            }}),
            "t",
        );
        assert_eq!(read.result.drop, ["/a", "/b"]);
        assert_eq!(read.result.max_text_bytes, Some(5000));
        assert!(read.result.reject_binary);
        assert_eq!(read.result.ceiling(), MAX_SHAPED_READ);
    }

    #[test]
    fn release_without_rules_matches_unshaped_behaviour() {
        let read = ReadPolicy::default();
        let payload = json!({
            "content":[{"type":"text","text":"one"},{"type":"image","data":"AAAA"},{"type":"text","text":"two"}],
            "structuredContent":{"k":1},
            "_meta":{"opaque":true}
        });
        assert_eq!(
            read.release(&payload).unwrap(),
            json!({"structured_content":{"k":1},"text":["one","two"]})
        );
        let large = json!({"content":[{"type":"text","text":"x".repeat(MAX_READ_RESPONSE)}]});
        assert_eq!(read.release(&large).unwrap_err().to_string(), UNRELEASABLE);
    }

    #[test]
    fn drop_removes_fields_from_structured_and_json_text() {
        let read = read(
            json!({"tools":{"*":{"result":{"drop":["/logs/*/message","/raw"]}}}}),
            "search_logs",
        );
        let payload = json!({
            "structuredContent":{"logs":[{"id":1,"message":"body"},{"id":2,"message":"body"}],"raw":"x"},
            "content":[
                {"type":"text","text":"{\"logs\":[{\"id\":1,\"message\":\"body\"}],\"raw\":\"x\"}"},
                {"type":"text","text":"plain words stay"},
                {"type":"text","text":"{\"untouched\": true}"}
            ]
        });
        assert_eq!(
            read.release(&payload).unwrap(),
            json!({
                "structured_content":{"logs":[{"id":1},{"id":2}]},
                "text":["{\"logs\":[{\"id\":1}]}","plain words stay","{\"untouched\": true}"]
            })
        );
    }

    #[test]
    fn binary_results_are_rejected_without_echo() {
        let read = read(
            json!({"tools":{"*":{"result":{"reject_binary":true}}}}),
            "t",
        );
        read.release(&json!({"content":[{"type":"text","text":"tabs\tand\r\nlines"}]}))
            .unwrap();
        for payload in [
            json!({"content":[{"type":"text","text":"PNG\u{0}\u{1}secret"}]}),
            json!({"structuredContent":{"blob":"a\u{7}b"}}),
        ] {
            let error = read.release(&payload).unwrap_err().to_string();
            assert_eq!(error, BINARY);
        }
        ReadPolicy::default()
            .release(&json!({"content":[{"type":"text","text":"\u{0}"}]}))
            .unwrap();
    }

    #[test]
    fn windowing_keeps_utf8_and_marks_omitted_bytes() {
        let read = read(
            json!({"tools":{"*":{"result":{"max_text_bytes":1024}}}}),
            "t",
        );
        let text = "é".repeat(2000);
        let released = read
            .release(
                &json!({"content":[{"type":"text","text":text},{"type":"text","text":"tail"}]}),
            )
            .unwrap();
        let texts = released["text"].as_array().unwrap();
        assert_eq!(texts.len(), 2);
        let kept = texts[0].as_str().unwrap();
        assert!(kept.len() <= 1024 && kept.chars().all(|c| c == 'é'));
        assert_eq!(
            texts[1],
            format!(
                "[Hoot shortened this result: {} bytes omitted]",
                4000 - kept.len() + 4
            )
        );
        // Escapes count against the window, so the release limit holds.
        let quotes = read
            .release(&json!({"content":[{"type":"text","text":"\"".repeat(20000)}]}))
            .unwrap();
        assert!(serde_json::to_vec(&quotes).unwrap().len() < 2048);
        // Large structured content is replaced rather than released.
        let read = read_window(30_000);
        let released = read
            .release(&json!({
                "structuredContent":{"blob":"s".repeat(40_000)},
                "content":[{"type":"text","text":"short"}]
            }))
            .unwrap();
        assert!(released["structured_content"].is_null());
        assert_eq!(released["text"][0], "short");
        assert!(
            released["text"][1]
                .as_str()
                .unwrap()
                .contains("structured result")
        );
        assert!(serde_json::to_vec(&released).unwrap().len() <= MAX_READ_RESPONSE);
        // Even a shaped frame cannot exceed its fixed transport ceiling.
        let huge = json!({"content":[{"type":"text","text":"x".repeat(MAX_SHAPED_READ)}]});
        assert_eq!(read.release(&huge).unwrap_err().to_string(), UNRELEASABLE);
    }

    fn read_window(bytes: usize) -> ReadPolicy {
        read(
            json!({"tools":{"*":{"result":{"max_text_bytes":bytes}}}}),
            "t",
        )
    }

    #[test]
    fn glob_handles_stars_and_question_marks() {
        let g = |p: &str, t: &str| {
            glob(
                &p.chars().collect::<Vec<_>>(),
                &t.chars().collect::<Vec<_>>(),
            )
        };
        assert!(g("*.pem", "a/b.pem"));
        assert!(g("id_rsa*", "id_rsa"));
        assert!(g("?.key", "a.key"));
        assert!(!g("?.key", "ab.key"));
        assert!(g("*", ""));
        assert!(!g(".env", ".env.local"));
        assert!(g("a*b*c", "aXbYc"));
        assert!(!g("a*b*c", "aXbY"));
    }
}
