use super::*;
use crate::{
    Access, App, Job,
    notes::{
        self, Audience, Error as NoteError, File, Scope, Source,
        maintenance::Draft,
        resolver::{Action as NoteAction, Capability},
        store::{Receipt, Store},
    },
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub(super) fn owned(name: &str) -> bool {
    matches!(name, "memory_list" | "memory_read" | "memory_search" | "memory_write" | "memory_edit" | "memory_move" | "memory_delete" | "memory_history")
}
const MAX_PATH: usize = 240;
const MAX_TEXT: usize = 16 * 1024;

#[derive(Deserialize)]#[serde(deny_unknown_fields)]
struct List { cursor: Option<String>, limit: Option<usize> }
#[derive(Deserialize)]#[serde(deny_unknown_fields)]
struct Read { path: String, revision: Option<i64> }
#[derive(Deserialize)]#[serde(deny_unknown_fields)]
struct Search { query: String, cursor: Option<String>, limit: Option<usize> }
#[derive(Deserialize)]#[serde(deny_unknown_fields)]
struct Write { path: String, title: Option<String>, markdown: String, revision: Option<i64> }
#[derive(Deserialize)]#[serde(deny_unknown_fields)]
struct Edit { path: String, old: String, new: String, revision: Option<i64> }
#[derive(Deserialize)]#[serde(deny_unknown_fields)]
struct Move { from: String, to: String, revision: Option<i64> }
#[derive(Deserialize)]#[serde(deny_unknown_fields)]
struct Delete { path: String, revision: Option<i64>, purge: Option<bool> }
#[derive(Deserialize)]#[serde(deny_unknown_fields)]
struct History { path: Option<String>, id: Option<String>, cursor: Option<String>, limit: Option<usize> }

fn page_limit(limit: Option<usize>) -> bool { limit.is_none_or(|n| (1..=100).contains(&n)) }
fn cursor_ok(cursor: &Option<String>) -> bool {
    cursor.as_ref().is_none_or(|c| !c.is_empty() && c.len() <= MAX_PATH && !c.chars().any(char::is_control))
}
fn revision_ok(revision: Option<i64>) -> bool { revision.is_none_or(|r| r > 0) }
fn title_ok(title: &str) -> bool {
    !title.trim().is_empty() && title.len() <= 256
        && title.chars().all(|c| c.is_alphanumeric() || " .,-_()/".contains(c))
        && crate::worker::validate_note(title, 256).is_ok()
}
fn markdown_ok(markdown: &str) -> bool { markdown.len() <= MAX_TEXT && crate::worker::validate_note(markdown, MAX_TEXT).is_ok() }
fn title_for(text: &str, max_bytes: usize) -> String {
    let mapped: String = text.chars().map(|c| if c.is_alphanumeric() || " .,-_()/".contains(c) { c } else { ' ' }).collect();
    let joined = mapped.split_whitespace().collect::<Vec<_>>().join(" ");
    let end = max_bytes.min(joined.len());
    let title = joined[..joined.floor_char_boundary(end)].trim();
    if title.is_empty() { "Saved note".into() } else { title.into() }
}

pub(super) fn valid(name: &str, raw: &str) -> bool {
    if !raw.trim_start().starts_with('{') { return false; }
    match name {
        "memory_list" => serde_json::from_str::<List>(raw).is_ok_and(|a| cursor_ok(&a.cursor) && page_limit(a.limit)),
        "memory_read" => serde_json::from_str::<Read>(raw).is_ok_and(|a| crate::notes::valid_path(&a.path) && revision_ok(a.revision)),
        "memory_search" => serde_json::from_str::<Search>(raw).is_ok_and(|a| !a.query.trim().is_empty() && a.query.len() <= 256 && cursor_ok(&a.cursor) && page_limit(a.limit)),
        "memory_write" => serde_json::from_str::<Write>(raw).is_ok_and(|a| crate::notes::valid_path(&a.path) && a.title.as_deref().is_none_or(title_ok) && markdown_ok(&a.markdown) && revision_ok(a.revision)),
        "memory_edit" => serde_json::from_str::<Edit>(raw).is_ok_and(|a| crate::notes::valid_path(&a.path) && !a.old.is_empty() && a.old.len() <= MAX_TEXT && a.new.len() <= MAX_TEXT && revision_ok(a.revision)),
        "memory_move" => serde_json::from_str::<Move>(raw).is_ok_and(|a| crate::notes::valid_path(&a.from) && crate::notes::valid_path(&a.to) && a.from != a.to && revision_ok(a.revision)),
        "memory_delete" => serde_json::from_str::<Delete>(raw).is_ok_and(|a| crate::notes::valid_path(&a.path) && revision_ok(a.revision)),
        "memory_history" => serde_json::from_str::<History>(raw).is_ok_and(|a| {
            a.path.is_some() != a.id.is_some()
                && a.path.as_deref().is_none_or(crate::notes::valid_path)
                && a.id.as_deref().is_none_or(|id| Uuid::parse_str(id).is_ok() && id.len() <= 36)
                && a.cursor.as_deref().is_none_or(|c| c.parse::<i64>().is_ok_and(|n| n > 0))
                && page_limit(a.limit)
        }),
        _ => false,
    }
}

fn schema(example: Value, properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","examples":[example],"properties":properties,"required":required,"additionalProperties":false})
}
fn text(description: &str, max: usize) -> Value {
    json!({"type":"string","description":description,"maxLength":max,"x-maxUtf8Bytes":max})
}
fn path(description: &str) -> Value { text(description, MAX_PATH) }
fn revision(description: &str) -> Value { json!({"type":"integer","description":description,"minimum":1}) }
fn page() -> Value { json!({"type":"integer","description":"Page size from 1 to 100.","minimum":1,"maximum":100}) }
fn cursor() -> Value { json!({"type":"string","description":"Opaque next marker from the previous page.","maxLength":MAX_PATH}) }

fn output(text: String) -> ToolOutput { ToolOutput::text(text) }
fn finish(tool: &'static str, data: Value) -> Result<ToolOutput, Failure> {
    let outcome = data["status"].as_str().unwrap_or("unavailable");
    let reason = data["reason"].as_str().unwrap_or("ok");
    tracing::info!(event = "memory.tool", tool, outcome, reason, "memory tool");
    Ok(output(data.to_string()))
}
fn rejected(tool: &'static str, reason: &'static str, path: Option<&str>) -> Result<ToolOutput, Failure> {
    let mut data = json!({"status":"rejected","saved":false,"reason":reason});
    if let Some(path) = path { data["path"] = json!(path); }
    finish(tool, data)
}
fn failed(tool: &'static str, error: NoteError, path: Option<&str>, rev: Option<i64>) -> Result<ToolOutput, Failure> {
    let (status, reason) = match error {
        NoteError::Denied => ("rejected", "access_denied"),
        NoteError::Invalid => ("rejected", "invalid"),
        NoteError::Conflict => ("conflict", "conflict"),
        NoteError::Storage => ("unavailable", "storage_unavailable"),
    };
    let mut data = json!({"status":status,"saved":false,"reason":reason});
    if let Some(path) = path { data["path"] = json!(path); }
    if let Some(rev) = rev { data["revision"] = json!(rev); }
    finish(tool, data)
}
fn host_error(tool: &'static str, reason: &'static str) -> Result<ToolOutput, Failure> {
    finish(tool, json!({"status":"rejected","saved":false,"reason":reason}))
}

struct Host<'a> { app: &'a App, job: &'a Job, scope: Scope, source: Option<Source> }
impl<'a> Host<'a> {
    async fn new(app: &'a App, job: &'a Job, write: bool) -> Result<Self, &'static str> {
        let cap = Capability::job(app, job).map_err(|_| "access_denied")?;
        cap.authorize(if write { NoteAction::Write } else { NoteAction::Read }).map_err(|_| if write { "read_only" } else { "access_denied" })?;
        let scope = cap.scope;
        if !write { return Ok(Self { app, job, scope, source: None }); }
        if job.scheduled || job.watch_parent.is_some() { return Err("scheduled_read_only"); }
        let row: Option<(DateTime<Utc>, Option<i64>)> = sqlx::query_as(
            "SELECT received_at,(CASE WHEN ts ~ '^[0-9]{1,12}[.][0-9]{1,6}$'
                THEN (ts::numeric*1000000)::bigint ELSE NULL END)
             FROM queue_runs WHERE id=$1 AND token=$2 AND stage='read' AND admitted
               AND lease_until>now() AND expires_at>now() AND actor=$3 AND channel=$4
               AND team_id=$5 AND generation=$6 AND scope_revision=$7",
        ).bind(job.id).bind(job.token).bind(&job.actor).bind(&job.channel).bind(&job.team_id)
            .bind(job.generation).bind(job.scope_revision).fetch_optional(&app.db).await.map_err(|_| "storage_unavailable")?;
        let Some((received_at, event_micros)) = row else { return Err("access_denied"); };
        let source = Source {
            scope: scope.clone(), run: job.id, actor: Some(job.actor.clone()),
            grants: job.pinned_grants().iter().filter(|g| g.operation == Access::Read).cloned().collect(),
            team_id: job.team_id.clone(), app_id: app.config.app_id.clone(), generation: job.generation,
            event_micros, verified_at: received_at, expires_at: received_at + chrono::Duration::days(30),
        };
        Ok(Self { app, job, scope, source: Some(source) })
    }
    fn audience(&self) -> Audience<'_> { Audience { scope: &self.scope, actor: &self.job.actor, pinned: Some(self.job.pinned_grants()) } }
    fn store(&self, audience: &'a Audience<'_>) -> Store<'a> { Store::new(self.app, audience, self.source.clone().expect("write host")) }
    async fn file(&self, path: &str) -> Result<Option<File>, NoteError> { self.audience().read(self.app, path).await }
    fn pin(&self, files: &[File]) {
        let mut recalled = self.job.recalled.lock().unwrap();
        for file in files {
            let pin = (file.id, file.current.revision);
            if !recalled.contains(&pin) { recalled.push(pin); }
        }
    }
    fn receipt_pins(&self, receipt: &Receipt, deleted: bool) {
        let mut recalled = self.job.recalled.lock().unwrap();
        if deleted {
            recalled.retain(|pin| pin.0 != receipt.id);
            return;
        }
        for pin in recalled.iter_mut() {
            if pin.0 == receipt.id && pin.1 + 1 == receipt.revision { pin.1 = receipt.revision; }
        }
    }
}

fn operation(job: &Job, tool: &str, payload: impl Serialize) -> Uuid {
    let mut hash = Sha256::new();
    hash.update(b"hoot/memory-operation/v1");
    hash.update(job.edit_of.unwrap_or(job.id).as_bytes());
    hash.update(tool.as_bytes());
    hash.update(serde_json::to_vec(&payload).unwrap_or_default());
    let digest = hash.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    Uuid::from_bytes(bytes)
}
fn version(file: &File, revision: i64) -> Option<&notes::Version> {
    file.history.iter().chain(std::iter::once(&file.current)).find(|v| v.revision == revision)
}
fn receipt_json(tool: &'static str, action: &'static str, path: &str, receipt: &Receipt, saved: bool) -> Result<ToolOutput, Failure> {
    finish(tool, json!({"status":"committed","saved":saved,"action":action,"path":path,"id":receipt.id,"revision":receipt.revision,"receipt":hex(&receipt.operation)}))
}
fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

async fn list(host: &Arc<(App, Job)>, _session: &crate::recall::Session, args: List) -> Result<ToolOutput, Failure> {
    let host = match Host::new(&host.0, &host.1, false).await { Ok(h) => h, Err(r) => return host_error("memory_list", r) };
    let mut files = match host.audience().search_current(host.app, "").await { Ok(f) => f, Err(e) => return failed("memory_list", e, None, None) };
    if let Some(cursor) = &args.cursor { files.retain(|f| f.path.as_str() > cursor.as_str()); }
    let limit = args.limit.unwrap_or(50);
    let next = (files.len() > limit).then(|| files[limit - 1].path.clone());
    files.truncate(limit);
    host.pin(&files);
    let items: Vec<Value> = files.into_iter().map(|f| json!({"id":f.id,"path":f.path,"title":f.current.title,"revision":f.current.revision,"updated_at":f.current.updated_at})).collect();
    finish("memory_list", json!({"status":"ok","items":items,"next":next}))
}

async fn read(host: &Arc<(App, Job)>, _session: &crate::recall::Session, args: Read) -> Result<ToolOutput, Failure> {
    let host = match Host::new(&host.0, &host.1, false).await { Ok(h) => h, Err(r) => return host_error("memory_read", r) };
    let loaded = if args.revision.is_some() {
        host.file(&args.path).await
    } else {
        host.audience().read_current(host.app, &args.path).await
    };
    let file = match loaded {
        Ok(Some(f)) => f,
        Ok(None) => return rejected("memory_read", "not_found", Some(&args.path)),
        Err(e) => return failed("memory_read", e, Some(&args.path), None),
    };
    let selected = match args.revision { Some(rev) => version(&file, rev).cloned(), None => Some(file.current.clone()) };
    let Some(version) = selected else { return rejected("memory_read", "not_found", Some(&args.path)); };
    host.pin(std::slice::from_ref(&file));
    let mut data = json!({"status":"ok","path":file.path,"id":file.id,"title":version.title,"revision":version.revision,"markdown":version.markdown,"updated_at":version.updated_at});
    if let Some(link) = version.link { data["link"] = json!({"label":link.label,"url":link.url}); }
    finish("memory_read", data)
}

async fn search(host: &Arc<(App, Job)>, _session: &crate::recall::Session, args: Search) -> Result<ToolOutput, Failure> {
    let host = match Host::new(&host.0, &host.1, false).await { Ok(h) => h, Err(r) => return host_error("memory_search", r) };
    let mut files = match host.audience().search_current(host.app, &args.query).await { Ok(f) => f, Err(e) => return failed("memory_search", e, None, None) };
    if let Some(cursor) = &args.cursor { files.retain(|f| f.path.as_str() > cursor.as_str()); }
    let limit = args.limit.unwrap_or(10);
    let next = (files.len() > limit).then(|| files[limit - 1].path.clone());
    let selected: Vec<File> = files.into_iter().take(limit).collect();
    host.pin(&selected);
    let items: Vec<Value> = selected.into_iter().map(|f| {
        let end = f.current.markdown.floor_char_boundary(f.current.markdown.len().min(1024));
        let mut item = json!({"id":f.id,"path":f.path,"title":f.current.title,"revision":f.current.revision,"updated_at":f.current.updated_at,"markdown":&f.current.markdown[..end],"truncated":end < f.current.markdown.len()});
        if let Some(link) = f.current.link { item["link"] = json!({"label":link.label,"url":link.url}); }
        item
    }).collect();
    finish("memory_search", json!({"status":"ok","items":items,"next":next}))
}

async fn history(host: &Arc<(App, Job)>, _session: &crate::recall::Session, args: History) -> Result<ToolOutput, Failure> {
    let host = match Host::new(&host.0, &host.1, false).await { Ok(h) => h, Err(r) => return host_error("memory_history", r) };
    let file = if let Some(path) = &args.path {
        match host.file(path).await {
            Ok(Some(f)) => Some(f),
            Ok(None) => return rejected("memory_history", "not_found", Some(path)),
            Err(e) => return failed("memory_history", e, Some(path), None),
        }
    } else if let Some(id) = &args.id {
        let id = Uuid::parse_str(id).ok();
        let files = match host.audience().search(host.app, "").await { Ok(f) => f, Err(e) => return failed("memory_history", e, None, None) };
        files.into_iter().find(|f| Some(f.id) == id)
    } else { None };
    let Some(file) = file else { return rejected("memory_history", "not_found", args.path.as_deref()); };
    let cursor = args.cursor.as_deref().and_then(|c| c.parse::<i64>().ok());
    let pin = (file.id, file.current.revision);
    let mut versions: Vec<notes::Version> = std::iter::once(file.current).chain(file.history).collect();
    if let Some(cursor) = cursor { versions.retain(|v| v.revision < cursor); }
    let limit = args.limit.unwrap_or(20);
    let next = (versions.len() > limit).then(|| versions[limit - 1].revision.to_string());
    let items: Vec<Value> = versions.into_iter().take(limit).map(|v| {
        let end = v.markdown.floor_char_boundary(v.markdown.len().min(1024));
        json!({"revision":v.revision,"title":v.title,"updated_at":v.updated_at,"markdown":&v.markdown[..end],"truncated":end < v.markdown.len()})
    }).collect();
    if !items.is_empty() {
        let mut recalled = host.job.recalled.lock().unwrap();
        if !recalled.contains(&pin) { recalled.push(pin); }
    }
    finish("memory_history", json!({"status":"ok","items":items,"next":next}))
}

async fn write(host: &Arc<(App, Job)>, session: &crate::recall::Session, args: Write) -> Result<ToolOutput, Failure> {
    let ctx = match Host::new(&host.0, &host.1, true).await { Ok(h) => h, Err(r) => return host_error("memory_write", r) };
    let title = args.title.clone().or_else(|| args.revision.is_none().then(|| title_for(&args.markdown, 80)));
    if let Some(title) = &title && !title_ok(title) { return rejected("memory_write", "invalid_title", Some(&args.path)); }
    if !markdown_ok(&args.markdown) { return rejected("memory_write", "invalid_content", Some(&args.path)); }
    let audience = ctx.audience();
    let store = ctx.store(&audience);
    if let Some(expected) = args.revision {
        let file = match ctx.file(&args.path).await {
            Ok(Some(f)) => f,
            Ok(None) => return finish("memory_write", json!({"status":"conflict","saved":false,"reason":"not_found","path":args.path})),
            Err(e) => return failed("memory_write", e, Some(&args.path), Some(expected)),
        };
        let Some(base) = version(&file, expected).cloned() else {
            return finish("memory_write", json!({"status":"conflict","saved":false,"reason":"revision_conflict","path":args.path,"revision":expected}));
        };
        let draft = || Draft { title: title.clone().unwrap_or_else(|| base.title.clone()), markdown: args.markdown.clone(), link: base.link.clone(), expected: Some((file.id, base.revision)), expires_at: base.expires_at };
        let op = operation(ctx.job, "memory_write", (&args.path, &title, &args.markdown, expected));
        let result = match store.update(op, &args.path, (file.id, base.revision), draft()).await {
            Err(NoteError::Storage) => store.update(op, &args.path, (file.id, base.revision), draft()).await,
            other => other,
        };
        return match result {
            Ok(receipt) => { session.invalidate(); ctx.receipt_pins(&receipt, false); receipt_json("memory_write", "update", &args.path, &receipt, true) }
            Err(e) => failed("memory_write", e, Some(&args.path), Some(expected)),
        };
    }
    let title = title.unwrap_or_else(|| title_for(&args.markdown, 80));
    let draft = || Draft { title: title.clone(), markdown: args.markdown.clone(), link: None, expected: None, expires_at: crate::notes::durable_expiry(&ctx.app.config, Utc::now()) };
    let op = operation(ctx.job, "memory_write", (&args.path, &title, &args.markdown, None::<i64>));
    let result = match store.create(op, &args.path, draft()).await {
        Err(NoteError::Storage) => store.create(op, &args.path, draft()).await,
        other => other,
    };
    match result {
        Ok(receipt) => { session.invalidate(); receipt_json("memory_write", "create", &args.path, &receipt, true) }
        Err(e) => failed("memory_write", e, Some(&args.path), None),
    }
}

async fn edit(host: &Arc<(App, Job)>, session: &crate::recall::Session, args: Edit) -> Result<ToolOutput, Failure> {
    let ctx = match Host::new(&host.0, &host.1, true).await { Ok(h) => h, Err(r) => return host_error("memory_edit", r) };
    let file = match ctx.file(&args.path).await {
        Ok(Some(f)) => f,
        Ok(None) => return rejected("memory_edit", "not_found", Some(&args.path)),
        Err(e) => return failed("memory_edit", e, Some(&args.path), args.revision),
    };
    let expected = args.revision.unwrap_or(file.current.revision);
    let Some(base) = version(&file, expected).cloned() else {
        return finish("memory_edit", json!({"status":"conflict","saved":false,"reason":"revision_conflict","path":args.path,"revision":expected}));
    };
    let count = base.markdown.matches(&args.old).count();
    if count == 0 { return finish("memory_edit", json!({"status":"rejected","saved":false,"reason":"no_match","path":args.path,"revision":expected})); }
    if count > 1 { return finish("memory_edit", json!({"status":"rejected","saved":false,"reason":"ambiguous_match","path":args.path,"revision":expected})); }
    let markdown = base.markdown.replacen(&args.old, &args.new, 1);
    if !markdown_ok(&markdown) { return rejected("memory_edit", "invalid_content", Some(&args.path)); }
    let audience = ctx.audience();
    let store = ctx.store(&audience);
    let op = operation(ctx.job, "memory_edit", (&args.path, &args.old, &args.new, expected));
    let draft = || Draft { title: base.title.clone(), markdown: markdown.clone(), link: base.link.clone(), expected: Some((file.id, base.revision)), expires_at: base.expires_at };
    let result = match store.update(op, &args.path, (file.id, base.revision), draft()).await {
        Err(NoteError::Storage) => store.update(op, &args.path, (file.id, base.revision), draft()).await,
        other => other,
    };
    match result {
        Ok(receipt) => { session.invalidate(); ctx.receipt_pins(&receipt, false); receipt_json("memory_edit", "edit", &args.path, &receipt, true) }
        Err(e) => failed("memory_edit", e, Some(&args.path), Some(expected)),
    }
}

async fn move_file(host: &Arc<(App, Job)>, session: &crate::recall::Session, args: Move) -> Result<ToolOutput, Failure> {
    let ctx = match Host::new(&host.0, &host.1, true).await { Ok(h) => h, Err(r) => return host_error("memory_move", r) };
    let (file, prior) = match ctx.file(&args.from).await {
        Ok(Some(f)) => (f, None),
        Ok(None) => match ctx.file(&args.to).await {
            Ok(Some(f)) if f.current.revision > 1 => { let prior = f.current.revision - 1; (f, Some(prior)) }
            Ok(_) => return rejected("memory_move", "not_found", Some(&args.from)),
            Err(e) => return failed("memory_move", e, Some(&args.from), args.revision),
        },
        Err(e) => return failed("memory_move", e, Some(&args.from), args.revision),
    };
    let expected = args.revision.or(prior).unwrap_or(file.current.revision);
    let audience = ctx.audience();
    let store = ctx.store(&audience);
    let op = operation(ctx.job, "memory_move", (&args.from, &args.to, expected));
    let result = match store.move_file(op, &args.from, &args.to, (file.id, expected)).await {
        Err(NoteError::Storage) => store.move_file(op, &args.from, &args.to, (file.id, expected)).await,
        other => other,
    };
    match result {
        Ok(receipt) => {
            session.invalidate();
            ctx.receipt_pins(&receipt, false);
            finish("memory_move", json!({"status":"committed","saved":true,"action":"move","from":args.from,"path":args.to,"id":receipt.id,"revision":receipt.revision,"receipt":hex(&receipt.operation)}))
        }
        Err(e) => failed("memory_move", e, Some(&args.from), Some(expected)),
    }
}

async fn delete(host: &Arc<(App, Job)>, session: &crate::recall::Session, args: Delete) -> Result<ToolOutput, Failure> {
    if args.purge == Some(true) {
        return finish("memory_delete", json!({"status":"unavailable","saved":false,"deleted":false,"purged":false,"reason":"purge_unavailable","path":args.path}));
    }
    let ctx = match Host::new(&host.0, &host.1, true).await { Ok(h) => h, Err(r) => return host_error("memory_delete", r) };
    let file = match ctx.file(&args.path).await {
        Ok(Some(f)) => f,
        Ok(None) => return rejected("memory_delete", "not_found", Some(&args.path)),
        Err(e) => return failed("memory_delete", e, Some(&args.path), args.revision),
    };
    let expected = args.revision.unwrap_or(file.current.revision);
    let audience = ctx.audience();
    let store = ctx.store(&audience);
    let op = operation(ctx.job, "memory_delete", (&args.path, expected, false));
    let result = match store.delete(op, &args.path, (file.id, expected)).await {
        Err(NoteError::Storage) => store.delete(op, &args.path, (file.id, expected)).await,
        other => other,
    };
    match result {
        Ok(receipt) => {
            session.invalidate();
            ctx.receipt_pins(&receipt, true);
            finish("memory_delete", json!({"status":"committed","saved":false,"deleted":true,"purged":false,"action":"delete","path":args.path,"id":receipt.id,"revision":receipt.revision,"receipt":hex(&receipt.operation)}))
        }
        Err(e) => failed("memory_delete", e, Some(&args.path), Some(expected)),
    }
}

macro_rules! memory_tool {
    ($handler:ident, $ty:ident, $args:ty, $name:literal, $read_only:expr, $desc:literal, $example:tt, $properties:expr, $required:expr) => {
        struct $ty(Arc<(App, Job)>, Arc<crate::recall::Session>);
        impl Tool for $ty {
            const NAME: &'static str = $name;
            type Args = $args;
            type Output = ToolOutput;
            type Error = Failure;
            fn annotations(&self) -> ToolAnnotations { ToolAnnotations { read_only_hint: Some($read_only), ..Default::default() } }
            fn description(&self) -> String { format!("{} Example arguments: {}", $desc, json!($example)) }
            fn parameters(&self) -> Value { schema(json!($example), $properties, $required) }
            async fn call(&self, _: &mut ToolContext, args: $args) -> Result<ToolOutput, Failure> { $handler(&self.0, &self.1, args).await }
        }
    };
}
memory_tool!(list, ListTool, List, "memory_list", true,
    "List visible MEMORY.md paths in this channel, paged by an opaque next cursor.",
    {"limit":20}, json!({"cursor":cursor(),"limit":page()}), &[]);
memory_tool!(read, ReadTool, Read, "memory_read", true,
    "Read current or historical untrusted Markdown and its committed revision by MEMORY.md path.",
    {"path":"services/checkout.md"}, json!({"path":path("Exact topic/name.md path from the index."),"revision":revision("Optional historical revision to read.")}), &["path"]);
memory_tool!(search, SearchTool, Search, "memory_search", true,
    "Find visible untrusted Markdown notes by scoped lexical substring. Verify with current evidence.",
    {"query":"checkout"}, json!({"query":text("Case-insensitive text up to 256 UTF-8 bytes.",256),"cursor":cursor(),"limit":page()}), &["query"]);
memory_tool!(write, WriteTool, Write, "memory_write", false,
    "Create a channel Markdown note, or replace it at a matching revision. No confirmation; check the committed receipt.",
    {"path":"services/checkout.md","title":"Checkout","markdown":"Checkout uses Redis."}, json!({"path":path("Exact topic/name.md path."),"title":text("Optional short title.",256),"markdown":text("Validated Markdown up to 16 KiB.",MAX_TEXT),"revision":revision("Current revision precondition for replacement.")}), &["path","markdown"]);
memory_tool!(edit, EditTool, Edit, "memory_edit", false,
    "Replace one exact unique occurrence of old text in a channel Markdown note at a matching revision.",
    {"path":"services/checkout.md","old":"Redis","new":"Postgres","revision":1}, json!({"path":path("Exact topic/name.md path."),"old":text("Exact unique text to replace.",MAX_TEXT),"new":text("Replacement text.",MAX_TEXT),"revision":revision("Current revision precondition.")}), &["path","old","new"]);
memory_tool!(move_file, MoveTool, Move, "memory_move", false,
    "Move a channel Markdown note to a new path while preserving its file identity and history.",
    {"from":"services/checkout.md","to":"services/payments.md","revision":1}, json!({"from":path("Current exact topic/name.md path."),"to":path("New exact topic/name.md path."),"revision":revision("Current revision precondition.")}), &["from","to"]);
memory_tool!(delete, DeleteTool, Delete, "memory_delete", false,
    "Delete a channel Markdown note at a matching revision. This is a soft delete, not a purge; purge requests fail closed.",
    {"path":"services/checkout.md","revision":1}, json!({"path":path("Exact topic/name.md path."),"revision":revision("Current revision precondition."),"purge":{"type":"boolean","description":"True requests an explicit purge, which currently fails closed."}}), &["path"]);
memory_tool!(history, HistoryTool, History, "memory_history", true,
    "List visible revisions of a channel Markdown note, paged by an opaque revision cursor.",
    {"path":"services/checkout.md"}, json!({"path":path("Exact topic/name.md path."),"id":{"type":"string","description":"File UUID instead of path.","maxLength":36},"cursor":{"type":"string","description":"Opaque next marker from the previous page.","maxLength":20},"limit":page()}), &[]);

pub(super) fn register(
    builder: rig::AgentBuilder,
    scope: Arc<(App, Job)>,
    session: Arc<crate::recall::Session>,
) -> rig::AgentBuilder {
    let (app, job) = &*scope;
    let Ok(capability) = Capability::job(app, job) else { return builder; };
    if !job.channel.starts_with('C') || job.grants.is_none() { return builder; }
    let builder = builder
        .tool(ListTool(scope.clone(), session.clone()))
        .tool(ReadTool(scope.clone(), session.clone()))
        .tool(SearchTool(scope.clone(), session.clone()))
        .tool(HistoryTool(scope.clone(), session.clone()));
    if capability.allows(NoteAction::Write) {
        builder
            .tool(WriteTool(scope.clone(), session.clone()))
            .tool(EditTool(scope.clone(), session.clone()))
            .tool(MoveTool(scope.clone(), session.clone()))
            .tool(DeleteTool(scope, session))
    } else { builder }
}
