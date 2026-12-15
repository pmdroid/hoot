//! Check approved repository membership for both GitHub App and user access
//! tokens. Rust validates every target, decodes files and performs each read;
//! the bundled plugin in `plugins/github` reduces responses to shared fields.
//! Public tool names, schemas and scopes stay in `crate::tools` until the
//! plugin SDK owns tool definitions (PAS-3893).
pub(crate) mod installation;
use super::{
    Client,
    apps::{Summary, logged},
    rest::{self, Read, Spec},
};
use crate::tools::Action;
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

static PLUGIN: crate::plugins::Bundle = crate::plugins::Bundle {
    id: "github",
    source: include_str!(concat!(env!("OUT_DIR"), "/github.js")),
};
/// Repositories per page for discovery and membership checks.
const PAGE: u64 = 30;
const fn spec(operation: &'static str, max_limit: u64) -> Spec {
    Spec {
        operation,
        options: if max_limit > 0 { &["limit"] } else { &[] },
        max_limit,
    }
}
/// The nine approved reads. Each maps to one fixed endpoint below. These
/// operation names are the stable plugin handler IDs. `plugins/github/tools.ts`
/// binds the public tools to them: `github_list_repositories` → `repositories`,
/// `github_search_code` → `search`, `github_read_file` → `contents`,
/// `github_list_pull_requests` → `pulls`, `github_list_issues` → `issues`,
/// `github_get_pull_request` → `pull`, `github_get_issue` → `issue`,
/// `github_list_pull_request_files` → `files` and `github_list_checks` → `checks`.
const SPECS: &[Spec] = &[
    spec("repositories", PAGE),
    spec("search", 10),
    spec("contents", 0),
    spec("pulls", 20),
    spec("issues", 20),
    spec("pull", 0),
    spec("issue", 0),
    spec("files", 20),
    spec("checks", 20),
];
async fn plan(operation: &str, args: Value) -> Result<Read> {
    Read::plan(&PLUGIN, SPECS, operation, args).await
}

pub fn owner(s: &str) -> bool {
    (1..=39).contains(&s.len())
        && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        && !s.starts_with('-')
        && !s.ends_with('-')
}
pub fn repo(s: &str) -> bool {
    (1..=100).contains(&s.len())
        && !matches!(s, "." | "..")
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}
pub fn git_ref(s: &str) -> bool {
    !s.is_empty() && s.len() <= 200 && s.split('/').all(repo)
}
pub fn path(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    !s.is_empty()
        && s.len() <= 400
        && s.split('/').all(|p| {
            !matches!(p, "" | "." | "..") && !p.chars().any(|c| c.is_control() || c == '\\')
        })
        && !lower.split('/').any(|p| {
            matches!(
                p,
                ".git" | ".npmrc" | ".netrc" | "id_rsa" | "id_ed25519" | "credentials"
            ) || p.starts_with(".env")
                || p.ends_with(".key")
                || p.ends_with(".pem")
        })
}
fn endpoint(_client: &Client) -> &str {
    #[cfg(test)]
    if let Some(base) = &_client.github_endpoint {
        return base;
    }
    "https://api.github.com"
}
async fn get(
    client: &Client,
    key: &str,
    op: &'static str,
    path: &str,
    params: &[(&str, &str)],
) -> Result<Value> {
    let base = endpoint(client);
    let req = client
        .http
        .get(format!("{base}/{path}"))
        .header("Authorization", key)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .query(params);
    logged("github", op, req, Ok).await
}
async fn installation(client: &Client, key: &str, login: &str) -> Result<u64> {
    ensure!(owner(login), "invalid owner");
    let data = get(
        client,
        key,
        "installations",
        "user/installations",
        &[("per_page", "100")],
    )
    .await?;
    data["installations"]
        .as_array()
        .context("installations")?
        .iter()
        .find(|v| {
            v["account"]["login"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(login))
                && v["suspended_at"].is_null()
        })
        .and_then(|v| v["id"].as_u64())
        .context("installation unavailable")
}
async fn repositories(
    client: &Client,
    key: &str,
    install: Option<u64>,
    login: &str,
    page: u32,
    per_page: u64,
) -> Result<Vec<Value>> {
    let data = get(
        client,
        key,
        "repositories",
        &install
            .map(|id| format!("user/installations/{id}/repositories"))
            .unwrap_or_else(|| "installation/repositories".into()),
        &[
            ("per_page", &per_page.to_string()),
            ("page", &page.to_string()),
        ],
    )
    .await?;
    let mut rows = vec![];
    for item in data["repositories"].as_array().context("repositories")? {
        ensure!(
            item["owner"]["login"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(login))
                && item["name"].as_str().is_some_and(repo),
            "wrong repository"
        );
        rows.push(json!({"repo":item["name"],"default_branch":item["default_branch"]}));
    }
    Ok(rows)
}
fn summary(data: Value) -> Summary {
    Summary {
        data,
        link: String::new(),
    }
}
pub(super) async fn verify(client: &Client, key: &str, login: &str) -> Result<Summary> {
    let (header, install) = installation::authorize(client, key, login).await?;
    let key = header.as_str();
    ensure!(
        !repositories(client, key, install, login, 1, PAGE)
            .await?
            .is_empty(),
        "no repositories"
    );
    Ok(summary(json!({"owner":login})))
}
fn excerpt(file: &Value) -> Result<String> {
    ensure!(
        file["type"] == "file"
            && file["encoding"] == "base64"
            && file["submodule_git_url"].is_null(),
        "not a regular file"
    );
    let bytes = STANDARD.decode(
        file["content"]
            .as_str()
            .context("content")?
            .replace('\n', ""),
    )?;
    ensure!(!bytes.contains(&0), "binary file");
    let text = String::from_utf8(bytes)?;
    ensure!(!text.contains("PRIVATE KEY-----"), "sensitive file");
    Ok(text)
}
/// Drop hypermedia and diff text before a response reaches the plugin. GitHub
/// objects are mostly API URLs, and patches are never shared.
fn shrink(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.retain(|k, _| {
                !(k == "url" || k == "_links" || k == "patch" || k.ends_with("_url"))
            });
            map.values_mut().for_each(shrink);
        }
        Value::Array(rows) => rows.iter_mut().for_each(shrink),
        _ => {}
    }
}
/// Hand a response to the plugin. GitHub reads keep their 2 MiB ceiling, but
/// what remains after `shrink` must fit the shared REST bound.
async fn finish(read: Read, mut data: Value, link: String) -> Result<Summary> {
    shrink(&mut data);
    ensure!(
        serde_json::to_vec(&data)?.len() <= rest::MAX_RESPONSE,
        "GitHub response too large"
    );
    read.finish(data, link).await
}
fn limit(read: &Read) -> Result<String> {
    Ok(read.limit().context("missing limit")?.to_string())
}
pub(super) async fn query(client: &Client, key: &str, login: &str, a: &Action) -> Result<Summary> {
    use Action::*;
    ensure!(a.valid(), "invalid arguments");
    let (header, install) = installation::authorize(client, key, login).await?;
    let key = header.as_str();
    let name = match a {
        Repos(d) => {
            let page = d.page.unwrap_or(1);
            let read = plan("repositories", json!({"owner":login,"page":page})).await?;
            let size = read.limit().context("missing limit")?;
            let rows = repositories(client, key, install, login, page, size).await?;
            return read
                .finish(json!({ "repositories": rows }), String::new())
                .await;
        }
        Code(q) => &q.repo,
        ReadFile(q) => &q.repo,
        Pulls(q) | GhIssues(q) => &q.repo,
        Pull(q) | PullFiles(q) | GhIssue(q) => &q.repo,
        Checks(q) => &q.repo,
        _ => bail!("not a GitHub tool"),
    };
    // A user token can see public repositories outside the installation.
    // Check membership before every lookup, including public code searches.
    let mut found = false;
    for page in 1..=10 {
        let rows = repositories(client, key, install, login, page, PAGE).await?;
        found = rows.iter().any(|v| {
            v["repo"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(name))
        });
        if found || rows.len() < PAGE as usize {
            break;
        }
    }
    ensure!(found, "unapproved repository");
    let full = format!("{login}/{name}");
    let base = format!("repos/{full}");
    let mut link = format!("https://github.com/{full}");
    let (operation, args) = match a {
        Code(_) => ("search", json!({})),
        ReadFile(q) => (
            "contents",
            json!({"path":q.path,"start":q.start_line.unwrap_or(1)}),
        ),
        Pulls(_) => ("pulls", json!({})),
        GhIssues(_) => ("issues", json!({})),
        Pull(_) => ("pull", json!({})),
        GhIssue(_) => ("issue", json!({})),
        PullFiles(_) => ("files", json!({})),
        Checks(_) => ("checks", json!({})),
        _ => bail!("unsupported"),
    };
    let read = plan(operation, args).await?;
    let data = match a {
        Code(q) => {
            let search = format!("{} repo:{full}", q.query);
            let data = get(
                client,
                key,
                "search",
                "search/code",
                &[("q", &search), ("per_page", &limit(&read)?)],
            )
            .await?;
            let mut items = vec![];
            for row in data["items"].as_array().context("search")? {
                ensure!(
                    row["repository"]["full_name"]
                        .as_str()
                        .is_some_and(|s| s.eq_ignore_ascii_case(&full)),
                    "wrong repository"
                );
                if let Some(s) = row["path"].as_str().filter(|s| path(s)) {
                    items.push(json!({ "path": s }))
                }
            }
            json!({"total_count":data["total_count"],"incomplete_results":data["incomplete_results"],"items":items})
        }
        ReadFile(q) => {
            let encoded = q
                .path
                .split('/')
                .map(|p| {
                    url::form_urlencoded::byte_serialize(p.as_bytes())
                        .collect::<String>()
                        .replace('+', "%20")
                })
                .collect::<Vec<_>>()
                .join("/");
            let params: Vec<_> = q
                .git_ref
                .as_deref()
                .map(|r| ("ref", r))
                .into_iter()
                .collect();
            let file = get(
                client,
                key,
                "contents",
                &format!("{base}/contents/{encoded}"),
                &params,
            )
            .await?;
            ensure!(file["path"] == q.path, "wrong file");
            let content = excerpt(&file)?;
            let start = q.start_line.unwrap_or(1);
            // Decoded text stays bounded before it crosses into QuickJS. One
            // extra line and character let the plugin report truncation.
            let lines: Vec<String> = content
                .lines()
                .skip((start - 1) as usize)
                .take(121)
                .map(|line| line.chars().take(501).collect())
                .collect();
            json!({"sha":file["sha"],"lines":lines})
        }
        Pulls(q) | GhIssues(q) => {
            let kind = if matches!(a, Pulls(_)) {
                "pulls"
            } else {
                "issues"
            };
            let v = get(
                client,
                key,
                kind,
                &format!("{base}/{kind}"),
                &[
                    ("state", q.state.as_deref().unwrap_or("open")),
                    ("per_page", &limit(&read)?),
                    ("sort", "updated"),
                ],
            )
            .await?;
            ensure!(v.is_array(), "list");
            v
        }
        Pull(q) | GhIssue(q) => {
            let pull = matches!(a, Pull(_));
            let kind = if pull { "pulls" } else { "issues" };
            let v = get(
                client,
                key,
                kind,
                &format!("{base}/{kind}/{}", q.number),
                &[],
            )
            .await?;
            ensure!(v["number"] == q.number, "wrong number");
            link.push_str(&format!(
                "/{}/{}",
                if pull { "pull" } else { "issues" },
                q.number
            ));
            v
        }
        PullFiles(q) => {
            get(
                client,
                key,
                "files",
                &format!("{base}/pulls/{}/files", q.number),
                &[("per_page", &limit(&read)?)],
            )
            .await?
        }
        Checks(q) => {
            get(
                client,
                key,
                "checks",
                &format!("{base}/commits/{}/check-runs", q.git_ref),
                &[("per_page", &limit(&read)?)],
            )
            .await?
        }
        _ => bail!("unsupported"),
    };
    finish(read, data, link).await
}

#[cfg(test)]
mod tests;
