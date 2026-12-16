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

struct Snapshot {
    identity: Identity,
    index: String,
    matches: Vec<Value>,
    pins: Vec<(uuid::Uuid, i64)>,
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

async fn build_snapshot(app: &App, job: &Job, id: &Identity, targets: Targets) -> Option<Snapshot> {
    let files = visible(app, job).await?;
    let index_bytes = Targets::bytes(targets.index).min(crate::notes::index::MAX_BYTES);
    let index = if files.is_empty() || index_bytes == 0 {
        String::new()
    } else {
        crate::notes::index::from_files(&files, index_bytes)
    };
    let detail_bytes = Targets::bytes(targets.detail);
    let selected = ranked(files.clone(), &job.text, &job.environment);
    let mut matches = Vec::new();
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
            if let Some(link) = v.link {
                entry["link"] =
                    json!({"label": format!("Saved link: {}", link.label), "url": link.url});
            }
            let size = entry.to_string().len();
            if used.saturating_add(size) > detail_bytes {
                break;
            }
            used += size;
            matches.push(entry);
        }
    }
    let pins = files
        .iter()
        .map(|f| (f.id, f.current.revision))
        .collect::<Vec<_>>();
    Some(Snapshot {
        identity: id.clone(),
        index,
        matches,
        pins,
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

pub(crate) async fn reconcile(app: &App, job: &Job) {
    if job.recalled.lock().unwrap().is_empty() {
        return;
    }
    if let Some(files) = visible(app, job).await {
        let mut pins = job.recalled.lock().unwrap();
        pins.retain_mut(|(id, revision)| {
            if let Some(file) = files.iter().find(|f| f.id == *id) {
                *revision = file.current.revision;
                true
            } else {
                false
            }
        });
    }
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
    let files = visible(app, job).await?;
    let selected = if let Some(path) = path {
        files.into_iter().filter(|f| f.path == path).collect()
    } else {
        ranked(files, query, &job.environment)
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
        if let Some(link) = v.link {
            entry["link"] = json!({"label":format!("Saved link: {}",link.label),"url":link.url});
        }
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
    attach_session(&session, app, job, body, cap, Targets::default()).await;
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
    {
        let mut used = job.recalled.lock().unwrap();
        for pin in &snapshot.pins {
            pin_used(&mut used, *pin);
        }
    }
    tracing::info!(
        event = "memory.recall",
        outcome = "attached",
        reason = "triage",
        count = snapshot.pins.len(),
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
) {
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
    let Some(snapshot) = session.snapshot(app, job, targets).await else {
        return;
    };
    if !snapshot.identity.channel.starts_with('C')
        || snapshot.index.is_empty() && snapshot.matches.is_empty()
    {
        return;
    }
    let Some(data) = fit_content(&snapshot, cap, |data| measure_insert(body, at, data)) else {
        return;
    };
    {
        let mut used = job.recalled.lock().unwrap();
        for pin in &snapshot.pins {
            pin_used(&mut used, *pin);
        }
    }
    tracing::info!(
        event = "memory.recall",
        outcome = "attached",
        count = snapshot.pins.len(),
        bytes = data.len(),
        "memory context attached"
    );
    if let Some(messages) = body["messages"].as_array_mut() {
        messages.insert(at, json!({"role":"user","content":data}));
    }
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
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .is_some_and(|v| v["untrusted"] == true && v.get("matches").is_some())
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
mod tests {
    use super::*;
    use crate::notes::Version;
    fn file(name: &str, offset: i64) -> File {
        let now = chrono::DateTime::from_timestamp(1700000000 + offset, 0).unwrap();
        File {
            id: uuid::Uuid::new_v4(),
            path: format!("services/{name}.md"),
            learned_at: now,
            history: vec![],
            current: Version {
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
}
