//! The reviewed Apps setup manifest (packages/sdk/SETUP_MANIFEST.md, version
//! 1). Loading fails closed: an unknown version, field kind, condition, auth
//! kind, action, host source or key rejects the whole manifest, and every
//! entry's revision must match the SHA-256 of its canonical JSON.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub(crate) const VERSION: u64 = 1;
/// Host-owned option sources. Version 1 has only the approved channel picker.
pub(crate) const SLACK_CHANNELS: &str = "slack_channels";
pub(crate) const MAX_MULTIPLE: usize = 50;
const MAX_PAGE: u32 = 100;
const MAX_FILE: usize = 1024 * 1024;
const MAX_SECRET: usize = 65536;
const MAX_TEXT: usize = 4096;

#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub(crate) enum AuthKind {
    Oauth2,
    GithubApp,
    ApiKey,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ByteKind {
    Text,
    Secret,
    File,
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuthField {
    pub name: String,
    #[allow(dead_code)]
    label: String,
    pub kind: ByteKind,
    pub max_bytes: usize,
    #[allow(dead_code)]
    accept: Option<String>,
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuthChoice {
    pub id: String,
    pub kind: AuthKind,
    pub oauth: Option<crate::broker::manifest::RegistrationReview>,
    #[allow(dead_code)]
    label: String,
    #[allow(dead_code)]
    description: Option<String>,
    pub fields: Vec<AuthField>,
}

impl AuthChoice {
    pub(super) fn stored_fields(&self) -> bool {
        self.kind == AuthKind::ApiKey
            || (self.kind == AuthKind::GithubApp
                && self.fields.iter().any(|f| f.name == "installation"))
    }
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(untagged)]
pub(crate) enum Scalar {
    Bool(bool),
    Number(f64),
    Text(String),
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(crate) struct Equals {
    pub field: String,
    pub equals: Scalar,
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(crate) struct OneOf {
    pub field: String,
    pub one_of: Vec<Scalar>,
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuthIs {
    pub auth: Vec<String>,
}

#[derive(Deserialize, Debug)]
#[serde(untagged)]
pub(crate) enum Condition {
    Equals(Equals),
    OneOf(OneOf),
    Auth(AuthIs),
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(crate) struct Choice {
    pub value: String,
    #[allow(dead_code)]
    label: String,
    #[allow(dead_code)]
    help: Option<String>,
}

/// Kind-specific keys. Common keys are split off first, so each variant
/// still denies unknown keys.
#[derive(Deserialize, Debug)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum Kind {
    Text {
        min_length: usize,
        max_length: usize,
        multiline: bool,
        pattern: Option<String>,
        #[allow(dead_code)]
        placeholder: Option<String>,
        default: Option<String>,
    },
    Number {
        min: f64,
        max: f64,
        integer: bool,
        default: Option<f64>,
    },
    Secret {
        max_bytes: usize,
    },
    File {
        accept: Vec<String>,
        max_bytes: usize,
    },
    Boolean {
        default: bool,
    },
    Select {
        choices: Vec<Choice>,
        multiple: bool,
        default: Option<String>,
    },
    DynamicSelect {
        source: String,
        inputs: BTreeMap<String, String>,
        multiple: bool,
        #[serde(default)]
        host: bool,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Common {
    id: String,
    #[allow(dead_code)]
    label: String,
    required: bool,
    #[allow(dead_code)]
    help: Option<String>,
    visible_when: Option<Condition>,
}

#[derive(Debug)]
pub(crate) struct Field {
    pub id: String,
    pub required: bool,
    pub visible_when: Option<Condition>,
    pub kind: Kind,
}

impl Field {
    /// Secret and file values live in the vault and are never served.
    pub fn private(&self) -> bool {
        matches!(self.kind, Kind::Secret { .. } | Kind::File { .. })
    }
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(crate) struct Item {
    pub value: String,
    pub label: String,
    pub detail: Option<String>,
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(crate) struct Source {
    pub id: String,
    pub operation: String,
    pub inputs: Vec<String>,
    pub search: bool,
    pub page_size: u32,
    pub item: Item,
    pub value_pattern: Option<String>,
}

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(crate) struct Action {
    pub id: String,
    #[allow(dead_code)]
    label: String,
    pub operation: Option<String>,
    #[allow(dead_code)]
    confirm: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSection {
    id: String,
    #[allow(dead_code)]
    title: String,
    #[allow(dead_code)]
    description: Option<String>,
    fields: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Category {
    Agents,
    Code,
    Issues,
    Observability,
    Other,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NotificationProtocol {
    PawsProjectWebhookV1,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NotificationSetup {
    pub protocol: NotificationProtocol,
    pub origin_operation: Option<String>,
    title: String,
    description: String,
    instructions: String,
    action_credentials_label: Option<String>,
}

impl NotificationSetup {
    fn check(&self) -> Result<()> {
        fn plain(raw: &str, max: usize) -> bool {
            !raw.trim().is_empty()
                && raw.chars().count() <= max
                && !raw
                    .chars()
                    .any(|ch| ch.is_control() || matches!(ch, '<' | '>'))
        }
        ensure!(
            self.origin_operation
                .as_deref()
                .is_none_or(|op| id_like(op, 64, true))
                && plain(&self.title, 80)
                && plain(&self.description, 300)
                && plain(&self.instructions, 300)
                && self
                    .action_credentials_label
                    .as_deref()
                    .is_none_or(|v| plain(v, 80)),
            "invalid notification setup declaration"
        );
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEntry {
    id: String,
    revision: String,
    #[allow(dead_code)]
    display_name: String,
    icon: Option<Icon>,
    #[allow(dead_code)]
    summary: String,
    #[allow(dead_code)]
    category: Category,
    #[allow(dead_code)]
    guide: Vec<String>,
    auth: Vec<AuthChoice>,
    sections: Vec<RawSection>,
    sources: Vec<Source>,
    actions: Vec<Action>,
    notification_setup: Option<NotificationSetup>,
}

/// One validated plugin entry. `raw` is served unchanged to the renderer.
#[derive(Debug)]
pub(crate) struct Entry {
    pub id: String,
    pub revision: String,
    pub raw: Value,
    pub auth: Vec<AuthChoice>,
    pub fields: Vec<Field>,
    pub sources: Vec<Source>,
    pub actions: Vec<Action>,
    pub notification_setup: Option<NotificationSetup>,
}

impl Entry {
    pub fn field(&self, id: &str) -> Option<&Field> {
        self.fields.iter().find(|f| f.id == id)
    }

    pub fn source(&self, id: &str) -> Option<&Source> {
        self.sources.iter().find(|s| s.id == id)
    }

    pub fn choice(&self, id: &str) -> Option<&AuthChoice> {
        self.auth.iter().find(|c| c.id == id)
    }

    /// The connection test read, if the plugin declares one.
    pub fn test_operation(&self) -> Option<&str> {
        self.actions
            .iter()
            .find(|a| a.id == "test")
            .and_then(|a| a.operation.as_deref())
    }

    /// Vault namespace for secret and file setup fields. Auth choice ids
    /// cannot contain ':', so this never collides with a credential form.
    pub fn vault_id(&self) -> String {
        format!("{}:settings", self.id)
    }
}

/// Lowercase hex SHA-256 of the entry without `revision`. serde_json sorts
/// object keys and writes compact JSON, as the SDK's canonical form does.
pub(crate) fn revision(entry: &Value) -> Result<String> {
    let mut rest = entry
        .as_object()
        .context("entry must be an object")?
        .clone();
    rest.remove("revision");
    let text = serde_json::to_string(&Value::Object(rest))?;
    Ok(Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn id_like(s: &str, max: usize, upper: bool) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && s.len() <= max
        && chars.all(|c| {
            c.is_ascii_lowercase()
                || c.is_ascii_digit()
                || c == '_'
                || (upper && c.is_ascii_uppercase())
        })
}

fn field(raw: Value) -> Result<Field> {
    let Value::Object(mut obj) = raw else {
        bail!("field must be an object");
    };
    let mut common = Map::new();
    for key in ["id", "label", "required", "help", "visible_when"] {
        if let Some(value) = obj.remove(key) {
            common.insert(key.into(), value);
        }
    }
    let common: Common = serde_json::from_value(Value::Object(common))?;
    let kind: Kind = serde_json::from_value(Value::Object(obj))?;
    ensure!(id_like(&common.id, 48, true), "invalid field id");
    match &kind {
        Kind::Text {
            min_length,
            max_length,
            default,
            ..
        } => ensure!(
            min_length <= max_length
                && (1..=MAX_TEXT).contains(max_length)
                && default
                    .as_ref()
                    .is_none_or(|d| d.chars().count() <= *max_length),
            "invalid text field"
        ),
        Kind::Number {
            min, max, default, ..
        } => ensure!(
            min.is_finite()
                && max.is_finite()
                && min <= max
                && default.is_none_or(|d| (*min..=*max).contains(&d)),
            "invalid number field"
        ),
        Kind::Secret { max_bytes } => {
            ensure!((1..=MAX_SECRET).contains(max_bytes), "invalid secret field")
        }
        Kind::File { accept, max_bytes } => ensure!(
            (1..=MAX_FILE).contains(max_bytes) && !accept.is_empty(),
            "invalid file field"
        ),
        Kind::Boolean { .. } => ensure!(!common.required, "booleans are never required"),
        Kind::Select {
            choices,
            multiple,
            default,
        } => ensure!(
            !choices.is_empty()
                && default
                    .as_ref()
                    .is_none_or(|d| !multiple && choices.iter().any(|c| &c.value == d)),
            "invalid select field"
        ),
        Kind::DynamicSelect {
            source,
            host,
            inputs,
            ..
        } => ensure!(
            !*host || (source == SLACK_CHANNELS && inputs.is_empty()),
            "unknown host source"
        ),
    }
    Ok(Field {
        id: common.id,
        required: common.required,
        visible_when: common.visible_when,
        kind,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Icon {
    path: String,
    color: String,
}
impl Icon {
    fn valid(&self) -> bool {
        self.path.len() <= 4096
            && self.path.starts_with(['M', 'm'])
            && self.path.bytes().any(|b| b.is_ascii_digit())
            && self
                .path
                .bytes()
                .all(|b| b.is_ascii_digit() || b"MmLlHhVvCcSsQqTtAaZz., +-".contains(&b))
            && self.color.len() == 7
            && self.color.starts_with('#')
            && self.color[1..].bytes().all(|b| b.is_ascii_hexdigit())
    }
}

fn entry(raw: Value) -> Result<Entry> {
    let parsed: RawEntry = serde_json::from_value(raw.clone())?;
    ensure!(
        raw.get("icon").is_none() || parsed.icon.as_ref().is_some_and(Icon::valid),
        "invalid setup icon"
    );
    ensure!(id_like(&parsed.id, 48, false), "invalid plugin id");
    ensure!(
        parsed.revision == revision(&raw)?,
        "setup revision mismatch"
    );
    let mut fields = Vec::new();
    for section in parsed.sections {
        ensure!(id_like(&section.id, 48, false), "invalid section id");
        for raw in section.fields {
            fields.push(field(raw)?);
        }
    }
    let mut seen = BTreeSet::new();
    ensure!(
        fields.iter().all(|f| seen.insert(f.id.as_str())),
        "duplicate field id"
    );
    for choice in &parsed.auth {
        if let Some(review) = &choice.oauth {
            ensure!(
                choice.kind == AuthKind::Oauth2
                    && choice.fields.len() == 1
                    && choice.fields[0].name == "client_id"
                    && choice.fields[0].kind == ByteKind::Text,
                "registration requires public OAuth"
            );
            review.registration.check()?;
        }
        ensure!(id_like(&choice.id, 48, false), "invalid auth choice id");
        ensure!(
            !choice.fields.is_empty()
                && choice
                    .fields
                    .iter()
                    .all(|f| (1..=MAX_FILE).contains(&f.max_bytes)),
            "invalid auth fields"
        );
    }
    for source in &parsed.sources {
        ensure!(
            id_like(&source.id, 48, false)
                && source.id != SLACK_CHANNELS
                && (1..=MAX_PAGE).contains(&source.page_size),
            "invalid source"
        );
    }
    for action in &parsed.actions {
        ensure!(
            matches!(
                action.id.as_str(),
                "connect" | "test" | "rotate" | "disconnect"
            ),
            "unknown action"
        );
        ensure!(
            (action.id == "test") == action.operation.is_some(),
            "only the test action names an operation"
        );
    }
    // Cross references: sources, inputs, conditions and auth choices.
    for f in &fields {
        if let Kind::DynamicSelect {
            source,
            inputs,
            host,
            ..
        } = &f.kind
            && !*host
        {
            let s = parsed
                .sources
                .iter()
                .find(|s| &s.id == source)
                .ok_or_else(|| anyhow!("unknown source"))?;
            let expected: BTreeSet<_> = s.inputs.iter().collect();
            ensure!(
                inputs.keys().collect::<BTreeSet<_>>() == expected
                    && inputs
                        .values()
                        .all(|target| fields.iter().any(|g| &g.id == target)),
                "unbound source inputs"
            );
        }
        match &f.visible_when {
            Some(Condition::Auth(a)) => ensure!(
                a.auth
                    .iter()
                    .all(|id| parsed.auth.iter().any(|c| &c.id == id)),
                "unknown auth condition"
            ),
            Some(
                Condition::Equals(Equals { field, .. }) | Condition::OneOf(OneOf { field, .. }),
            ) => {
                ensure!(
                    field != &f.id && fields.iter().any(|g| &g.id == field),
                    "unknown condition field"
                )
            }
            None => {}
        }
    }
    if let Some(notification) = &parsed.notification_setup {
        notification.check()?;
    }
    Ok(Entry {
        id: parsed.id,
        revision: parsed.revision,
        raw,
        auth: parsed.auth,
        fields,
        sources: parsed.sources,
        actions: parsed.actions,
        notification_setup: parsed.notification_setup,
    })
}

/// Reviewed setup entries and the planners that can serve them. An entry
/// without a planner is inactive: it is listed but cannot be configured.
pub(crate) struct Registry {
    entries: Vec<Entry>,
    planners: BTreeMap<String, crate::plugins::Planner>,
    pub(crate) revisions: BTreeMap<String, i64>,
}

impl Registry {
    pub fn load(json: &str, planners: &[(&'static str, &'static str)]) -> Result<Self> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Manifest {
            version: u64,
            plugins: Vec<Value>,
        }
        let manifest: Manifest = serde_json::from_str(json)?;
        ensure!(
            manifest.version == VERSION,
            "unsupported setup manifest version"
        );
        let entries = manifest
            .plugins
            .into_iter()
            .map(entry)
            .collect::<Result<Vec<_>>>()?;
        let mut ids = BTreeSet::new();
        ensure!(
            entries.iter().all(|e| ids.insert(e.id.clone())),
            "duplicate plugin"
        );
        Ok(Self {
            entries,
            revisions: Default::default(),
            planners: planners
                .iter()
                .map(|(id, js)| ((*id).to_owned(), crate::plugins::Planner::new(id, js)))
                .collect(),
        })
    }

    /// The setup entries built into this binary from `plugins/<id>/setup.ts`.
    pub fn bundled() -> Result<Self> {
        Self::load(
            include_str!(concat!(env!("OUT_DIR"), "/setup.json")),
            include!(concat!(env!("OUT_DIR"), "/planners.rs")),
        )
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn entry(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == id)
    }

    /// The reviewed planner bundle of `id`, labelled with its trusted ID.
    pub fn planner(&self, id: &str) -> Option<crate::plugins::Planner> {
        self.planners.get(id).cloned()
    }

    pub fn install(
        &mut self,
        id: &str,
        planner: crate::plugins::Planner,
        digest: &str,
        revision: i64,
        pixels: Option<String>,
    ) -> Result<()> {
        let entry = self
            .entries
            .iter_mut()
            .find(|e| e.id == id)
            .context("missing setup")?;
        entry.revision = format!(
            "{:x}",
            Sha256::digest(format!("{}:{digest}:{revision}", entry.revision))
        );
        entry.raw["revision"] = Value::String(entry.revision.clone());
        // Archive validation has already checked the pixel count and digest.
        if entry.raw.get("icon").is_none()
            && let Some(pixels) = pixels
        {
            entry.raw["icon"] = Value::String(pixels);
        }
        self.revisions.insert(id.into(), revision);
        self.planners.insert(id.into(), planner);
        Ok(())
    }
}
