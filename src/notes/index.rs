//! Bounded virtual MEMORY.md indexes. Entries derive only from authorized
//! committed revisions; cached snapshots are sealed and generation-keyed.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const MAX_LINES: usize = 200;
pub(crate) const MAX_BYTES: usize = 25 * 1024;
#[rustfmt::skip]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Entry {
    pub(super) file_id: Uuid, pub(super) revision: i64, pub(super) path: String,
    pub(super) title: String, pub(super) summary: String, pub(super) topic: String, pub(super) fresh: String,
}
#[derive(Serialize, Deserialize)]
struct Cache {
    entries: Vec<Entry>,
}
struct Page {
    path: String,
    markdown: String,
    label: String,
    first: bool,
}

fn clip(text: &str, max: usize) -> &str {
    &text[..text.floor_char_boundary(max.min(text.len()))]
}
#[rustfmt::skip]
fn escape(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '\\'|'['|']'|'('|')'|'<'|'>'|'`'|'*'|'_' => { out.push('\\'); out.push(c); }
            '\n'|'\r'|'\t' => out.push(' '),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}
#[rustfmt::skip]
impl Entry {
    pub(super) fn from_file(file: &File) -> Self {
        let v = &file.current;
        let title = escape(clip(v.title.trim(), 80));
        let title = if title.is_empty() { "Saved note".into() } else { title };
        let line = v.markdown.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or(&v.title);
        let summary = escape(clip(line, 120));
        let summary = if summary.is_empty() { title.clone() } else { summary };
        let topic = file.path.split('/').next().filter(|_| file.path.contains('/')).unwrap_or("root").to_string();
        let fresh = v.sources.iter().map(|s| s.verified_at).max().unwrap_or(v.updated_at)
            .format("%Y-%m-%dT%H:%M:%SZ").to_string();
        Self { file_id: file.id, revision: v.revision, path: file.path.clone(), title, summary, topic, fresh }
    }
    fn line(&self) -> String {
        format!("- [{}]({}) — topic: {} — fresh: {} — {}\n", self.title, self.path, self.topic, self.fresh, self.summary)
    }
}
#[rustfmt::skip]
fn build(files: &[File]) -> Vec<Entry> {
    let mut entries: Vec<Entry> = files.iter()
        .filter(|f| valid_path(&f.path) && !f.path.starts_with("personal/"))
        .map(Entry::from_file).collect();
    entries.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.file_id.cmp(&b.file_id)));
    entries.dedup_by(|a, b| a.path == b.path);
    entries
}
#[rustfmt::skip]
fn matches(cached: &[Entry], expected: &[Entry]) -> bool {
    cached.len() == expected.len() && cached.iter().zip(expected).all(|(a, b)| {
        a.file_id == b.file_id && a.revision == b.revision && a.path == b.path
    })
}
fn fits(text: &str, lines: usize, bytes: usize) -> bool {
    text.lines().count() <= lines && text.len() <= bytes
}

#[rustfmt::skip]
fn page_path(topic: &str, index: usize, taken: &mut BTreeSet<String>) -> String {
    let mut n = index;
    loop {
        let suffix = if n == 0 { "-index".to_string() } else { format!("-index-{}", n + 1) };
        let keep = 48usize.saturating_sub(suffix.len()).max(1);
        let base = &topic[..topic.floor_char_boundary(topic.len().min(keep))];
        let path = format!("topics/{base}{suffix}.md");
        if valid_path(&path) && taken.insert(path.clone()) { return path; }
        n += 1;
    }
}
#[rustfmt::skip]
fn pages_for(entries: &[Entry], max_lines: usize, max_bytes: usize, taken: &mut BTreeSet<String>) -> Vec<Page> {
    let mut groups: BTreeMap<&str, Vec<&Entry>> = BTreeMap::new();
    for entry in entries { groups.entry(&entry.topic).or_default().push(entry); }
    let mut pages = Vec::new();
    for (topic, group) in groups {
        let header = format!("# MEMORY.md: {topic}\n");
        let mut chunks: Vec<Vec<String>> = Vec::new();
        let mut current = Vec::new();
        let mut bytes = header.len();
        for entry in group {
            let line = entry.line();
            if !current.is_empty() && (current.len() + 2 > max_lines || bytes + line.len() > max_bytes) {
                chunks.push(std::mem::take(&mut current)); bytes = header.len();
            }
            bytes += line.len(); current.push(line);
        }
        if !current.is_empty() { chunks.push(current); }
        let total = chunks.len();
        let paths: Vec<String> = (0..total).map(|i| page_path(topic, i, taken)).collect();
        for (index, chunk) in chunks.into_iter().enumerate() {
            let mut markdown = header.clone();
            for line in chunk { markdown.push_str(&line); }
            if index + 1 < total {
                markdown.push_str(&format!("- [Next: {topic} ({})]({})\n", index + 2, paths[index + 1]));
            }
            let label = if total == 1 { topic.to_string() } else { format!("{topic} ({})", index + 1) };
            pages.push(Page { path: paths[index].clone(), markdown, label, first: index == 0 });
        }
    }
    pages
}
#[rustfmt::skip]
fn layout(entries: &[Entry], tokens: usize) -> (String, Vec<Page>) {
    let max_bytes = tokens.min(MAX_BYTES);
    let header = "# MEMORY.md\n";
    let lines: Vec<String> = entries.iter().map(Entry::line).collect();
    let all = format!("{header}{}", lines.concat());
    if fits(&all, MAX_LINES, max_bytes) { return (all, Vec::new()); }
    let taken: BTreeSet<String> = entries.iter().map(|e| e.path.clone()).collect();
    let mut prefix = 0;
    let mut used = header.len();
    while prefix < entries.len() {
        if prefix + 1 >= MAX_LINES || used + lines[prefix].len() > max_bytes { break; }
        used += lines[prefix].len(); prefix += 1;
    }
    let mut k = prefix.min(entries.len().saturating_sub(1));
    loop {
        let mut taken = taken.clone();
        let pages = pages_for(&entries[k..], MAX_LINES, max_bytes, &mut taken);
        let mut root = String::from(header);
        for line in &lines[..k] { root.push_str(line); }
        for page in pages.iter().filter(|page| page.first) {
            root.push_str(&format!("- [Index: {}]({})\n", page.label, page.path));
        }
        if k == 0 || fits(&root, MAX_LINES, max_bytes) { return (root, pages); }
        k -= 1;
    }
}
pub(super) fn root(entries: &[Entry], tokens: usize) -> String {
    layout(entries, tokens).0
}
pub(crate) fn from_files(files: &[File], bytes: usize) -> (String, Vec<(String, Uuid, i64)>) {
    let entries = build(files);
    let index = root(&entries, bytes);
    let rendered: BTreeSet<_> = index.lines().collect();
    let pins = entries.iter().filter_map(|entry| {
        let line = entry.line();
        rendered.contains(line.trim_end_matches('\n'))
            .then_some((line, entry.file_id, entry.revision))
    }).collect();
    (index, pins)
}
pub(super) fn page(entries: &[Entry], path: &str, tokens: usize) -> Option<String> {
    layout(entries, tokens)
        .1
        .into_iter()
        .find(|p| p.path == path)
        .map(|p| p.markdown)
}

/// Capture authorized files and their generation without publishing.
pub(super) async fn snapshot(app: &App, audience: &Audience<'_>) -> Result<(i64, Vec<Entry>)> {
    let (generation, _, files) = audience.authorized_with_history(app, "", false, None).await?;
    Ok((generation, build(&files)))
}
/// Publish only when the content generation is unchanged; otherwise discard.
#[rustfmt::skip]
pub(super) async fn publish(app: &App, key: &[u8], generation: i64, entries: &[Entry]) -> Result<bool> {
    let bytes = serde_json::to_vec(&Cache { entries: entries.to_vec() }).map_err(|_| Error::Storage)?;
    let sealed = crypto::seal_index(&app.config, key, generation, &bytes)?;
    let mut tx = app.db.begin().await?;
    sqlx::query("INSERT INTO note_scopes(scope) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(key).execute(&mut *tx).await?;
    let updated = sqlx::query("UPDATE note_scopes SET index_sealed=$3 WHERE scope=$1 AND index_generation=$2")
        .bind(key).bind(generation).bind(&sealed).execute(&mut *tx).await?;
    tx.commit().await?;
    let published = updated.rows_affected() == 1;
    tracing::info!(
        event = "notes.index",
        outcome = if published { "published" } else { "stale" },
        count = entries.len(),
        "memory index cache updated"
    );
    Ok(published)
}
#[rustfmt::skip]
impl Audience<'_> {
    async fn index_snapshot(&self, app: &App) -> Result<(i64, Vec<Entry>)> {
        self.verify(app).await?;
        let key = self.scope.key(&app.config)?;
        for _ in 0..8 {
            let (generation, sealed, files) = self.authorized_with_history(app, "", false, None).await?;
            let expected = build(&files);
            if let Some(sealed) = sealed
                && let Ok(bytes) = crypto::open_index(&app.config, &key, generation, &sealed)
                && let Ok(cache) = serde_json::from_slice::<Cache>(&bytes)
                && matches(&cache.entries, &expected)
            { return Ok((generation, cache.entries)); }
            if publish(app, &key, generation, &expected).await? { return Ok((generation, expected)); }
        }
        Err(Error::Conflict)
    }
    pub(crate) async fn index_within(&self, app: &App, tokens: usize) -> Result<String> {
        let (_, entries) = self.index_snapshot(app).await?;
        Ok(root(&entries, tokens))
    }
    pub(crate) async fn index_at(&self, app: &App, generation: i64, tokens: usize) -> Result<Option<String>> {
        let (current, entries) = self.index_snapshot(app).await?;
        Ok((current == generation).then(|| root(&entries, tokens)))
    }
    pub(crate) async fn index_page(&self, app: &App, path: &str, tokens: usize) -> Result<Option<String>> {
        let (_, entries) = self.index_snapshot(app).await?;
        Ok(page(&entries, path, tokens))
    }
}
