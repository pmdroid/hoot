//! Server-side validation of submitted settings against a setup entry. The
//! renderer runs the same rules for feedback, but only this decides what is
//! stored. Dynamic choices are collected here and checked again through
//! their source before anything is written.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Map, Value};
use zeroize::Zeroizing;

use super::manifest::{
    AuthChoice, AuthKind, ByteKind, Condition, Entry, Field, Kind, MAX_MULTIPLE, Scalar,
};

pub(crate) type Fields = BTreeMap<String, Zeroizing<Vec<u8>>>;
/// Longest value accepted for a dynamic option or source input.
pub(crate) const MAX_OPTION: usize = 256;

/// What to do with one write-only value. Omitting a field keeps it.
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum Private {
    Keep,
    Clear,
    Replace {
        value: Zeroizing<String>,
        /// File name, checked against `accept`. Required for file fields.
        #[serde(default)]
        name: Option<String>,
    },
}

/// What to do with the active auth choice's credential fields.
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum Credentials {
    Keep,
    Clear,
    /// Each declared field, as text or base64 for files.
    Replace {
        fields: BTreeMap<String, Zeroizing<String>>,
    },
}

/// The stored state for one plugin connection.
#[derive(Default)]
pub(crate) struct Saved {
    pub details: Map<String, Value>,
    pub revision: i64,
    pub schema_revision: String,
    pub choice: Option<String>,
    pub values: Map<String, Value>,
    pub private: Fields,
    /// Credential fields per API key choice, from the vault.
    pub credentials: BTreeMap<String, Fields>,
}

/// A validated change, ready for option revalidation and commit.
pub(crate) struct Validated {
    pub choice: Option<String>,
    pub values: Map<String, Value>,
    pub private: Fields,
    /// Selected dynamic options: (field id, selected values).
    pub dynamic: Vec<(String, Vec<String>)>,
}

fn printable(s: &str, multiline: bool) -> bool {
    !s.chars()
        .any(|c| c.is_control() && !(multiline && c == '\n'))
}

pub(crate) fn option_value(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_OPTION && printable(s, false)
}

fn scalar_eq(value: &Value, scalar: &Scalar) -> bool {
    match (value, scalar) {
        (Value::Bool(a), Scalar::Bool(b)) => a == b,
        (Value::Number(a), Scalar::Number(b)) => a.as_f64() == Some(*b),
        (Value::String(a), Scalar::Text(b)) => a == b,
        // A multiple select matches when it contains the value.
        (Value::Array(items), s) => items.iter().any(|v| scalar_eq(v, s)),
        _ => false,
    }
}

/// Which fields are visible for these values and auth choice. A condition on
/// a hidden field is false, so chains resolve in declaration-independent order.
pub(crate) fn visible(
    entry: &Entry,
    choice: Option<&str>,
    values: &Map<String, Value>,
) -> BTreeSet<String> {
    let mut shown: BTreeSet<String> = BTreeSet::new();
    // Each pass can only add fields; conditions form a DAG of at most 48 nodes.
    for _ in 0..=entry.fields.len() {
        let before = shown.len();
        for f in &entry.fields {
            let ok = match &f.visible_when {
                None => true,
                Some(Condition::Auth(a)) => choice.is_some_and(|c| a.auth.iter().any(|id| id == c)),
                Some(Condition::Equals(c)) => {
                    shown.contains(&c.field)
                        && values
                            .get(&c.field)
                            .is_some_and(|v| scalar_eq(v, &c.equals))
                }
                Some(Condition::OneOf(c)) => {
                    shown.contains(&c.field)
                        && values
                            .get(&c.field)
                            .is_some_and(|v| c.one_of.iter().any(|s| scalar_eq(v, s)))
                }
            };
            if ok {
                shown.insert(f.id.clone());
            }
        }
        if shown.len() == before {
            break;
        }
    }
    shown
}

fn strings(value: &Value, multiple: bool) -> Result<Vec<String>> {
    let list = match (value, multiple) {
        (Value::String(s), false) => vec![s.clone()],
        (Value::Array(items), true) => items
            .iter()
            .map(|v| v.as_str().map(str::to_owned).context("expected text"))
            .collect::<Result<_>>()?,
        _ => bail!("wrong value shape"),
    };
    let unique: BTreeSet<_> = list.iter().collect();
    ensure!(
        unique.len() == list.len() && list.len() <= MAX_MULTIPLE,
        "invalid selection"
    );
    Ok(list)
}

fn empty(value: &Value) -> bool {
    matches!(value, Value::Null)
        || value.as_str() == Some("")
        || value.as_array().is_some_and(Vec::is_empty)
}

async fn check(
    field: &Field,
    value: &Value,
    dynamic: &mut Vec<(String, Vec<String>)>,
) -> Result<()> {
    match &field.kind {
        Kind::Text {
            min_length,
            max_length,
            multiline,
            pattern,
            ..
        } => {
            let s = value.as_str().context("expected text")?;
            let n = s.chars().count();
            ensure!(
                n >= *min_length && n <= *max_length && printable(s, *multiline),
                "invalid text"
            );
            if let Some(p) = pattern {
                let matched = crate::plugins::whole_matches(p, &[s]).await;
                ensure!(
                    matched == Some(vec![true]),
                    "text does not match its pattern"
                );
            }
        }
        Kind::Number {
            min, max, integer, ..
        } => {
            let n = value.as_f64().context("expected a number")?;
            ensure!(
                n.is_finite() && n >= *min && n <= *max,
                "number out of range"
            );
            ensure!(
                !integer || (n.fract() == 0.0 && n.abs() <= 9007199254740991.0),
                "expected an integer"
            );
        }
        Kind::Boolean { .. } => ensure!(value.is_boolean(), "expected a boolean"),
        Kind::Select {
            choices, multiple, ..
        } => {
            for v in strings(value, *multiple)? {
                ensure!(choices.iter().any(|c| c.value == v), "unknown choice");
            }
        }
        Kind::DynamicSelect { multiple, .. } => {
            let list = strings(value, *multiple)?;
            ensure!(list.iter().all(|v| option_value(v)), "invalid option");
            dynamic.push((field.id.clone(), list));
        }
        Kind::Secret { .. } | Kind::File { .. } => bail!("write-only fields use private actions"),
    }
    Ok(())
}

fn default(field: &Field) -> Option<Value> {
    match &field.kind {
        Kind::Text { default, .. } => default.clone().map(Value::String),
        Kind::Number { default, .. } => {
            default.and_then(serde_json::Number::from_f64).map(|n| {
                // Keep integers integral so stored JSON matches the manifest.
                if n.as_f64().is_some_and(|f| f.fract() == 0.0) {
                    Value::from(n.as_f64().unwrap_or_default() as i64)
                } else {
                    Value::Number(n)
                }
            })
        }
        Kind::Boolean { default } => Some(Value::Bool(*default)),
        Kind::Select { default, .. } => default.clone().map(Value::String),
        _ => None,
    }
}

fn extension_ok(name: &str, accept: &[String]) -> bool {
    let lower = name.to_ascii_lowercase();
    name.len() <= 255
        && printable(name, false)
        && accept.iter().any(|ext| lower.ends_with(ext.as_str()))
}

fn private_bytes(field: &Field, value: &str, name: Option<&str>) -> Result<Zeroizing<Vec<u8>>> {
    let (bytes, max) = match &field.kind {
        Kind::Secret { max_bytes } => {
            ensure!(printable(value, false), "invalid secret");
            (Zeroizing::new(value.as_bytes().to_vec()), *max_bytes)
        }
        Kind::File { accept, max_bytes } => {
            ensure!(
                name.is_some_and(|n| extension_ok(n, accept)),
                "file type not accepted"
            );
            (
                Zeroizing::new(STANDARD.decode(value.as_bytes())?),
                *max_bytes,
            )
        }
        _ => bail!("not a write-only field"),
    };
    ensure!(!bytes.is_empty() && bytes.len() <= max, "invalid length");
    Ok(bytes)
}

/// Validate a full settings submission. `values` holds every non-private
/// field the renderer shows; a missing field takes its default. `private`
/// holds actions for secret and file fields; a missing one is kept.
pub(crate) async fn validate(
    entry: &Entry,
    saved: &Saved,
    choice: Option<&str>,
    mut values: Map<String, Value>,
    mut private: BTreeMap<String, Private>,
) -> Result<Validated> {
    match choice {
        Some(c) => ensure!(entry.choice(c).is_some(), "unknown auth choice"),
        None => ensure!(entry.auth.is_empty(), "choose how to connect"),
    }
    for id in values.keys() {
        ensure!(
            entry.field(id).is_some_and(|f| !f.private()),
            "unknown or write-only field"
        );
    }
    for id in private.keys() {
        ensure!(
            entry.field(id).is_some_and(Field::private),
            "unknown write-only field"
        );
    }
    // Defaults fill missing values before visibility is decided.
    let mut current = Map::new();
    for f in entry.fields.iter().filter(|f| !f.private()) {
        match values.remove(&f.id) {
            Some(v) if !empty(&v) => {
                current.insert(f.id.clone(), v);
            }
            Some(_) | None => {
                if let Some(d) = default(f) {
                    current.insert(f.id.clone(), d);
                }
            }
        }
    }
    let shown = visible(entry, choice, &current);
    let mut out = Validated {
        choice: choice.map(str::to_owned),
        values: Map::new(),
        private: Fields::new(),
        dynamic: Vec::new(),
    };
    for f in &entry.fields {
        let is_shown = shown.contains(&f.id);
        if f.private() {
            let old = saved.private.get(&f.id);
            let next = match private.remove(&f.id).unwrap_or(Private::Keep) {
                Private::Keep => old.cloned(),
                // A hidden field ignores replacement but keeps what is stored.
                _ if !is_shown => old.cloned(),
                Private::Clear => None,
                Private::Replace { value, name } => {
                    Some(private_bytes(f, &value, name.as_deref())?)
                }
            };
            ensure!(
                !(is_shown && f.required && next.is_none()),
                "missing required value"
            );
            if let Some(bytes) = next {
                out.private.insert(f.id.clone(), bytes);
            }
            continue;
        }
        let value = current.get(&f.id).filter(|_| is_shown);
        match value {
            Some(v) => {
                check(f, v, &mut out.dynamic).await?;
                out.values.insert(f.id.clone(), v.clone());
            }
            None => ensure!(!(is_shown && f.required), "missing required value"),
        }
    }
    // Stored values of fields this schema no longer declares stay in place,
    // so rolling back a plugin update can recover them.
    for (id, v) in &saved.values {
        if entry.field(id).is_none() {
            out.values.insert(id.clone(), v.clone());
        }
    }
    Ok(out)
}

/// Validate replacement credential fields for an API key choice. OAuth and
/// GitHub App credentials keep their own flows, which preserve live grants.
pub(crate) fn credentials(
    choice: &AuthChoice,
    raw: BTreeMap<String, Zeroizing<String>>,
) -> Result<Fields> {
    ensure!(
        choice.kind == AuthKind::ApiKey,
        "use the credential flow for this sign-in method"
    );
    credential_fields(choice, raw)
}

pub(super) fn credential_fields(
    choice: &AuthChoice,
    raw: BTreeMap<String, Zeroizing<String>>,
) -> Result<Fields> {
    ensure!(raw.len() == choice.fields.len(), "wrong credential fields");
    let mut fields = Fields::new();
    for spec in &choice.fields {
        let value = raw
            .get(&spec.name)
            .ok_or_else(|| anyhow!("missing credential field"))?;
        let bytes = match spec.kind {
            ByteKind::File => Zeroizing::new(STANDARD.decode(value.as_bytes())?),
            ByteKind::Text | ByteKind::Secret => {
                ensure!(
                    value.bytes().all(|b| b.is_ascii_graphic()),
                    "invalid credential text"
                );
                Zeroizing::new(value.as_bytes().to_vec())
            }
        };
        ensure!(
            !bytes.is_empty() && bytes.len() <= spec.max_bytes,
            "invalid credential length"
        );
        fields.insert(spec.name.clone(), bytes);
    }
    Ok(fields)
}

/// Settings as the renderer may see them: plain values, and for write-only
/// fields only whether something is stored.
pub(crate) fn redacted(entry: &Entry, saved: &Saved) -> Value {
    let stored: Map<String, Value> = entry
        .fields
        .iter()
        .filter(|f| f.private())
        .map(|f| (f.id.clone(), Value::Bool(saved.private.contains_key(&f.id))))
        .collect();
    let values: Map<String, Value> = entry
        .fields
        .iter()
        .filter(|f| !f.private())
        .filter_map(|f| saved.values.get(&f.id).map(|v| (f.id.clone(), v.clone())))
        .collect();
    let credentials: Map<String, Value> = entry
        .auth
        .iter()
        .filter(|c| c.kind == AuthKind::ApiKey || saved.credentials.contains_key(&c.id))
        .map(|c| {
            (
                c.id.clone(),
                Value::Bool(saved.credentials.contains_key(&c.id)),
            )
        })
        .collect();
    serde_json::json!({
        "revision": saved.revision,
        "schema_revision": (!saved.schema_revision.is_empty()).then_some(&saved.schema_revision),
        "auth": saved.choice,
        "values": values,
        "stored": stored,
        "credentials": credentials,
    })
}
