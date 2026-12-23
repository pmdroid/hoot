use crate::{App, Job, channels, egress, policy::Operation, worker};
use anyhow::{Context, ensure};
use reqwest::{Response, StatusCode, header};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    io::{self, Read as _},
    sync::{Arc, Mutex as RegistryLock},
    time::Duration,
};
use tokio::sync::Mutex;
use url::Url;

pub(crate) const API: &str = "https://api.github.com";
pub(crate) const ARCHIVES: &str = "https://codeload.github.com";
pub(crate) const SEARCH: &str = "github_cache_search";
pub(crate) const FILE: &str = "github_cache_read_file";

pub(crate) fn is_tool(name: &str) -> bool {
    matches!(name, SEARCH | FILE)
}

const ARCHIVE_BYTES: usize = 24 * 1024 * 1024;
const UNPACKED_BYTES: u64 = 192 * 1024 * 1024;
const TEXT_BYTES: usize = 40 * 1024 * 1024;
const FILE_BYTES: u64 = 128 * 1024;
const PATH_BYTES: usize = 384;
const MATCHES: usize = 12;
const LINES: usize = 24;
const LINE_BYTES: usize = 240;
const DEADLINE: Duration = Duration::from_secs(15);
const REPOSITORIES: usize = 4;

#[derive(Default)]
pub(crate) struct Credential(Option<header::HeaderValue>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Assignment {
    pub(crate) name: String,
    pub(crate) revision: i64,
}

pub(crate) fn valid_repository(name: &str) -> bool {
    let Some((owner, repo)) = name.split_once('/') else {
        return false;
    };
    (1..=39).contains(&owner.len())
        && owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && (1..=100).contains(&repo.len())
        && !matches!(repo, "." | "..")
        && repo
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

impl Credential {
    pub(crate) fn from_env() -> anyhow::Result<Self> {
        let Some(token) = std::env::var_os("HOOT_GITHUB_CACHE_TOKEN") else {
            return Ok(Self::default());
        };
        let token = zeroize::Zeroizing::new(
            token
                .into_string()
                .ok()
                .context("Invalid HOOT_GITHUB_CACHE_TOKEN")?,
        );
        Self::parse(&token)
    }

    fn parse(token: &str) -> anyhow::Result<Self> {
        ensure!(
            (1..=1024).contains(&token.len())
                && token
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_'),
            "Invalid HOOT_GITHUB_CACHE_TOKEN"
        );
        let value = zeroize::Zeroizing::new(format!("Bearer {token}"));
        let mut header = header::HeaderValue::from_str(&value)
            .map_err(|_| anyhow::anyhow!("Invalid HOOT_GITHUB_CACHE_TOKEN"))?;
        header.set_sensitive(true);
        Ok(Self(Some(header)))
    }

    fn request(&self, http: &egress::Client, repo: &str, path: &str) -> reqwest::RequestBuilder {
        let request = http
            .get(format!("{API}/repos/{repo}/{path}"))
            .header(header::CACHE_CONTROL, "no-cache");
        if let Some(authorization) = &self.0 {
            request.header(header::AUTHORIZATION, authorization.clone())
        } else {
            request
        }
    }

    async fn head(&self, http: &egress::Client, repo: &str) -> Result<String, Unavailable> {
        let response = github_response(
            self.request(http, repo, "commits/HEAD")
                .header(header::ACCEPT, "application/vnd.github.sha")
                .send()
                .await?,
        )?;
        if response.status() != StatusCode::OK {
            return Err(Unavailable::Repository);
        }
        let body = body(response, 41, Unavailable::GitHub).await?;
        let commit = std::str::from_utf8(&body)
            .map_err(|_| Unavailable::GitHub)?
            .trim_end_matches('\n');
        if commit.len() != 40 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Unavailable::GitHub);
        }
        Ok(commit.to_owned())
    }

    async fn download(
        &self,
        app: &App,
        job: &Job,
        repo: &Assignment,
        commit: String,
    ) -> Result<Snapshot, Unavailable> {
        let response = github_response(
            self.request(&app.egress, &repo.name, &format!("tarball/{commit}"))
                .send()
                .await?,
        )?;
        if response.status() != StatusCode::FOUND {
            return Err(Unavailable::GitHub);
        }
        let url = archive_url(response.headers()).ok_or(Unavailable::GitHub)?;
        authorize(app, job, repo).await?;
        let response = github_response(app.egress.get(url).send().await?)?;
        if response.status() != StatusCode::OK {
            return Err(Unavailable::GitHub);
        }
        let archive = body(response, ARCHIVE_BYTES, Unavailable::Size).await?;
        let files = tokio::task::spawn_blocking(move || read_archive(&archive))
            .await
            .map_err(|_| Unavailable::Archive)?
            .map_err(|_| Unavailable::Archive)?;
        Ok(Snapshot { commit, files })
    }
}

fn archive_url(headers: &header::HeaderMap) -> Option<Url> {
    let url = Url::parse(headers.get(header::LOCATION)?.to_str().ok()?).ok()?;
    (url.origin().ascii_serialization() == ARCHIVES
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && egress::admit(&url).is_ok())
    .then_some(url)
}

fn github_response(response: Response) -> Result<Response, Unavailable> {
    match response.status() {
        StatusCode::TOO_MANY_REQUESTS => Err(Unavailable::RateLimited),
        StatusCode::FORBIDDEN
            if response
                .headers()
                .get("x-ratelimit-remaining")
                .is_some_and(|n| n == "0")
                || response.headers().contains_key(header::RETRY_AFTER) =>
        {
            Err(Unavailable::RateLimited)
        }
        StatusCode::UNAUTHORIZED
        | StatusCode::FORBIDDEN
        | StatusCode::NOT_FOUND
        | StatusCode::GONE
        | StatusCode::CONFLICT
        | StatusCode::MOVED_PERMANENTLY => Err(Unavailable::Repository),
        status if status.is_server_error() => Err(Unavailable::GitHub),
        _ => Ok(response),
    }
}

async fn body(
    mut response: Response,
    limit: usize,
    too_large: Unavailable,
) -> Result<Vec<u8>, Unavailable> {
    let mut bytes = Vec::new();
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(too_large);
    }
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > limit - bytes.len() {
            return Err(too_large);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[derive(Clone, Copy, Debug)]
enum Unavailable {
    Scope,
    Restricted,
    Network,
    Repository,
    RateLimited,
    GitHub,
    Size,
    Archive,
    Timeout,
    Changed,
    Busy,
}

impl Unavailable {
    fn reason(self) -> &'static str {
        match self {
            Self::Scope => "channel_access_unavailable",
            Self::Restricted => "repository_restricted_by_channel",
            Self::Network => "destination_restricted",
            Self::Repository => "repository_missing_or_access_revoked",
            Self::RateLimited => "github_rate_limited",
            Self::GitHub => "github_unavailable",
            Self::Size => "archive_too_large",
            Self::Archive => "archive_unreadable_or_over_limit",
            Self::Timeout => "cache_check_timed_out",
            Self::Changed => "default_branch_changed_during_refresh",
            Self::Busy => "cache_busy",
        }
    }

    fn result(self) -> Value {
        json!({"status":"unavailable","operation_failed":true,"reason":self.reason()})
    }
}

impl From<reqwest::Error> for Unavailable {
    fn from(_: reqwest::Error) -> Self {
        Self::GitHub
    }
}

struct Snapshot {
    commit: String,
    files: BTreeMap<String, String>,
}

#[derive(Default)]
pub(crate) struct Cache {
    entries: RegistryLock<VecDeque<(String, Arc<Entry>)>>,
}

#[derive(Default)]
struct Entry {
    snapshot: Mutex<Option<Snapshot>>,
}

impl Cache {
    fn entry(&self, repo: &str) -> Result<Arc<Entry>, Unavailable> {
        let mut entries = self.entries.lock().map_err(|_| Unavailable::Busy)?;
        if let Some(index) = entries.iter().position(|(name, _)| name == repo) {
            let entry = entries.remove(index).ok_or(Unavailable::Busy)?;
            let result = entry.1.clone();
            entries.push_front(entry);
            return Ok(result);
        }
        if entries.len() >= REPOSITORIES {
            let index = entries
                .iter()
                .rposition(|(_, entry)| Arc::strong_count(entry) == 1)
                .ok_or(Unavailable::Busy)?;
            entries.remove(index);
        }
        let entry = Arc::new(Entry::default());
        entries.push_front((repo.to_owned(), entry.clone()));
        Ok(entry)
    }
}

pub(crate) enum Read {
    Search(crate::tools::RepoSearch),
    File(crate::tools::RepoFile),
}

pub(crate) async fn run(
    app: &App,
    job: &Job,
    setting: Option<&channels::github_cache::Setting>,
    query: Read,
) -> Value {
    let repository = match &query {
        Read::Search(args) => &args.repository,
        Read::File(args) => &args.repository,
    };
    let Some(setting) = setting else {
        return Unavailable::Scope.result();
    };
    let Some(repo) = setting.assignment(repository) else {
        return Unavailable::Restricted.result();
    };
    let entry = match app.github_cache.entry(&repo.name) {
        Ok(entry) => entry,
        Err(reason) => return reason.result(),
    };
    let remaining = (job.deadline - chrono::Utc::now())
        .to_std()
        .unwrap_or_default()
        .saturating_sub(Duration::from_secs(2));
    let until = tokio::time::Instant::now() + DEADLINE.min(remaining);
    let result = entry.read(app, job, &repo, query, until).await;
    result.unwrap_or_else(Unavailable::result)
}

async fn network_allowed(app: &App, job: &Job, origin: &str) -> Result<(), Unavailable> {
    if channels::network_allowed(app, &job.team_id, job.generation, &job.channel, origin)
        .await
        .map_err(|_| Unavailable::Scope)?
    {
        return Ok(());
    }
    let _ = channels::audit_network_denied(app, job, "destination_restricted").await;
    Err(Unavailable::Network)
}

async fn authorize(app: &App, job: &Job, assignment: &Assignment) -> Result<(), Unavailable> {
    if channels::github_cache::offered(app, job)
        .await
        .and_then(|setting| setting.assignment(&assignment.name))
        .as_ref()
        != Some(assignment)
    {
        return Err(Unavailable::Scope);
    }
    worker::authorized(app, job, &[Operation::ModelInput])
        .await
        .map_err(|_| Unavailable::Scope)?;
    network_allowed(app, job, API).await?;
    network_allowed(app, job, ARCHIVES).await
}

impl Entry {
    async fn read(
        &self,
        app: &App,
        job: &Job,
        repo: &Assignment,
        query: Read,
        until: tokio::time::Instant,
    ) -> Result<Value, Unavailable> {
        let credential = &app.config.github_cache_credential;
        self.query(
            &repo.name,
            query,
            until,
            async || {
                authorize(app, job, repo).await?;
                credential.head(&app.egress, &repo.name).await
            },
            async |commit| {
                let snapshot = credential.download(app, job, repo, commit).await?;
                authorize(app, job, repo).await?;
                if credential.head(&app.egress, &repo.name).await? != snapshot.commit {
                    return Err(Unavailable::Changed);
                }
                Ok(snapshot)
            },
            async || authorize(app, job, repo).await,
        )
        .await
    }

    async fn query(
        &self,
        repo: &str,
        query: Read,
        until: tokio::time::Instant,
        check: impl AsyncFnOnce() -> Result<String, Unavailable>,
        load: impl AsyncFnOnce(String) -> Result<Snapshot, Unavailable>,
        authorize: impl AsyncFnOnce() -> Result<(), Unavailable>,
    ) -> Result<Value, Unavailable> {
        let mut snapshot = tokio::time::timeout_at(until, self.snapshot.lock())
            .await
            .map_err(|_| Unavailable::Timeout)?;
        let result = tokio::time::timeout_at(until, async {
            let commit = check().await?;
            let refreshed = snapshot
                .as_ref()
                .is_none_or(|snapshot| snapshot.commit != commit);
            if refreshed {
                *snapshot = None;
                *snapshot = Some(load(commit).await?);
            }
            let current = snapshot.as_ref().ok_or(Unavailable::Archive)?;
            let mut result = current.query(repo, query);
            authorize().await?;
            result["refreshed"] = json!(refreshed);
            Ok(result)
        })
        .await
        .unwrap_or(Err(Unavailable::Timeout));
        if result.is_err() {
            *snapshot = None;
        }
        result
    }
}

pub(crate) fn valid_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= PATH_BYTES
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

fn read_archive(data: &[u8]) -> io::Result<BTreeMap<String, String>> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "repository archive exceeds limits or has duplicate paths",
        )
    };
    let input = flate2::read::GzDecoder::new(data).take(UNPACKED_BYTES + 1);
    let mut archive = tar::Archive::new(input);
    let mut files = BTreeMap::new();
    let mut total = 0;
    for (index, entry) in archive.entries()?.enumerate() {
        if index >= 25_000 {
            return Err(invalid());
        }
        let mut entry = entry?;
        if !entry.header().entry_type().is_file() || entry.size() > FILE_BYTES {
            continue;
        }
        let path = entry.path_bytes();
        let Some(path) = std::str::from_utf8(&path)
            .ok()
            .and_then(|path| path.split_once('/'))
            .filter(|(root, path)| valid_path(root) && valid_path(path))
            .map(|(_, path)| path.to_owned())
        else {
            continue;
        };
        let mut bytes = Vec::new();
        (&mut entry).take(FILE_BYTES + 1).read_to_end(&mut bytes)?;
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        if text.contains('\0') {
            continue;
        }
        total += path.len() + text.len();
        if total > TEXT_BYTES || files.insert(path, text).is_some() {
            return Err(invalid());
        }
    }
    let mut input = archive.into_inner();
    io::copy(&mut input, &mut io::sink())?;
    if input.limit() == 0 {
        return Err(invalid());
    }
    Ok(files)
}

fn clip(text: &str) -> &str {
    let mut end = text.len().min(LINE_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

impl Snapshot {
    fn query(&self, repo: &str, query: Read) -> Value {
        match query {
            Read::Search(args) => {
                let query = &args.query;
                let matches = self.files.iter()
                    .filter(|(path, _)| args.path_prefix.as_ref().is_none_or(|prefix| path.starts_with(prefix)))
                    .flat_map(|(path, text)| text.lines().enumerate().filter_map(move |(index, line)| {
                        let found = line.find(query)?;
                        Some(json!({"path":path,"line":index + 1,"text":clip(&line[found..]),"column":line[..found].chars().count() + 1}))
                    }))
                    .take(MATCHES + 1)
                    .collect::<Vec<_>>();
                json!({"status":"ready","repository":repo,"commit":self.commit,
                    "matches":&matches[..matches.len().min(MATCHES)],"more":matches.len()>MATCHES})
            }
            Read::File(args) => {
                let Some(text) = self.files.get(&args.path) else {
                    return json!({"status":"file_unavailable","repository":repo,"commit":self.commit,"path":args.path});
                };
                let mut lines = text.lines().skip(args.start_line as usize - 1);
                let excerpt: Vec<_> = lines.by_ref().take(LINES).map(clip).collect();
                let next = lines
                    .next()
                    .map(|_| args.start_line as usize + excerpt.len());
                json!({"status":"ready","repository":repo,"commit":self.commit,"path":args.path,
                    "start_line":args.start_line,"lines":excerpt,"next_line":next})
            }
        }
    }
}

#[cfg(test)]
mod tests;
