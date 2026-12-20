//! Settings operations independent of HTTP and storage. Plugin code only
//! plans a read and reduces its response. Credentials go to the host reader,
//! never to QuickJS or the browser, and every failure is reported without
//! provider text.
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, ensure};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{
    manifest::{AuthKind, Entry, Kind, Registry, SLACK_CHANNELS, Source},
    store::{Candidate, Change, Credential, Refused, Store, Who},
    values::{self, Credentials, Fields, Private, Saved, option_value},
};

/// Whole option page or connection test, plan to projection.
pub(crate) const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// Pages scanned per selected field when revalidating on save.
pub(crate) const MAX_VALIDATION_PAGES: usize = 5;
/// Reads one save may spend checking selections.
pub(crate) const MAX_VALIDATION_READS: usize = 25;
const MAX_CURSOR: usize = 512;
const MAX_QUERY: usize = 256;
const MAX_LABEL: usize = 200;
const MAX_DETAIL: usize = 300;

/// Performs one approved, read-only request for a plugin's planned step.
/// The broker (PAS-3896) implements this for installed and bundled
/// plugins: it maps the operation to an approved destination and attaches
/// the credential. `credentials` are the API key fields of the active auth
/// choice when the host holds them, or the unsaved fields under test; for
/// OAuth and GitHub App choices it is `None` and the reader uses the stored
/// grant. Errors must not echo provider responses.
#[async_trait]
pub trait Reads: Send + Sync {
    /// A shared connection can require several broker reads before projection.
    async fn connected_test(&self, _plugin: &str, _account: &str) -> Result<Option<Value>> {
        Ok(None)
    }

    async fn read(
        &self,
        plugin: &str,
        operation: &str,
        options: &Map<String, Value>,
        credentials: Option<&Fields>,
    ) -> Result<Value>;

    fn uses_http(&self, _plugin: &str) -> bool {
        false
    }

    /// Whether this reader can perform `plugin`'s approved reads and owns
    /// its credential flows. Unserved entries are shown as unavailable.
    fn serves(&self, _plugin: &str) -> bool {
        true
    }
}

/// Explicitly disabled reader used in fixture tests.
pub struct Unavailable;

#[async_trait]
impl Reads for Unavailable {
    async fn read(
        &self,
        _: &str,
        _: &str,
        _: &Map<String, Value>,
        _: Option<&Fields>,
    ) -> Result<Value> {
        Err(anyhow!("no approved reader"))
    }

    fn serves(&self, _: &str) -> bool {
        false
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Error {
    NotFound,
    Inactive,
    Bad(&'static str),
    Stale,
    Forbidden,
    Limited,
    Login(crate::broker::mcp::Login),
    /// The read failed, timed out or returned an invalid result.
    Unavailable,
    Failed,
}

impl From<anyhow::Error> for Error {
    fn from(_: anyhow::Error) -> Self {
        Self::Failed
    }
}

impl From<Refused> for Error {
    fn from(r: Refused) -> Self {
        match r {
            Refused::Invalid => Self::Bad("Check the credentials and selected account access."),
            Refused::Stale => Self::Stale,
            Refused::Forbidden => Self::Forbidden,
            Refused::Failed => Self::Failed,
        }
    }
}

type Outcome<T> = std::result::Result<T, Error>;

pub(crate) fn connection_ok(id: &str) -> bool {
    let mut chars = id.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && id.len() <= 48
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OptionsRequest {
    pub schema_revision: String,
    pub field: String,
    /// Pending values of the fields bound as source inputs, by field id.
    #[serde(default)]
    pub inputs: BTreeMap<String, String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub cursor: Option<String>,
    /// Use unsaved credentials from a passed test instead of stored ones.
    #[serde(default)]
    pub candidate: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TestRequest {
    pub schema_revision: String,
    pub auth: String,
    #[serde(default)]
    pub values: Map<String, Value>,
    #[serde(default)]
    pub private: BTreeMap<String, Private>,
    /// Unsaved API key fields. Omit to test the stored credentials.
    #[serde(default)]
    pub fields: Option<BTreeMap<String, Zeroizing<String>>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SaveRequest {
    /// The settings revision the form was loaded at, 0 for none.
    pub revision: i64,
    pub schema_revision: String,
    #[serde(default)]
    pub auth: Option<String>,
    #[serde(default)]
    pub values: Map<String, Value>,
    #[serde(default)]
    pub private: BTreeMap<String, Private>,
    #[serde(default)]
    pub credentials: Option<Credentials>,
    /// Save the unsaved credentials from this passed test.
    #[serde(default)]
    pub candidate: Option<Uuid>,
}

pub(crate) struct Host<'a> {
    pub registry: &'a Registry,
    pub store: &'a dyn Store,
    pub reads: &'a dyn Reads,
}

fn scalar_ok(name: &str, value: &Value, page: Option<u32>) -> bool {
    if name == "limit" {
        return value
            .as_u64()
            .is_some_and(|n| n >= 1 && page.is_none_or(|p| n <= u64::from(p)));
    }
    match value {
        Value::Bool(_) => true,
        Value::Number(n) => n.is_i64(),
        Value::String(s) => s.len() <= MAX_CURSOR && !s.chars().any(char::is_control),
        _ => false,
    }
}

// Accept scalar read options or an HTTP connection probe with no plugin-supplied parameters.
fn planned(step: Value, operation: &str, page: Option<u32>) -> Result<Map<String, Value>> {
    if page.is_none()
        && operation.starts_with("setup_")
        && step == json!({"call":{"operation":operation,"params":{},"query":{},"body":null}})
    {
        return Ok(Map::new());
    }
    let Value::Object(mut outer) = step else {
        return Err(anyhow!("unexpected step"));
    };
    ensure!(outer.len() == 1, "unexpected step");
    let Some(Value::Object(mut read)) = outer.remove("read") else {
        return Err(anyhow!("unexpected step"));
    };
    ensure!(
        read.len() == 2 && read.get("operation").and_then(Value::as_str) == Some(operation),
        "mismatched read"
    );
    let Some(Value::Object(options)) = read.remove("options") else {
        return Err(anyhow!("invalid options"));
    };
    ensure!(options.len() <= 16, "too many options");
    for (name, value) in &options {
        ensure!(scalar_ok(name, value, page), "invalid option");
    }
    Ok(options)
}

// Exactly {"done": {"data": {..}, "link": ""}}.
fn finished(step: Value) -> Result<Map<String, Value>> {
    let Value::Object(mut outer) = step else {
        return Err(anyhow!("unexpected step"));
    };
    let Some(Value::Object(mut done)) = outer.remove("done").filter(|_| outer.is_empty()) else {
        return Err(anyhow!("unexpected step"));
    };
    ensure!(
        done.len() == 2 && done.get("link") == Some(&json!("")),
        "invalid result"
    );
    match done.remove("data") {
        Some(Value::Object(data)) => Ok(data),
        _ => Err(anyhow!("invalid result")),
    }
}

fn text(value: Option<&Value>, max: usize) -> Option<String> {
    let s = value?.as_str()?;
    let clean: String = s.chars().filter(|c| !c.is_control()).take(max).collect();
    (!clean.trim().is_empty()).then_some(clean)
}

/// Map a source result to options per the manifest contract.
pub(crate) fn options(
    source: &Source,
    mut data: Map<String, Value>,
) -> Result<(Vec<Value>, Option<String>)> {
    let items = match data.remove("items") {
        Some(Value::Array(items)) => items,
        _ => return Err(anyhow!("invalid option page")),
    };
    let cursor = match data.remove("cursor") {
        None => None,
        Some(Value::String(c))
            if !c.is_empty() && c.len() <= MAX_CURSOR && !c.chars().any(char::is_control) =>
        {
            Some(c)
        }
        Some(_) => return Err(anyhow!("invalid cursor")),
    };
    let mut rows = Vec::new();
    for item in items.iter().take(source.page_size as usize) {
        let (Some(value), Some(label)) = (
            item.get(&source.item.value)
                .and_then(Value::as_str)
                .filter(|v| option_value(v)),
            text(item.get(&source.item.label), MAX_LABEL),
        ) else {
            continue;
        };
        let detail = source
            .item
            .detail
            .as_ref()
            .and_then(|d| text(item.get(d), MAX_DETAIL));
        rows.push((value.to_owned(), label, detail));
    }
    if let Some(p) = &source.value_pattern {
        let values: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
        let keep = crate::plugins::whole_matches(p, &values).context("pattern")?;
        let mut keep = keep.into_iter();
        rows.retain(|_| keep.next().unwrap_or(false));
    }
    let options = rows
        .into_iter()
        .map(|(value, label, detail)| {
            let mut o = json!({"value": value, "label": label});
            if let Some(d) = detail {
                o["detail"] = json!(d);
            }
            o
        })
        .collect();
    Ok((options, cursor))
}

impl Host<'_> {
    pub(super) fn entry(&self, plugin: &str) -> Outcome<(&Entry, crate::plugins::Planner)> {
        let entry = self.registry.entry(plugin).ok_or(Error::NotFound)?;
        let planner = self
            .registry
            .planner(plugin)
            .filter(|_| self.reads.serves(plugin))
            .ok_or(Error::Inactive)?;
        Ok((entry, planner))
    }

    pub(super) fn current(entry: &Entry, schema_revision: &str) -> Outcome<()> {
        if entry.revision == schema_revision {
            Ok(())
        } else {
            Err(Error::Stale)
        }
    }

    /// Plan, perform and reduce one read within `READ_TIMEOUT`.
    async fn read(
        &self,
        entry: &Entry,
        planner: crate::plugins::Planner,
        operation: &str,
        args: Map<String, Value>,
        page: Option<u32>,
        credentials: Option<&Fields>,
    ) -> Outcome<Map<String, Value>> {
        let work = async {
            if self.reads.uses_http(&entry.id) {
                let result = self
                    .reads
                    .read(&entry.id, operation, &args, credentials)
                    .await?;
                return result.as_object().cloned().context("unexpected response");
            }
            let mut input = json!({"operation": operation, "args": args, "results": []});
            let step = planner.run(input.clone()).await?;
            let opts = planned(step, operation, page)?;
            let response = self
                .reads
                .read(&entry.id, operation, &opts, credentials)
                .await?;
            input["results"] = Value::Array(vec![response]);
            finished(planner.run(input).await?)
        };
        match tokio::time::timeout(READ_TIMEOUT, work).await {
            Ok(Ok(data)) => Ok(data),
            Ok(Err(e)) => Err(e
                .downcast::<crate::broker::mcp::Login>()
                .map_or(Error::Unavailable, Error::Login)),
            _ => Err(Error::Unavailable),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn page(
        &self,
        entry: &Entry,
        planner: crate::plugins::Planner,
        source: &Source,
        inputs: &BTreeMap<String, String>,
        query: Option<&str>,
        cursor: Option<&str>,
        credentials: Option<&Fields>,
    ) -> Outcome<(Vec<Value>, Option<String>, bool)> {
        let mut args: Map<String, Value> =
            inputs.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
        args.insert("limit".into(), json!(source.page_size));
        if let Some(q) = query.filter(|_| source.search) {
            args.insert("query".into(), json!(q));
        }
        if let Some(c) = cursor {
            args.insert("cursor".into(), json!(c));
        }
        let data = self
            .read(
                entry,
                planner,
                &source.operation,
                args,
                Some(source.page_size),
                credentials,
            )
            .await?;
        let complete = data.get("complete") != Some(&Value::Bool(false));
        let count = data
            .get("items")
            .and_then(Value::as_array)
            .ok_or(Error::Unavailable)?
            .len();
        let (rows, cursor) = options(source, data).map_err(|_| Error::Unavailable)?;
        let complete = complete && count == rows.len() && cursor.is_none();
        Ok((rows, cursor, complete))
    }

    /// Credentials the reader should use for this choice, if the host holds them.
    fn stored(entry: &Entry, saved: &Saved, choice: Option<&str>) -> Option<Fields> {
        let choice = entry.choice(choice?)?;
        (choice.kind == AuthKind::ApiKey)
            .then(|| saved.credentials.get(&choice.id))
            .flatten()
            .map(|f| f.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
    }

    /// Bind source inputs from pending values keyed by field id.
    fn bind(
        field_inputs: &BTreeMap<String, String>,
        pending: &BTreeMap<String, String>,
    ) -> Outcome<BTreeMap<String, String>> {
        if pending
            .keys()
            .any(|k| !field_inputs.values().any(|f| f == k))
        {
            return Err(Error::Bad("Unexpected option inputs."));
        }
        field_inputs
            .iter()
            .map(|(input, field)| match pending.get(field) {
                Some(v) if option_value(v) => Ok((input.clone(), v.clone())),
                _ => Err(Error::Bad("Choose the fields this list depends on first.")),
            })
            .collect()
    }

    async fn channels(&self) -> Outcome<Vec<Value>> {
        Ok(self
            .store
            .channels()
            .await?
            .into_iter()
            .map(|(id, name)| json!({"value": id, "label": format!("#{name}")}))
            .collect())
    }

    /// Metadata and redacted values for every reviewed entry.
    pub async fn describe(&self, connection: &str) -> Outcome<Value> {
        let mut plugins = Vec::new();
        for entry in self.registry.entries() {
            plugins.push(self.describe_one(entry, connection).await?);
        }
        Ok(
            json!({"version": super::manifest::VERSION, "connection": connection, "plugins": plugins}),
        )
    }

    pub async fn describe_plugin(&self, plugin: &str, connection: &str) -> Outcome<Value> {
        let entry = self.registry.entry(plugin).ok_or(Error::NotFound)?;
        self.describe_one(entry, connection).await
    }

    async fn describe_one(&self, entry: &Entry, connection: &str) -> Outcome<Value> {
        let saved = self.store.load(entry, connection).await?;
        let mut result = json!({
            "setup": entry.raw,
            "active": self.registry.planner(&entry.id).is_some() && self.reads.serves(&entry.id),
            "settings": values::redacted(entry, &saved),
            // Values saved against an older entry must be validated again.
            "needs_review": saved.revision > 0 && saved.schema_revision != entry.revision,
        });
        result.as_object_mut().unwrap().extend(saved.details);
        Ok(result)
    }

    pub async fn options(
        &self,
        who: &Who<'_>,
        plugin: &str,
        connection: &str,
        req: OptionsRequest,
    ) -> Outcome<Value> {
        let (entry, planner) = self.entry(plugin)?;
        if super::shared::bundled(entry) && connection != "shared" {
            return Err(Error::Forbidden);
        }
        Self::current(entry, &req.schema_revision)?;
        let field = entry
            .field(&req.field)
            .ok_or(Error::Bad("Unknown field."))?;
        let Kind::DynamicSelect {
            source,
            inputs,
            host,
            ..
        } = &field.kind
        else {
            return Err(Error::Bad("This field has no option source."));
        };
        if *host {
            debug_assert_eq!(source, SLACK_CHANNELS);
            return Ok(json!({"options": self.channels().await?}));
        }
        let source = entry.source(source).ok_or(Error::Failed)?;
        let bound = Self::bind(inputs, &req.inputs)?;
        let query = req
            .query
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty());
        if query.is_some_and(|q| q.len() > MAX_QUERY || q.chars().any(char::is_control))
            || req
                .cursor
                .as_deref()
                .is_some_and(|c| c.len() > MAX_CURSOR || c.chars().any(char::is_control))
        {
            return Err(Error::Bad("Invalid option request."));
        }
        let credentials = match req.candidate {
            Some(id) => Some(self.candidate(who, entry, connection, id).await?.fields),
            None => {
                let saved = self.store.load(entry, connection).await?;
                Self::stored(entry, &saved, saved.choice.as_deref())
            }
        };
        if !self.store.allow_read(who).await? {
            return Err(Error::Limited);
        }
        let (options, cursor, complete) = self
            .page(
                entry,
                planner,
                source,
                &bound,
                query,
                req.cursor.as_deref(),
                credentials.as_ref(),
            )
            .await?;
        let mut result = json!({"options":options,"cursor":cursor});
        if !complete && cursor.is_none() {
            result["complete"] = json!(false);
        }
        Ok(result)
    }

    async fn candidate(
        &self,
        who: &Who<'_>,
        entry: &Entry,
        connection: &str,
        id: Uuid,
    ) -> Outcome<Candidate> {
        self.store
            .candidate(who, id)
            .await?
            .filter(|c| {
                c.plugin == entry.id
                    && c.connection == connection
                    && c.schema_revision == entry.revision
            })
            .ok_or(Error::Stale)
    }

    /// Run the plugin's test read with stored or unsaved credentials. A pass
    /// with unsaved credentials returns a short-lived candidate id that
    /// options and save accept on any replica.
    pub async fn test(
        &self,
        who: &Who<'_>,
        plugin: &str,
        connection: &str,
        req: TestRequest,
    ) -> Outcome<Value> {
        let (entry, planner) = self.entry(plugin)?;
        if super::shared::bundled(entry) && connection != "shared" {
            return Err(Error::Forbidden);
        }
        Self::current(entry, &req.schema_revision)?;
        let operation = entry
            .test_operation()
            .ok_or(Error::Bad("This app has no connection test."))?;
        let choice = entry
            .choice(&req.auth)
            .ok_or(Error::Bad("Unknown sign-in method."))?;
        let unsaved = match req.fields {
            Some(raw) => Some(
                values::credentials(choice, raw)
                    .map_err(|_| Error::Bad("Check all credential fields and their sizes."))?,
            ),
            None => None,
        };
        let mut account = None;
        let mut credentials: Option<Fields> = match &unsaved {
            Some(f) => Some(f.iter().map(|(k, v)| (k.clone(), v.clone())).collect()),
            None => {
                let saved = self.store.load(entry, connection).await?;
                if super::shared::bundled(entry)
                    && saved.choice.as_deref() != Some(choice.id.as_str())
                {
                    return Err(Error::Bad("Connect this account first."));
                }
                account = saved
                    .details
                    .get("account")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                Self::stored(entry, &saved, Some(&choice.id))
            }
        };
        if choice.kind == AuthKind::ApiKey
            && entry.fields.iter().any(|f| f.private())
            && super::shared::bundled(entry)
        {
            let saved = self.store.load(entry, connection).await?;
            let checked = values::validate(
                entry,
                &saved,
                Some(&choice.id),
                if req.values.is_empty() {
                    saved.values.clone()
                } else {
                    req.values
                },
                req.private,
            )
            .map_err(|_| Error::Bad("Check the connection fields."))?;
            if let Some(keys) = credentials.as_mut() {
                super::reader::supplement(entry, keys, &checked);
            }
        }
        if choice.kind == AuthKind::ApiKey && credentials.is_none() {
            return Err(Error::Bad("Enter credentials to test."));
        }
        if !self.store.allow_read(who).await? {
            return Err(Error::Limited);
        }
        let connected = if let (None, Some(account)) = (&credentials, account) {
            tokio::time::timeout(READ_TIMEOUT, self.reads.connected_test(plugin, &account))
                .await
                .map_err(|_| Error::Unavailable)?
                .map_err(|_| Error::Unavailable)?
        } else {
            None
        };
        let result = match connected {
            Some(Value::Object(data)) => data,
            Some(_) => return Err(Error::Unavailable),
            None => {
                self.read(
                    entry,
                    planner,
                    operation,
                    Map::new(),
                    None,
                    credentials.as_ref(),
                )
                .await?
            }
        };
        if result
            .get("items")
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
            && !result.contains_key("cursor")
        {
            return Err(Error::Bad("No accessible resources were found."));
        }
        let Some(fields) = unsaved else {
            if super::shared::bundled(entry)
                && plugin == "github"
                && operation == "setup_repositories"
            {
                let repositories: Vec<_> = result
                    .get("items")
                    .and_then(Value::as_array)
                    .ok_or(Error::Unavailable)?
                    .iter()
                    .take(30)
                    .map(|item| item["full_name"].as_str().ok_or(Error::Unavailable))
                    .collect::<Outcome<_>>()?;
                return Ok(json!({
                    "ok": true,
                    "repositories": repositories,
                    "possibly_more": result.get("cursor").is_some()
                }));
            }
            return Ok(json!({"ok": true}));
        };
        let id = self
            .store
            .put_candidate(
                who,
                Candidate {
                    plugin: entry.id.clone(),
                    connection: connection.into(),
                    choice: choice.id.clone(),
                    schema_revision: entry.revision.clone(),
                    fields,
                },
            )
            .await?
            .ok_or(Error::Limited)?;
        Ok(
            json!({"ok": true, "candidate": id, "expires_in": super::store::CANDIDATE_TTL.as_secs()}),
        )
    }

    /// Check that every selected dynamic option is still offered.
    pub(super) async fn revalidate(
        &self,
        entry: &Entry,
        planner: crate::plugins::Planner,
        validated: &values::Validated,
        credentials: Option<&Fields>,
    ) -> Outcome<()> {
        let reads = &mut 0usize;
        for (field_id, selected) in &validated.dynamic {
            let field = entry.field(field_id).ok_or(Error::Failed)?;
            let Kind::DynamicSelect {
                source,
                inputs,
                host,
                ..
            } = &field.kind
            else {
                return Err(Error::Failed);
            };
            if *host {
                let offered = self.channels().await?;
                if !selected
                    .iter()
                    .all(|v| offered.iter().any(|o| o["value"] == json!(v)))
                {
                    return Err(Error::Bad("A selected channel is no longer approved."));
                }
                continue;
            }
            let source = entry.source(source).ok_or(Error::Failed)?;
            let pending: BTreeMap<String, String> = inputs
                .values()
                .filter_map(|f| {
                    validated
                        .values
                        .get(f)
                        .and_then(Value::as_str)
                        .map(|v| (f.clone(), v.to_owned()))
                })
                .collect();
            let bound = Self::bind(inputs, &pending)?;
            // A searchable source is asked for each value; any other source
            // is paged once for all of them.
            let searches: Vec<Option<&str>> = if source.search {
                selected.iter().map(|v| Some(v.as_str())).collect()
            } else {
                vec![None]
            };
            let mut missing: BTreeSet<&str> = selected.iter().map(String::as_str).collect();
            for query in searches {
                let mut cursor: Option<String> = None;
                for _ in 0..MAX_VALIDATION_PAGES {
                    if missing.is_empty() || query.is_some_and(|q| !missing.contains(q)) {
                        break;
                    }
                    *reads += 1;
                    if *reads > MAX_VALIDATION_READS {
                        return Err(Error::Bad(
                            "Too many selections to check. Choose fewer options.",
                        ));
                    }
                    let (options, next, _) = self
                        .page(
                            entry,
                            planner.clone(),
                            source,
                            &bound,
                            query,
                            cursor.as_deref(),
                            credentials,
                        )
                        .await?;
                    for o in &options {
                        if let Some(v) = o["value"].as_str() {
                            missing.remove(v);
                        }
                    }
                    match next {
                        Some(c) => cursor = Some(c),
                        None => break,
                    }
                }
            }
            if !missing.is_empty() {
                return Err(Error::Bad(
                    "A selected option is no longer available. Choose it again.",
                ));
            }
        }
        Ok(())
    }

    pub async fn save(
        &self,
        who: &Who<'_>,
        plugin: &str,
        connection: &str,
        req: SaveRequest,
    ) -> Outcome<Value> {
        let (entry, planner) = self.entry(plugin)?;
        if super::shared::bundled(entry) && connection != "shared" {
            return Err(Error::Forbidden);
        }
        Self::current(entry, &req.schema_revision)?;
        let saved = self.store.load(entry, connection).await?;
        if saved.revision != req.revision {
            return Err(Error::Stale);
        }
        let validated =
            values::validate(entry, &saved, req.auth.as_deref(), req.values, req.private)
                .map_err(|_| Error::Bad("Check the highlighted settings and try again."))?;
        let choice = validated.choice.as_deref().and_then(|c| entry.choice(c));
        let api_key = choice.filter(|c| c.kind == AuthKind::ApiKey);
        let (credential, consume, credentials) = match (req.candidate, req.credentials) {
            (Some(id), None | Some(Credentials::Keep)) => {
                let c = self.candidate(who, entry, connection, id).await?;
                if Some(c.choice.as_str()) != validated.choice.as_deref() {
                    return Err(Error::Bad(
                        "The tested credentials are for another sign-in method.",
                    ));
                }
                let copy = c
                    .fields
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                (
                    Credential::Replace(c.choice, c.fields),
                    Some(id),
                    Some(copy),
                )
            }
            (Some(_), Some(_)) => return Err(Error::Bad("Send either tested or new credentials.")),
            (None, None | Some(Credentials::Keep)) => (
                Credential::Keep,
                None,
                Self::stored(entry, &saved, validated.choice.as_deref()),
            ),
            (None, Some(Credentials::Replace { fields })) => {
                let c = api_key.ok_or(Error::Bad("Use the sign-in flow for this method."))?;
                let f = values::credentials(c, fields)
                    .map_err(|_| Error::Bad("Check all credential fields and their sizes."))?;
                let copy = f.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                (Credential::Replace(c.id.clone(), f), None, Some(copy))
            }
            (None, Some(Credentials::Clear)) => {
                let c = api_key.ok_or(Error::Bad("Use the sign-in flow for this method."))?;
                (Credential::Clear(c.id.clone()), None, None)
            }
        };
        let reads = validated.dynamic.iter().any(|(id, _)| {
            matches!(
                entry.field(id).map(|f| &f.kind),
                Some(Kind::DynamicSelect { host: false, .. })
            )
        });
        if api_key.is_some() && credentials.is_none() && reads {
            return Err(Error::Bad("Connect before choosing options."));
        }
        if super::shared::bundled(entry) {
            let mut keys = credentials
                .clone()
                .ok_or(Error::Bad("Enter the keys or use the connect action."))?;
            super::reader::supplement(entry, &mut keys, &validated);
            if !self.store.allow_read(who).await? {
                return Err(Error::Limited);
            }
            self.read(
                entry,
                planner.clone(),
                entry.test_operation().ok_or(Error::Inactive)?,
                Map::new(),
                None,
                Some(&keys),
            )
            .await?;
        }
        self.revalidate(entry, planner, &validated, credentials.as_ref())
            .await?;
        self.store
            .commit(
                who,
                entry,
                connection,
                req.revision,
                Change::Save {
                    schema_revision: entry.revision.clone(),
                    choice: validated.choice,
                    values: validated.values,
                    private: validated.private,
                    credential,
                    consume,
                },
            )
            .await?;
        self.describe_one(entry, connection).await
    }

    /// Delete this connection's settings, setup secrets and API keys. OAuth
    /// grants and GitHub installations keep their own disconnect flow.
    pub async fn disconnect(
        &self,
        who: &Who<'_>,
        plugin: &str,
        connection: &str,
        revision: i64,
    ) -> Outcome<Value> {
        let (entry, _) = self.entry(plugin)?;
        self.store
            .commit(who, entry, connection, revision, Change::Delete)
            .await?;
        self.describe_one(entry, connection).await
    }
}

#[test]
fn http_setup_probe_cannot_redirect_or_supply_request_data() {
    let probe = json!({"call":{"operation":"setup_validate","params":{},"query":{},"body":null}});
    assert!(
        planned(probe.clone(), "setup_validate", None)
            .unwrap()
            .is_empty()
    );
    assert!(planned(probe.clone(), "setup_other", None).is_err());
    assert!(planned(probe.clone(), "setup_validate", Some(1)).is_err());
    for key in ["params", "query", "body", "headers", "url"] {
        let mut modified = probe.clone();
        modified["call"][key] = json!({"override":"value"});
        assert!(planned(modified, "setup_validate", None).is_err());
    }
}
