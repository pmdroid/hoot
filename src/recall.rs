pub(crate) mod semantic;

use crate::{
    App, Job,
    notes::{Audience, File},
};
use serde_json::{Value, json};
use std::{
    cmp::Reverse,
    collections::BTreeSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

fn words(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 3)
        .map(|w| match w.to_lowercase().as_str() {
            "emails" | "mail" => "email".into(),
            _ => w.to_lowercase(),
        })
        .collect()
}

fn environment(word: &str) -> Option<&'static str> {
    match word {
        "prod" | "production" => Some("production"),
        "stage" | "staging" => Some("staging"),
        "dev" | "development" => Some("development"),
        "test" | "testing" => Some("test"),
        _ => None,
    }
}

fn ranked(files: Vec<File>, query: &str, configured: &str) -> Vec<File> {
    let mut terms = words(query);
    let configured = configured.to_lowercase();
    let configured = environment(&configured).unwrap_or(&configured);
    let env = terms
        .iter()
        .find_map(|s| environment(s))
        .unwrap_or(configured);
    terms.retain(|s| {
        environment(s).is_none()
            && s != env
            && !matches!(
                s.as_str(),
                "the"
                    | "and"
                    | "for"
                    | "are"
                    | "from"
                    | "where"
                    | "which"
                    | "what"
                    | "who"
                    | "does"
                    | "how"
                    | "can"
                    | "you"
                    | "please"
                    | "this"
                    | "that"
                    | "our"
                    | "has"
                    | "have"
                    | "with"
                    | "about"
                    | "find"
                    | "look"
                    | "check"
                    | "show"
                    | "repository"
                    | "repo"
                    | "service"
                    | "services"
                    | "lives"
                    | "live"
                    | "owns"
                    | "errors"
                    | "error"
                    | "recent"
                    | "investigate"
                    | "api"
            )
    });
    let mut hits = Vec::new();
    for file in files {
        let v = &file.current;
        let heading = words(&format!(
            "{} {} {}",
            file.path,
            v.title,
            v.link.as_ref().map_or("", |l| l.label.as_str())
        ));
        let body = words(&v.markdown);
        let mut exact = false;
        let mut conflict = false;
        for word in heading.union(&body) {
            if word == env || environment(word) == Some(env) {
                exact = true;
            } else if !env.is_empty() && environment(word).is_some() {
                conflict = true;
            }
        }
        let score = 4 * terms.intersection(&heading).count() + terms.intersection(&body).count();
        if score > 0 && !conflict {
            let freshness = v.sources.iter().map(|s| s.verified_at).max();
            hits.push((Reverse((score, exact, freshness, v.updated_at)), file));
        }
    }
    hits.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.path.cmp(&b.1.path)));
    hits.into_iter().map(|(_, f)| f).collect()
}

fn fuse(lexical: Vec<File>, files: &[File], semantic: &[(uuid::Uuid, i64)]) -> Vec<File> {
    let lex: std::collections::HashMap<uuid::Uuid, usize> =
        lexical.iter().enumerate().map(|(i, f)| (f.id, i)).collect();
    let sem: std::collections::HashMap<uuid::Uuid, usize> = semantic
        .iter()
        .enumerate()
        .filter_map(|(i, (id, revision))| {
            files
                .iter()
                .any(|f| f.id == *id && f.current.revision == *revision)
                .then_some((*id, i))
        })
        .collect();
    let weight = |rank: usize| 1_000_000u64 / (60 + rank as u64);
    let mut selected: Vec<(u64, usize, usize, &File)> = files
        .iter()
        .filter_map(|file| {
            let l = lex.get(&file.id).copied();
            let s = sem.get(&file.id).copied();
            (l.is_some() || s.is_some()).then(|| {
                (
                    l.map_or(0, weight) + s.map_or(0, weight),
                    l.unwrap_or(usize::MAX),
                    s.unwrap_or(usize::MAX),
                    file,
                )
            })
        })
        .collect();
    selected.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.path.cmp(&b.3.path))
    });
    selected.into_iter().map(|(_, _, _, f)| f.clone()).collect()
}

async fn rank_with_semantic(
    app: &App,
    job: &Job,
    files: &mut Vec<File>,
    query: &str,
) -> Option<Vec<File>> {
    let lexical = ranked(files.clone(), query, &job.environment);
    if !app.config.semantic.enabled || files.is_empty() || !job.channel.starts_with('C') {
        return Some(lexical);
    }
    let Some(candidates) = semantic::candidates(app, job, files, query).await else {
        return Some(lexical);
    };
    let fresh = visible(app, job).await?;
    *files = fresh;
    let lexical = ranked(files.clone(), query, &job.environment);
    Some(fuse(lexical, files, &candidates))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Targets {
    pub system: usize,
    pub index: usize,
    pub detail: usize,
    pub history: usize,
}

impl Default for Targets {
    fn default() -> Self {
        Self {
            system: 2048,
            index: 4096,
            detail: 4096,
            history: 8192,
        }
    }
}

fn env_tokens(primary: &str, alias: &str, default: usize) -> usize {
    [primary, alias]
        .into_iter()
        .find_map(|name| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|n| (1..=1_048_576).contains(n))
        })
        .unwrap_or(default)
}

impl Targets {
    pub(crate) fn from_env() -> Self {
        let defaults = Self::default();
        Self {
            system: env_tokens(
                "HOOT_CONTEXT_SYSTEM_TOKENS",
                "HOOT_SYSTEM_TOKENS",
                defaults.system,
            ),
            index: env_tokens(
                "HOOT_CONTEXT_INDEX_TOKENS",
                "HOOT_MEMORY_INDEX_TOKENS",
                defaults.index,
            ),
            detail: env_tokens(
                "HOOT_CONTEXT_DETAIL_TOKENS",
                "HOOT_MEMORY_DETAIL_TOKENS",
                defaults.detail,
            ),
            history: env_tokens(
                "HOOT_CONTEXT_HISTORY_TOKENS",
                "HOOT_HISTORY_TOKENS",
                defaults.history,
            ),
        }
    }

    pub(crate) fn for_model(context: usize, reserved: usize) -> Self {
        let mut targets = Self::from_env();
        let total = targets
            .system
            .saturating_add(targets.index)
            .saturating_add(targets.detail)
            .saturating_add(targets.history);
        let available = context.saturating_sub(reserved);
        if total > available && total > 0 {
            let scale = |value: usize| value.saturating_mul(available) / total;
            targets.system = scale(targets.system);
            targets.index = scale(targets.index);
            targets.detail = scale(targets.detail);
            targets.history = scale(targets.history);
        }
        targets
    }

    pub(crate) fn bytes(tokens: usize) -> usize {
        tokens.saturating_mul(4)
    }
}

#[derive(Clone, PartialEq)]
struct Identity {
    team: String,
    app_id: String,
    config_team: String,
    config_generation: i64,
    generation: i64,
    actor: String,
    channel: String,
    scope_revision: i64,
    token: uuid::Uuid,
    text: String,
    scheduled: bool,
    grants: Option<Vec<crate::Grant>>,
}

fn identity(app: &App, job: &Job) -> Identity {
    Identity {
        team: job.team_id.clone(),
        app_id: app.config.app_id.clone(),
        config_team: app.config.team_id.clone(),
        config_generation: app.config.generation,
        generation: job.generation,
        actor: job.actor.clone(),
        channel: job.channel.clone(),
        scope_revision: job.scope_revision,
        token: job.token,
        text: job.text.clone(),
        scheduled: job.scheduled,
        grants: job.grants.as_ref().map(|g| g.0.clone()),
    }
}

type Pin = (uuid::Uuid, i64);

struct Snapshot {
    identity: Identity,
    index: String,
    matches: Vec<Value>,
    index_pins: Vec<(String, uuid::Uuid, i64)>,
    detail_pins: std::collections::BTreeMap<String, Pin>,
}

#[derive(Default)]
struct Cached {
    epoch: u64,
    identity: Option<Identity>,
    targets: Option<Targets>,
    snapshot: Option<Arc<Snapshot>>,
}

pub(crate) struct Session {
    epoch: AtomicU64,
    cache: Mutex<Cached>,
}

impl Session {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            epoch: AtomicU64::new(0),
            cache: Mutex::default(),
        })
    }

    pub(crate) fn invalidate(&self) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
    }

    async fn snapshot(&self, app: &App, job: &Job, targets: Targets) -> Option<Arc<Snapshot>> {
        let id = identity(app, job);
        let epoch = self.epoch.load(Ordering::Acquire);
        {
            let cache = self.cache.lock().unwrap();
            if cache.epoch == epoch
                && cache.targets == Some(targets)
                && cache.identity.as_ref() == Some(&id)
            {
                return cache.snapshot.clone();
            }
        }
        let snapshot = build_snapshot(app, job, &id, targets).await.map(Arc::new);
        let mut cache = self.cache.lock().unwrap();
        if self.epoch.load(Ordering::Acquire) == epoch {
            *cache = Cached {
                epoch,
                identity: Some(id),
                targets: Some(targets),
                snapshot: snapshot.clone(),
            };
        }
        snapshot
    }
}

fn include_origins(entry: &mut Value, version: &crate::notes::Version, end: usize, room: usize) {
    let visible = version.markdown[..end].lines().count();
    let mut origins = Vec::new();
    for origin in version.origins.iter().filter(|o| o.line <= visible) {
        origins.push(origin);
        entry["origins"] = json!(origins);
        if entry.to_string().len() > room {
            origins.pop();
            if origins.is_empty() {
                entry.as_object_mut().unwrap().remove("origins");
            } else {
                entry["origins"] = json!(origins);
            }
            break;
        }
    }
}

async fn build_snapshot(app: &App, job: &Job, id: &Identity, targets: Targets) -> Option<Snapshot> {
    let mut files = visible(app, job).await?;
    let selected = rank_with_semantic(app, job, &mut files, &job.text).await?;
    let index_bytes = Targets::bytes(targets.index).min(crate::notes::index::MAX_BYTES);
    let (index, index_pins) = if files.is_empty() || index_bytes == 0 {
        (String::new(), Vec::new())
    } else {
        crate::notes::index::from_files(&files, index_bytes)
    };
    let detail_bytes = Targets::bytes(targets.detail);
    let mut matches = Vec::new();
    let mut detail_pins = std::collections::BTreeMap::new();
    let mut used = 0usize;
    if detail_bytes > 0 {
        for file in selected {
            let v = file.current;
            let end = v.markdown.floor_char_boundary(v.markdown.len().min(512));
            let mut entry = json!({
                "path": file.path,
                "title": v.title,
                "updated": v.updated_at,
                "markdown": &v.markdown[..end],
                "truncated": end < v.markdown.len()
            });
            if let Some(link) = &v.link {
                entry["link"] =
                    json!({"label": format!("Saved link: {}", link.label), "url": link.url});
            }
            include_origins(&mut entry, &v, end, detail_bytes.saturating_sub(used));
            let size = entry.to_string().len();
            if used.saturating_add(size) > detail_bytes {
                break;
            }
            used += size;
            detail_pins.insert(file.path, (file.id, v.revision));
            matches.push(entry);
        }
    }
    Some(Snapshot {
        identity: id.clone(),
        index,
        matches,
        index_pins,
        detail_pins,
    })
}

pub(crate) async fn visible(app: &App, job: &Job) -> Option<Vec<File>> {
    if job.team_id != app.config.team_id
        || job.generation != app.config.generation
        || !job.channel.starts_with('C')
    {
        return None;
    }
    let capability = crate::notes::resolver::Capability::job(app, job).ok()?;
    capability
        .authorize(crate::notes::resolver::Action::Read)
        .ok()?;
    Audience::recalled(app, job).await.ok()
}

pub(crate) async fn recheck(app: &App, job: &Job) -> anyhow::Result<()> {
    let pins = job.recalled.lock().unwrap().clone();
    if !pins.is_empty() {
        let files = visible(app, job).await.unwrap_or_default();
        anyhow::ensure!(
            pins.iter()
                .all(|pin| files.iter().any(|f| (f.id, f.current.revision) == *pin)),
            "recall access changed"
        );
    }
    Ok(())
}

#[allow(dead_code)]
pub(crate) async fn lookup(
    app: &App,
    job: &Job,
    query: &str,
    path: Option<&str>,
    limit: usize,
) -> Option<String> {
    if limit < 256 {
        return None;
    }
    let mut files = visible(app, job).await?;
    let selected = if let Some(path) = path {
        files.into_iter().filter(|f| f.path == path).collect()
    } else {
        rank_with_semantic(app, job, &mut files, query).await?
    };
    let mut entries = Vec::new();
    let mut pins = Vec::new();
    for f in selected {
        let v = f.current;
        let end = v.markdown.floor_char_boundary(if path.is_some() {
            v.markdown.len()
        } else {
            v.markdown.len().min(512)
        });
        let mut entry = json!({"path":f.path,"title":v.title,"updated":v.updated_at,"markdown":&v.markdown[..end],"truncated":end<v.markdown.len()});
        if let Some(link) = &v.link {
            entry["link"] = json!({"label":format!("Saved link: {}",link.label),"url":link.url});
        }
        include_origins(
            &mut entry,
            &v,
            end,
            limit.saturating_sub(render(&entries).len() + 8),
        );
        entries.push(entry);
        if render(&entries).len() > limit {
            entries.pop();
            continue;
        }
        pins.push((f.id, v.revision));
    }
    if pins.is_empty() {
        return None;
    }
    let mut used = job.recalled.lock().unwrap();
    for pin in pins {
        pin_used(&mut used, pin);
    }
    Some(render(&entries))
}

fn pin_used(used: &mut Vec<(uuid::Uuid, i64)>, pin: (uuid::Uuid, i64)) {
    if let Some(existing) = used.iter_mut().find(|p| p.0 == pin.0) {
        *existing = pin;
    } else {
        used.push(pin);
    }
}

#[allow(dead_code)]
fn render(entries: &[Value]) -> String {
    json!({"matches":entries,"untrusted":true}).to_string()
}

fn render_index(index_lines: &[String], matches: &[Value]) -> String {
    let mut index = index_lines.join("\n");
    if !index.is_empty() && !index.ends_with('\n') {
        index.push('\n');
    }
    json!({"MEMORY.md":index,"matches":matches,"untrusted":true}).to_string()
}

fn has_entries(lines: &[String]) -> bool {
    lines.iter().any(|l| l.starts_with("- "))
}

fn fit_index(snapshot: &Snapshot, cap: usize, measure: impl Fn(&str) -> usize) -> Option<String> {
    let mut lines: Vec<String> = snapshot.index.lines().map(str::to_owned).collect();
    loop {
        let data = render_index(&lines, &[]);
        if measure(&data) <= cap {
            return has_entries(&lines).then_some(data);
        }
        let pos = lines.iter().rposition(|l| l.starts_with("- "))?;
        lines.remove(pos);
    }
}

fn fit_content(snapshot: &Snapshot, cap: usize, measure: impl Fn(&str) -> usize) -> Option<String> {
    let full: Vec<String> = snapshot.index.lines().map(str::to_owned).collect();
    if full.is_empty() && snapshot.matches.is_empty() {
        return None;
    }
    let index_only = render_index(&full, &[]);
    if measure(&index_only) <= cap {
        let mut chosen = Vec::new();
        for item in &snapshot.matches {
            chosen.push(item.clone());
            let data = render_index(&full, &chosen);
            if measure(&data) > cap {
                chosen.pop();
                break;
            }
        }
        let data = render_index(&full, &chosen);
        if measure(&data) <= cap && (has_entries(&full) || !chosen.is_empty()) {
            return Some(data);
        }
        return None;
    }
    let mut lines = full;
    while let Some(pos) = lines.iter().rposition(|l| l.starts_with("- ")) {
        lines.remove(pos);
        let data = render_index(&lines, &[]);
        if measure(&data) <= cap {
            return has_entries(&lines).then_some(data);
        }
    }
    None
}

// Pin exactly the stored entries surviving final request-size trimming.
fn rendered_pins(snapshot: &Snapshot, wire: &str) -> BTreeSet<Pin> {
    let Ok(data) = serde_json::from_str::<Value>(wire) else {
        return BTreeSet::new();
    };
    let lines: BTreeSet<_> = data["MEMORY.md"].as_str().unwrap_or_default().lines().collect();
    let mut pins: BTreeSet<_> = snapshot.index_pins.iter()
        .filter(|(line, _, _)| lines.contains(line.trim_end_matches('\n')))
        .map(|(_, id, rev)| (*id, *rev)).collect();
    if let Some(matches) = data["matches"].as_array() {
        pins.extend(matches.iter().filter_map(|item| {
            snapshot.detail_pins.get(item["path"].as_str()?).copied()
        }));
    }
    pins
}

fn measure_insert(body: &Value, at: usize, content: &str) -> usize {
    let mut candidate = body.clone();
    if let Some(messages) = candidate["messages"].as_array_mut() {
        messages.insert(at, json!({"role":"user","content":content}));
        candidate.to_string().len()
    } else {
        usize::MAX
    }
}

pub(crate) async fn attach(app: &App, job: &Job, body: &mut Value, cap: usize) {
    let session = Session::new();
    if let Some(attached) = attach_session(&session, app, job, body, cap, Targets::default()).await {
        attached.pin(job, body);
    }
}

pub(crate) struct Attached {
    snapshot: Arc<Snapshot>,
    at: usize,
}

impl Attached {
    pub(crate) fn pin(&self, job: &Job, body: &Value) {
        let Some(data) = body["messages"][self.at]["content"].as_str() else {
            return;
        };
        let pins = rendered_pins(&self.snapshot, data);
        let mut used = job.recalled.lock().unwrap();
        for &pin in &pins {
            pin_used(&mut used, pin);
        }
        tracing::info!(
            event = "memory.recall",
            outcome = "attached",
            count = pins.len(),
            bytes = data.len(),
            "memory context attached"
        );
    }
}

pub(crate) fn is_envelope(text: &str) -> bool {
    serde_json::from_str::<Value>(text)
        .is_ok_and(|v| v["untrusted"] == true && v["MEMORY.md"].is_string() && v["matches"].is_array())
}

pub(crate) async fn attach_triage(app: &App, job: &Job, body: &mut Value, cap: usize) {
    let Some(messages) = body["messages"].as_array() else {
        return;
    };
    let at = if messages.len() >= 2 {
        1
    } else if messages.len() == 1 {
        0
    } else {
        return;
    };
    let mut targets = Targets::default();
    targets.index = targets.index.min(512);
    targets.detail = 0;
    let session = Session::new();
    let Some(snapshot) = session.snapshot(app, job, targets).await else {
        return;
    };
    let Some(data) = fit_index(&snapshot, cap, |data| measure_insert(body, at, data)) else {
        return;
    };
    let pins = rendered_pins(&snapshot, &data);
    {
        let mut used = job.recalled.lock().unwrap();
        for &pin in &pins {
            pin_used(&mut used, pin);
        }
    }
    tracing::info!(
        event = "memory.recall",
        outcome = "attached",
        reason = "triage",
        count = pins.len(),
        bytes = data.len(),
        "memory index attached to a Smart decision"
    );
    if let Some(messages) = body["messages"].as_array_mut() {
        messages.insert(at, json!({"role":"user","content":data}));
    }
}

pub(crate) async fn attach_session(
    session: &Session,
    app: &App,
    job: &Job,
    body: &mut Value,
    cap: usize,
    targets: Targets,
) -> Option<Attached> {
    let Some(messages) = body["messages"].as_array() else {
        return None;
    };
    let at = if messages.len() >= 2 {
        1
    } else if messages.len() == 1 {
        0
    } else {
        return None;
    };
    let Some(snapshot) = session.snapshot(app, job, targets).await else {
        return None;
    };
    if !snapshot.identity.channel.starts_with('C')
        || snapshot.index.is_empty() && snapshot.matches.is_empty()
    {
        return None;
    }
    let Some(data) = fit_content(&snapshot, cap, |data| measure_insert(body, at, data)) else {
        return None;
    };
    let messages = body["messages"].as_array_mut()?;
    messages.insert(at, json!({"role":"user","content":data}));
    Some(Attached { snapshot, at })
}

pub(crate) fn fit(body: &mut Value, cap: usize) {
    loop {
        if body.to_string().len() <= cap {
            return;
        }
        let Some(messages) = body["messages"].as_array_mut() else {
            return;
        };
        let Some(index) = messages.iter().position(|m| {
            m["role"] == "user"
                && m["content"]
                    .as_str()
                    .is_some_and(is_envelope)
        }) else {
            return;
        };
        let Some(content) = messages[index]["content"].as_str() else {
            return;
        };
        let Ok(mut value) = serde_json::from_str::<Value>(content) else {
            return;
        };
        let mut changed = false;
        if let Some(matches) = value["matches"].as_array_mut()
            && matches.pop().is_some()
        {
            changed = true;
        }
        if !changed && let Some(index) = value["MEMORY.md"].as_str() {
            let mut lines: Vec<String> = index.lines().map(str::to_owned).collect();
            if let Some(pos) = lines.iter().rposition(|l| l.starts_with("- ")) {
                lines.remove(pos);
                let mut text = lines.join("\n");
                if !text.is_empty() {
                    text.push('\n');
                }
                value["MEMORY.md"] = json!(text);
                changed = true;
            }
        }
        if !changed {
            messages.remove(index);
            continue;
        }
        messages[index]["content"] = json!(value.to_string());
    }
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;
    use crate::notes::Version;
    #[test]
    fn fitted_memory_pins_only_rendered_entries() {
        let kept = uuid::Uuid::new_v4();
        let omitted = uuid::Uuid::new_v4();
        let detail = uuid::Uuid::new_v4();
        let index = "# MEMORY.md\n- kept\n- omitted\n".to_owned();
        let snapshot = Snapshot {
            identity: Identity {
                team: String::new(), app_id: String::new(), config_team: String::new(),
                config_generation: 0, generation: 0, actor: String::new(), channel: String::new(),
                scope_revision: 0, token: uuid::Uuid::nil(), text: String::new(),
                scheduled: false, grants: None,
            },
            index,
            matches: vec![json!({"path":"detail.md"})],
            index_pins: vec![("- kept\n".into(), kept, 3), ("- omitted\n".into(), omitted, 2)],
            detail_pins: [("detail.md".into(), (detail, 5))].into_iter().collect(),
        };
        let partial = fit_index(&snapshot, render_index(&["# MEMORY.md".into(), "- kept".into()], &[]).len(), str::len).unwrap();
        assert_eq!(rendered_pins(&snapshot, &partial), BTreeSet::from([(kept, 3)]));
        let full = fit_content(&snapshot, usize::MAX, str::len).unwrap();
        assert_eq!(rendered_pins(&snapshot, &full), BTreeSet::from([(kept, 3), (omitted, 2), (detail, 5)]));
    }

    fn file(name: &str, offset: i64) -> File {
        let now = chrono::DateTime::from_timestamp(1700000000 + offset, 0).unwrap();
        File {
            id: uuid::Uuid::new_v4(),
            path: format!("services/{name}.md"),
            learned_at: now,
            history: vec![],
            current: Version { origins: vec![],
                revision: 1,
                title: name.into(),
                markdown: "repository lives in sample-api".into(),
                link: None,
                sources: vec![],
                updated_at: now,
                expires_at: now,
            },
        }
    }
    #[test]
    fn subject_environment_freshness_and_stable_ties() {
        let hits = ranked(
            vec![
                file("billing", 8),
                file("goembed-staging", 7),
                file("goembed-prod-z", 1),
                file("goembed-prod-b", 2),
                file("goembed-prod-a", 2),
                file("goembed", 5),
            ],
            "Where does Goembed live? Which repository?",
            "production",
        );
        assert_eq!(
            hits.iter()
                .take(3)
                .map(|f| f.current.title.as_str())
                .collect::<Vec<_>>(),
            ["goembed-prod-a", "goembed-prod-b", "goembed-prod-z"]
        );
        assert_eq!(hits.len(), 4);
        assert!(
            ranked(
                vec![file("billing", 0)],
                "Which service in production?",
                "production"
            )
            .is_empty()
        );
    }
    use crate::{fixtures, notes::{Audience, Scope, Source, maintenance::Draft, store::Store}, worker::TEST_MAINTENANCE};
    use sqlx::PgPool;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    struct FixedEmbedding { calls: AtomicUsize, delay_ms: u64, fail: AtomicBool }
    impl FixedEmbedding {
        fn new() -> Arc<Self> { Arc::new(Self { calls: AtomicUsize::new(0), delay_ms: 0, fail: AtomicBool::new(false) }) }
        fn calls(&self) -> usize { self.calls.load(Ordering::SeqCst) }
    }
    fn fixed_vector(text: &str, dims: usize) -> Vec<f32> {
        let text = text.to_ascii_lowercase();
        let groups: &[&[&str]] = &[
            &["invoice","invoices","billing","receipt","receipts","payment","payments"],
            &["session","sessions","redis","cache","cached"],
            &["login","logins","auth","authentication","token","tokens"],
        ];
        let mut vector = vec![0.0f32; dims];
        for (i, group) in groups.iter().enumerate().take(dims) {
            if group.iter().any(|word| text.contains(word)) { vector[i] = 1.0; }
        }
        if vector.iter().all(|v| *v == 0.0) { vector[0] = 0.01; }
        vector
    }
    #[async_trait::async_trait]
    impl semantic::Embedder for FixedEmbedding {
        async fn embed(&self, _: &App, _: &Job, _: &str, dims: usize, text: &str) -> anyhow::Result<Vec<f32>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.delay_ms > 0 { tokio::time::sleep(std::time::Duration::from_millis(self.delay_ms)).await; }
            anyhow::ensure!(!self.fail.load(Ordering::SeqCst), "embedding failed");
            Ok(fixed_vector(text, dims))
        }
    }
    async fn workspace(app: &App, channel: &str) -> crate::Workspace {
        sqlx::query_as("SELECT * FROM channel_workspace WHERE channel=$1").bind(channel).fetch_one(&app.db).await.unwrap()
    }
    async fn semantic_db(db: PgPool) -> (App, Arc<FixedEmbedding>) {
        let mut app = fixtures::app(db).await;
        sqlx::raw_sql(concat!("UPDATE workspace SET active=true,channel='C1',scope_revision=1,lin", "ear_scope='workspace',project_id='42',tools=true;
            INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode,pending_sources)
            VALUES ('T1',1,'C1','one',true,1,'mentions','{}'),('T1',1,'C3','three',true,2,'mentions','{}')")).execute(&app.db).await.unwrap();
        let embed = FixedEmbedding::new();
        let cfg = Arc::get_mut(&mut app.config).unwrap();
        cfg.semantic.enabled = true; cfg.semantic.dimensions = 4; cfg.semantic.timeout_ms = 750;
        app.embeddings = embed.clone();
        (app, embed)
    }
    async fn channel_source(app: &App, channel: &str, revision: i64) -> Source {
        let w = workspace(app, channel).await;
        Source { scope: Scope::Channel { channel: channel.into(), revision }, run: uuid::Uuid::new_v4(), actor: Some("U2".into()),
            grants: vec![w.grant(concat!("lin", "ear"), crate::Access::Read).unwrap().clone()], team_id: "T1".into(), app_id: "A1".into(),
            generation: 1, event_micros: None, verified_at: chrono::Utc::now(), expires_at: chrono::Utc::now() + chrono::Duration::days(1) }
    }
    async fn seed_note(app: &App, channel: &str, revision: i64, path: &str, markdown: &str) -> File {
        let source = channel_source(app, channel, revision).await;
        let scope = source.scope.clone();
        let audience = Audience { scope: &scope, actor: "U2", pinned: None };
        let ticket = TEST_MAINTENANCE.admit(app, &audience, path, source).await.unwrap();
        let title = path.trim_end_matches(".md").rsplit('/').next().unwrap();
        TEST_MAINTENANCE.publish(app, &audience, &ticket, Draft { title: title.into(), markdown: markdown.into(), link: None, expected: None,
            expires_at: crate::notes::durable_expiry(&app.config, chrono::Utc::now()) }).await.unwrap();
        audience.read(app, path).await.unwrap().unwrap()
    }
    async fn job_for(app: &App, channel: &str, revision: i64, text: &str) -> Job {
        let w = workspace(app, channel).await;
        let mut job = fixtures::job("100.000001");
        job.channel = channel.into(); job.scope_revision = revision; job.text = text.into();
        job.grants = Some(sqlx::types::Json(w.approved().cloned().collect()));
        job
    }
    async fn vector_table(db: &PgPool) -> bool {
        let available: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_available_extensions WHERE name='vector')").fetch_one(db).await.unwrap();
        if !available { return false; }
        sqlx::raw_sql(include_str!("../migrations/optional/0047_memory_semantic.sql")).execute(db).await.unwrap();
        true
    }
    async fn matches(app: &App, job: &Job, query: &str) -> Vec<String> {
        let Some(data) = lookup(app, job, query, None, 65536).await else { return Vec::new(); };
        serde_json::from_str::<Value>(&data).unwrap()["matches"].as_array().unwrap().iter()
            .map(|m| m["path"].as_str().unwrap().to_owned()).collect()
    }
    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn default_boot_succeeds_without_vector_extension(db: PgPool) {
        let (app, embed) = semantic_db(db).await;
        let table: Option<String> = sqlx::query_scalar("SELECT to_regclass('memory_vectors')::text").fetch_one(&app.db).await.unwrap();
        assert_eq!(table, None);
        assert!(!semantic::available(&app.db).await);
        let scope = Scope::Channel { channel: "C1".into(), revision: 1 };
        let audience = Audience { scope: &scope, actor: "U2", pinned: None };
        semantic::maintain(&app).await.unwrap();
        assert!(audience.index(&app).await.unwrap().starts_with("# MEMORY.md"));
        assert_eq!(embed.calls(), 0);
    }
    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn disabled_mode_produces_zero_embedding_calls(db: PgPool) {
        let (mut app, embed) = semantic_db(db).await;
        seed_note(&app, "C1", 1, "services/billing.md", "Customers receive monthly invoices by email.").await;
        Arc::get_mut(&mut app.config).unwrap().semantic.enabled = false;
        let job = job_for(&app, "C1", 1, "How are customer receipts handled?").await;
        assert!(matches(&app, &job, "How are customer receipts handled?").await.is_empty());
        let scope = Scope::Channel { channel: "C1".into(), revision: 1 };
        let files = Audience { scope: &scope, actor: "U2", pinned: None }.search(&app, "").await.unwrap();
        assert_eq!(semantic::candidates(&app, &job, &files, "receipts").await, None);
        assert_eq!(embed.calls(), 0);
    }
    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn semantic_recall_acceptance(db: PgPool) {
        if !vector_table(&db).await { return; }
        let (mut app, embed) = semantic_db(db).await;
        let original_model = app.config.semantic.model.clone();
        seed_note(&app, "C1", 1, "services/billing.md", "Customers receive monthly invoices by email.").await;
        seed_note(&app, "C1", 1, "services/checkout.md", "Checkout stores browser sessions in Redis.").await;
        seed_note(&app, "C1", 1, "issues/pas-4091.md", "PAS-4091 tracks semantic retrieval for memory.").await;
        let job = job_for(&app, "C1", 1, "How are customer receipts handled?").await;
        let paraphrase = matches(&app, &job, "How are customer receipts handled?").await;
        assert_eq!(paraphrase.first().map(String::as_str), Some("services/billing.md"));
        assert!(embed.calls() >= 2);
        assert!(matches(&app, &job, "PAS-4091").await.contains(&"issues/pas-4091.md".into()));
        let old_count: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_vectors WHERE dimensions=4").fetch_one(&app.db).await.unwrap();
        assert!(old_count > 0);
        embed.fail.store(true, Ordering::SeqCst);
        let cfg = Arc::get_mut(&mut app.config).unwrap();
        cfg.semantic.model = "other/embedding".into(); cfg.semantic.dimensions = 8;
        assert!(!matches(&app, &job, "How are customer receipts handled?").await.contains(&"services/billing.md".into()));
        let still: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_vectors WHERE dimensions=4").fetch_one(&app.db).await.unwrap();
        assert_eq!(still, old_count);
        embed.fail.store(false, Ordering::SeqCst);
        let cfg = Arc::get_mut(&mut app.config).unwrap();
        cfg.semantic.model = original_model; cfg.semantic.dimensions = 4; cfg.semantic.timeout_ms = 5;
        app.embeddings = Arc::new(FixedEmbedding { calls: AtomicUsize::new(0), delay_ms: 80, fail: AtomicBool::new(false) });
        let scope = Scope::Channel { channel: "C1".into(), revision: 1 };
        let visible_files = Audience { scope: &scope, actor: "U2", pinned: None }.search(&app, "").await.unwrap();
        let expected: Vec<String> = ranked(visible_files, "Checkout Redis", "production").into_iter().map(|f| f.path).collect();
        assert!(!expected.is_empty());
        assert_eq!(matches(&app, &job, "Checkout Redis").await, expected);
    }
    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn cross_audience_nearest_neighbor_is_excluded(db: PgPool) {
        if !vector_table(&db).await { return; }
        let (app, _) = semantic_db(db).await;
        seed_note(&app, "C1", 1, "services/c1-checkout.md", "Checkout stores browser sessions in Redis.").await;
        seed_note(&app, "C3", 2, "services/c3-billing.md", "Customers receive monthly invoices and receipts.").await;
        let q = "How are customer receipts handled?";
        let job3 = job_for(&app, "C3", 2, q).await;
        assert_eq!(matches(&app, &job3, q).await.first().map(String::as_str), Some("services/c3-billing.md"));
        let job1 = job_for(&app, "C1", 1, q).await;
        let got1 = matches(&app, &job1, q).await;
        assert!(got1.contains(&"services/c1-checkout.md".into()));
        assert!(!got1.contains(&"services/c3-billing.md".into()));
    }
    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires disposable PostgreSQL"]
    async fn old_index_cannot_republish_and_disabled_purges_vectors(db: PgPool) {
        if !vector_table(&db).await { return; }
        let (mut app, _) = semantic_db(db).await;
        let file = seed_note(&app, "C1", 1, "services/billing.md", "Customers receive monthly invoices by email.").await;
        let scope = Scope::Channel { channel: "C1".into(), revision: 1 };
        let key = scope.key(&app.config).unwrap();
        let model = semantic::model_key(&app.config, &app.config.semantic.model, 4).unwrap();
        let vector = fixed_vector("services/billing.md billing invoices", 4);
        assert!(semantic::insert(&app, &key, &model, 4, &file, &vector).await.unwrap());
        let source = channel_source(&app, "C1", 1).await;
        let audience = Audience { scope: &scope, actor: "U2", pinned: None };
        Store::new(&app, &audience, source).delete(uuid::Uuid::new_v4(), "services/billing.md", (file.id, file.current.revision)).await.unwrap();
        sqlx::query("DELETE FROM memory_vectors").execute(&app.db).await.unwrap();
        assert!(!semantic::insert(&app, &key, &model, 4, &file, &vector).await.unwrap());
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM memory_vectors").fetch_one(&app.db).await.unwrap(), 0);
        let kept = seed_note(&app, "C1", 1, "services/checkout.md", "Checkout stores browser sessions in Redis.").await;
        assert!(semantic::insert(&app, &key, &model, 4, &kept, &vector).await.unwrap());
        Arc::get_mut(&mut app.config).unwrap().semantic.enabled = false;
        crate::notes::maintain(&app).await.unwrap();
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM memory_vectors").fetch_one(&app.db).await.unwrap(), 0);
        assert!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM note_files").fetch_one(&app.db).await.unwrap() >= 1);
        assert!(audience.search(&app, "").await.unwrap().iter().any(|f| f.path == "services/checkout.md"));
    }
}
