//! Check approved repository membership for both GitHub App and user access tokens.
pub(crate) mod installation;
use super::{
    Client,
    apps::{Summary, logged},
};
use crate::tools::Action;
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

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
) -> Result<Vec<Value>> {
    let data = get(
        client,
        key,
        "repositories",
        &install
            .map(|id| format!("user/installations/{id}/repositories"))
            .unwrap_or_else(|| "installation/repositories".into()),
        &[("per_page", "30"), ("page", &page.to_string())],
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
        !repositories(client, key, install, login, 1)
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
fn clip(v: &Value, n: usize) -> String {
    v.as_str().unwrap_or_default().chars().take(n).collect()
}
fn brief(v: &Value) -> Value {
    json!({"number":v["number"],"title":clip(&v["title"],180),"state":v["state"],"author":v["user"]["login"],"updated":v["updated_at"]})
}
pub(super) async fn query(client: &Client, key: &str, login: &str, a: &Action) -> Result<Summary> {
    use Action::*;
    ensure!(a.valid(), "invalid arguments");
    let (header, install) = installation::authorize(client, key, login).await?;
    let key = header.as_str();
    let name = match a {
        Repos(d) => {
            let page = d.page.unwrap_or(1);
            let rows = repositories(client, key, install, login, page).await?;
            return Ok(summary(
                json!({"owner":login,"page":page,"possibly_more":rows.len()==30,"repositories":rows}),
            ));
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
        let rows = repositories(client, key, install, login, page).await?;
        found = rows.iter().any(|v| {
            v["repo"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(name))
        });
        if found || rows.len() < 30 {
            break;
        }
    }
    ensure!(found, "unapproved repository");
    let full = format!("{login}/{name}");
    let base = format!("repos/{full}");
    let mut link = format!("https://github.com/{full}");
    let data = match a {
        Code(q) => {
            let search = format!("{} repo:{full}", q.query);
            let data = get(
                client,
                key,
                "search",
                "search/code",
                &[("q", &search), ("per_page", "10")],
            )
            .await?;
            let mut paths = vec![];
            for row in data["items"].as_array().context("search")? {
                ensure!(
                    row["repository"]["full_name"]
                        .as_str()
                        .is_some_and(|s| s.eq_ignore_ascii_case(&full)),
                    "wrong repository"
                );
                if let Some(s) = row["path"].as_str().filter(|s| path(s)) {
                    paths.push(s)
                }
            }
            json!({"paths":paths,"total":data["total_count"],"incomplete":data["incomplete_results"]})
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
            let mut lines = content.lines().skip((start - 1) as usize);
            let mut text = String::new();
            let mut clipped = false;
            for _ in 0..120 {
                if text.len() >= 5000 {
                    break;
                }
                let Some(line) = lines.next() else { break };
                text.extend(line.chars().take(500));
                text.push('\n');
                clipped |= line.chars().nth(500).is_some();
            }
            json!({"path":q.path,"sha":file["sha"],"start_line":start,"text":text,"more":lines.next().is_some(),"long_lines_clipped":clipped})
        }
        Pulls(q) | GhIssues(q) => {
            let pulls = matches!(a, Pulls(_));
            let kind = if pulls { "pulls" } else { "issues" };
            let v = get(
                client,
                key,
                kind,
                &format!("{base}/{kind}"),
                &[
                    ("state", q.state.as_deref().unwrap_or("open")),
                    ("per_page", "20"),
                    ("sort", "updated"),
                ],
            )
            .await?;
            let rows = v.as_array().context("list")?;
            json!({"items":rows.iter().filter(|i|pulls||i["pull_request"].is_null()).take(10).map(brief).collect::<Vec<_>>(),"possibly_more":rows.len()>10})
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
            json!({"summary":brief(&v),"body":clip(&v["body"],2000),"draft":v["draft"],"merged":v["merged"],"head_sha":v["head"]["sha"],"base":v["base"]["ref"],"changed_files":v["changed_files"]})
        }
        PullFiles(q) => {
            let v = get(
                client,
                key,
                "files",
                &format!("{base}/pulls/{}/files", q.number),
                &[("per_page", "20")],
            )
            .await?;
            json!({"files":v.as_array().context("files")?.iter().map(|f|json!({"path":f["filename"],"status":f["status"],"changes":f["changes"]})).collect::<Vec<_>>(),"limit":20})
        }
        Checks(q) => {
            let v = get(
                client,
                key,
                "checks",
                &format!("{base}/commits/{}/check-runs", q.git_ref),
                &[("per_page", "20")],
            )
            .await?;
            json!({"total":v["total_count"],"checks":v["check_runs"].as_array().context("checks")?.iter().map(|r|json!({"name":r["name"],"status":r["status"],"conclusion":r["conclusion"]})).collect::<Vec<_>>()})
        }
        _ => bail!("unsupported"),
    };
    Ok(Summary { data, link })
}

#[cfg(test)]
mod tests;
