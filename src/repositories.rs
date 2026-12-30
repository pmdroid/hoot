use crate::{App, Job, broker};
use reqwest::{Response, StatusCode, header};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    io::{self, Read as _},
    sync::{Arc, Mutex as RegistryLock},
    time::Duration,
};
use tokio::sync::Mutex;

mod connections;
use connections::Provider;
pub(crate) use connections::{Connections, connections, stamp};

pub(crate) const LIST: &str = "list_repositories";
pub(crate) const CLONE: &str = "clone_repo";
pub(crate) const SEARCH: &str = "grep";
pub(crate) const FILE: &str = "read_file";
pub(crate) const FIND_FILES: &str = "list_dir";

pub(crate) fn is_tool(name: &str) -> bool {
    matches!(name, LIST | CLONE | SEARCH | FILE | FIND_FILES)
}

const ARCHIVE_BYTES: usize = 24 * 1024 * 1024;
const UNPACKED_BYTES: u64 = 192 * 1024 * 1024;
const TEXT_BYTES: usize = 40 * 1024 * 1024;
const FILE_BYTES: u64 = 128 * 1024;
const PATH_BYTES: usize = 384;
const DEADLINE: Duration = Duration::from_secs(15);
const REPOSITORIES: usize = 4;
const REPOSITORIES_PER_PAGE: usize = 30;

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

pub(crate) fn valid_target(repository: &str, provider: Option<&str>) -> bool {
    valid_repository(repository) && valid_provider(provider)
}

pub(crate) fn valid_provider(provider: Option<&str>) -> bool {
    provider.is_none_or(|id| broker::connection_id(id) && id.len() <= 48)
}

async fn head(
    broker: &broker::Broker,
    provider: &Provider,
    repo: &str,
) -> Result<String, Unavailable> {
    let response = broker
        .repository_response(&provider.id, provider.connection(), repo, None)
        .await
        .map_err(Unavailable::from_broker)?;
    let response = provider_response(response)?;
    if response.status() != StatusCode::OK {
        return Err(Unavailable::Repository);
    }
    let bytes = body(response, 8 * 1024, Unavailable::Provider).await?;
    provider
        .source
        .revision(&bytes)
        .map_err(|_| Unavailable::Provider)
}

async fn download(
    broker: &broker::Broker,
    provider: &Provider,
    repo: &str,
    commit: String,
) -> Result<Snapshot, Unavailable> {
    let response = broker
        .repository_response(&provider.id, provider.connection(), repo, Some(&commit))
        .await
        .map_err(Unavailable::from_broker)?;
    let response = provider_response(response)?;
    if response.status() != StatusCode::OK {
        return Err(Unavailable::Provider);
    }
    let archive = body(response, ARCHIVE_BYTES, Unavailable::Size).await?;
    let files = tokio::task::spawn_blocking(move || read_archive(&archive))
        .await
        .map_err(|_| Unavailable::Archive)?
        .map_err(|_| Unavailable::Archive)?;
    Ok(Snapshot { commit, files })
}

fn provider_response(response: Response) -> Result<Response, Unavailable> {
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
        status if status.is_server_error() => Err(Unavailable::Provider),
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
    Source,
    Network,
    Repository,
    RateLimited,
    Provider,
    Size,
    Archive,
    Timeout,
    Changed,
    Busy,
}

impl Unavailable {
    fn from_broker(error: anyhow::Error) -> Self {
        if let Some(status) = error.downcast_ref::<Self>() {
            *status
        } else {
            Self::Provider
        }
    }

    fn reason(self) -> &'static str {
        match self {
            Self::Scope => "channel_access_unavailable",
            Self::Restricted => "repository_restricted_by_channel",
            Self::Source => "select_a_connected_repository_provider",
            Self::Network => "destination_restricted",
            Self::Repository => "repository_missing_or_access_revoked",
            Self::RateLimited => "repository_provider_rate_limited",
            Self::Provider => "repository_provider_unavailable",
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

impl std::fmt::Display for Unavailable {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(self.reason())
    }
}

impl std::error::Error for Unavailable {}

impl From<reqwest::Error> for Unavailable {
    fn from(_: reqwest::Error) -> Self {
        Self::Provider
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
    Clone(crate::tools::RepoClone),
    Search(crate::tools::RepoSearch),
    FindFiles(crate::tools::RepoFindFiles),
    File(crate::tools::RepoFile),
}

pub(crate) async fn run(
    app: &App,
    job: &Job,
    connections: Option<&Connections>,
    query: Read,
) -> Value {
    let (repository, provider) = match &query {
        Read::Clone(args) => (&args.repository, &args.provider),
        Read::Search(args) => (&args.repository, &args.provider),
        Read::FindFiles(args) => (&args.repository, &args.provider),
        Read::File(args) => (&args.repository, &args.provider),
    };
    let Some(connections) = connections else {
        return Unavailable::Scope.result();
    };
    let Some(repo) = connections.setting.assignment(repository) else {
        return Unavailable::Restricted.result();
    };
    let Some(provider) = connections.provider(provider.as_deref(), false) else {
        return Unavailable::Source.result();
    };
    let entry = match app.repository_cache.entry(&provider.cache_key(&repo.name)) {
        Ok(entry) => entry,
        Err(reason) => return reason.result(),
    };
    let broker = provider.broker(app, Some((job, &connections.setting)));
    let mut result = entry
        .read(&broker, provider, &repo.name, query, read_deadline(job))
        .await
        .unwrap_or_else(Unavailable::result);
    let outcome = if result["operation_failed"] == true {
        "unavailable"
    } else {
        "ok"
    };
    job.metrics
        .action(provider.id.clone(), "repository", false, outcome);
    result["provider"] = json!(provider.id);
    result
}

fn read_deadline(job: &Job) -> tokio::time::Instant {
    let remaining = (job.deadline - chrono::Utc::now())
        .to_std()
        .unwrap_or_default()
        .saturating_sub(Duration::from_secs(2));
    tokio::time::Instant::now() + DEADLINE.min(remaining)
}

pub(crate) async fn list(
    app: &App,
    job: &Job,
    connections: Option<&Connections>,
    args: crate::tools::RepoList,
) -> Value {
    let Some(connections) = connections else {
        return Unavailable::Scope.result();
    };
    let Some(provider) = connections.provider(args.provider.as_deref(), true) else {
        return Unavailable::Source.result();
    };
    let broker = provider.broker(app, Some((job, &connections.setting)));
    let page = args.page.unwrap_or(1);
    let result =
        tokio::time::timeout_at(read_deadline(job), repository_page(&broker, provider, page)).await;
    let mut result = match result.unwrap_or(Err(Unavailable::Timeout)) {
        Ok(page) => {
            let repositories: Vec<_> = page
                .repositories
                .into_iter()
                .filter(|name| connections.setting.assignment(name).is_some())
                .collect();
            json!({"status":"ready","repositories":repositories,"next_page":page.next_page})
        }
        Err(reason) => reason.result(),
    };
    let outcome = if result["operation_failed"] == true {
        "unavailable"
    } else {
        "ok"
    };
    job.metrics
        .action(provider.id.clone(), "repository", false, outcome);
    result["provider"] = json!(provider.id);
    result
}

#[derive(serde::Serialize)]
pub(crate) struct RepositoryPage {
    repositories: Vec<String>,
    next_page: Option<u32>,
}

pub(crate) async fn browse(
    app: &App,
    plugin: &str,
    page: u32,
) -> Result<RepositoryPage, crate::ApiError> {
    use crate::ApiError;
    let registry = broker::Registry::bundled();
    let declaration = registry
        .get(plugin)
        .map_err(|_| ApiError::bad("Unknown repository provider."))?;
    let provider = connections::bundled_provider(app, declaration)
        .await?
        .filter(|provider| provider.source.listing.is_some())
        .ok_or_else(|| {
            ApiError::bad("Connect this repository provider to browse its repositories.")
        })?;
    let broker = provider.broker(app, None);
    match tokio::time::timeout(DEADLINE, repository_page(&broker, &provider, page))
        .await
        .unwrap_or(Err(Unavailable::Timeout))
    {
        Ok(page) => Ok(page),
        Err(Unavailable::Network) => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "Workspace network rules block access to this repository provider.",
        )),
        Err(Unavailable::Scope) => Err(ApiError::new(
            StatusCode::CONFLICT,
            "The repository connection changed. Reload its settings.",
        )),
        Err(Unavailable::RateLimited) => Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "The repository provider is rate limited. Try again shortly.",
        )),
        Err(_) => Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "Hoot could not list repositories through this connection.",
        )),
    }
}

async fn repository_page(
    broker: &broker::Broker,
    provider: &Provider,
    page: u32,
) -> Result<RepositoryPage, Unavailable> {
    let listing = provider
        .source
        .listing
        .as_ref()
        .ok_or(Unavailable::Source)?;
    let response = broker
        .repository_listing(
            &provider.id,
            provider.connection(),
            page,
            REPOSITORIES_PER_PAGE,
        )
        .await
        .map_err(Unavailable::from_broker)?;
    let response = provider_response(response)?;
    if response.status() != StatusCode::OK {
        return Err(Unavailable::Provider);
    }
    let bytes = body(response, 512 * 1024, Unavailable::Size).await?;
    let value = serde_json::from_slice(&bytes).map_err(|_| Unavailable::Provider)?;
    let items = listing.items(&value).ok_or(Unavailable::Provider)?;
    let mut seen = std::collections::BTreeSet::new();
    let repositories = items
        .iter()
        .take(REPOSITORIES_PER_PAGE)
        .filter_map(|item| item.pointer(&listing.name_pointer)?.as_str())
        .filter(|name| valid_repository(name))
        .map(str::to_ascii_lowercase)
        .filter(|name| seen.insert(name.clone()))
        .collect();
    broker
        .verify_repository()
        .await
        .map_err(Unavailable::from_broker)?;
    Ok(RepositoryPage {
        repositories,
        next_page: (items.len() >= REPOSITORIES_PER_PAGE)
            .then(|| page.checked_add(1))
            .flatten(),
    })
}

impl Entry {
    async fn read(
        &self,
        broker: &broker::Broker,
        provider: &Provider,
        repo: &str,
        query: Read,
        until: tokio::time::Instant,
    ) -> Result<Value, Unavailable> {
        self.query(
            repo,
            query,
            until,
            async || head(broker, provider, repo).await,
            async |commit| {
                let snapshot = download(broker, provider, repo, commit).await?;
                if head(broker, provider, repo).await? != snapshot.commit {
                    return Err(Unavailable::Changed);
                }
                Ok(snapshot)
            },
            async || {
                broker
                    .verify_repository()
                    .await
                    .map_err(Unavailable::from_broker)
            },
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

mod query;
pub(crate) use query::valid_filter;

mod seed;
pub(crate) use seed::Live as SeedProvider;

#[cfg(test)]
mod tests;
