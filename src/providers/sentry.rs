//! Host boundary for the bundled Sentry plugin. Rust keeps the credential, the
//! fixed `sentry.io` endpoints, project, environment and event identity,
//! cursors, time windows and evidence links. The plugin in `plugins/sentry`
//! only reduces each response to channel-safe fields. Counts and IDs cross the
//! JavaScript boundary as decimal strings so 64-bit values stay exact.
use anyhow::Context;
use anyhow::{Result, anyhow, ensure};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::Value;
use serde_json::json;
use url::Url;

use super::Client;
use super::rest::{self, Read, Spec};
use crate::{Evidence, Issue, Source};

static PLUGIN: crate::plugins::Bundle = crate::plugins::Bundle {
    id: "sentry",
    source: include_str!(concat!(env!("OUT_DIR"), "/sentry.js")),
};
const API: &str = "https://sentry.io/api/0";
const MAX_ISSUES: usize = 5;
const MAX_BODY: usize = 512 * 1024;
const PAGE: usize = 25;

/// Reads the plugin may plan. Only events and releases choose a page size.
const SPECS: &[Spec] = &[
    Spec {
        operation: "projects",
        options: &[],
        max_limit: 0,
    },
    Spec {
        operation: "environments",
        options: &[],
        max_limit: 0,
    },
    Spec {
        operation: "issues",
        options: &[],
        max_limit: 0,
    },
    Spec {
        operation: "details",
        options: &[],
        max_limit: 0,
    },
    Spec {
        operation: "stack",
        options: &[],
        max_limit: 0,
    },
    Spec {
        operation: "events",
        options: &["limit"],
        max_limit: 10,
    },
    Spec {
        operation: "releases",
        options: &["limit"],
        max_limit: 25,
    },
];

/// Labels the plugin may report in place of an issue title.
const CATEGORIES: &[&str] = &[
    "Timeout",
    "Connection error",
    "Type error",
    "Reference error",
    "Value error",
    "Key error",
    "Permission error",
    "Database error",
    "Sentry issue",
];

async fn plan(operation: &str, args: Value) -> Result<Read> {
    Read::plan(&PLUGIN, SPECS, operation, args).await
}

fn api(_client: &Client) -> &str {
    #[cfg(test)]
    if let Some(base) = &_client.sentry_endpoint {
        return base;
    }
    API
}

fn valid_id(s: &str) -> bool {
    s.parse::<u64>().is_ok_and(|n| n > 0 && n.to_string() == s)
}

/// A positive 64-bit ID as its canonical decimal string, from a string or number.
fn canonical_id(value: &Value) -> Option<String> {
    match value {
        Value::String(s) if valid_id(s) => Some(s.clone()),
        Value::Number(n) => n.as_u64().filter(|n| *n > 0).map(|n| n.to_string()),
        _ => None,
    }
}

/// An exact non-negative 64-bit count. Never coerce a missing count to zero.
fn count(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| {
        let s = value.as_str()?;
        s.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| s.parse().ok())
            .flatten()
    })
}

fn event_id(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn valid_segment(segment: &str) -> bool {
    (1..=64).contains(&segment.len())
        && !matches!(segment, "." | "..")
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

fn validate(source: &Source) -> Result<()> {
    for segment in [&source.org, &source.project, &source.environment] {
        ensure!(valid_segment(segment), "invalid Sentry scope");
    }
    ensure!(
        !source.org.contains('.') && !source.org.contains('_') && source.environment != "None",
        "invalid Sentry scope"
    );
    Ok(())
}

/// Construct the link from the authorized Sentry target, never from vendor text.
pub fn sentry_url(source: &Source, issue_id: &str) -> Result<String> {
    validate(source)?;
    ensure!(
        valid_id(&source.project_id) && valid_id(issue_id),
        "invalid Sentry ID"
    );
    Ok(format!(
        "https://{}.sentry.io/issues/{issue_id}/?project={}&environment={}",
        source.org, source.project_id, source.environment
    ))
}

/// Check host-built issue and collection links again when rendering a reply.
/// An all-projects grant uses the concrete scope resolved by the authorized read.
pub(crate) fn citation_label(url: &str, source: &Source) -> Option<String> {
    let (org, path) = url.strip_prefix("https://")?.split_once(".sentry.io/")?;
    let (path, query) = path.split_once("/?project=")?;
    let (project, env) = match query.split_once("&environment=") {
        Some((project, env)) if valid_segment(env) && env != "None" => (project, Some(env)),
        Some(_) => return None,
        None => (query, None),
    };
    if !valid_segment(org) || org.contains(['.', '_']) || !valid_id(project) {
        return None;
    }
    if source.project_id != Source::ALL
        && (source.org != org
            || source.project_id != project
            || env.is_some_and(|name| name != source.environment))
    {
        return None;
    }
    match path {
        "issues" => Some("Sentry issues".into()),
        "releases" if env.is_none() => Some("Sentry releases".into()),
        _ => {
            let id = path.strip_prefix("issues/")?;
            (env.is_some() && valid_id(id)).then(|| format!("Sentry #{id}"))
        }
    }
}

fn bounds(minutes: u32, end: DateTime<Utc>) -> (String, String) {
    let start = end - chrono::Duration::minutes(i64::from(minutes));
    (
        start.to_rfc3339_opts(SecondsFormat::Secs, true),
        end.to_rfc3339_opts(SecondsFormat::Secs, true),
    )
}

fn issue_url(base: &str, source: &Source, minutes: u32, end: DateTime<Utc>) -> Result<Url> {
    validate(source)?;
    ensure!(valid_id(&source.project_id), "unverified project");
    ensure!((1..=60).contains(&minutes), "invalid lookup window");
    let (from, to) = bounds(minutes, end);
    let mut url = Url::parse(&format!("{base}/organizations/{}/issues/", source.org))?;
    url.query_pairs_mut()
        .append_pair("project", &source.project_id)
        .append_pair("environment", &source.environment)
        .append_pair("start", &from)
        .append_pair("end", &to)
        .append_pair("query", "")
        .append_pair("sort", "date")
        .append_pair("limit", &MAX_ISSUES.to_string());
    Ok(url)
}

fn project_id(project: &Value, source: &Source) -> Result<String> {
    let id = project["id"].as_str().unwrap_or_default();
    ensure!(
        valid_id(id)
            && (source.project_id.is_empty() || source.project_id == id)
            && project["slug"] == source.project
            && project["organization"]["slug"] == source.org,
        "Sentry project mismatch"
    );
    Ok(id.to_owned())
}

// Sentry returns pagination in Link. Rebuild the URL from our fixed host
// and an opaque cursor. Never send credentials to a URL from the header.
pub(crate) fn next_cursor(link: &str) -> Result<Option<&str>> {
    for entry in link.split(',') {
        let attrs = entry.split(';').skip(1).filter_map(|attr| {
            attr.trim()
                .split_once('=')
                .map(|(k, v)| (k, v.trim_matches('"')))
        });
        let get = |name: &str| attrs.clone().find(|(k, _)| *k == name).map(|(_, v)| v);
        if get("rel") == Some("next") && get("results") == Some("true") {
            let cursor = get("cursor").context("missing Sentry cursor")?;
            ensure!((1..=512).contains(&cursor.len()), "invalid Sentry cursor");
            return Ok(Some(cursor));
        }
    }
    Ok(None)
}

/// A directory path below the API root and the field holding each name.
fn directory(org: Option<&str>, project: Option<&str>) -> Result<(String, &'static str)> {
    if let Some(slug) = org {
        ensure!(
            valid_segment(slug) && !slug.contains(['.', '_']),
            "invalid organization"
        );
    }
    Ok(match (org, project) {
        (None, None) => ("/organizations/".into(), "slug"),
        (Some(org), None) => (format!("/organizations/{org}/projects/"), "slug"),
        (Some(org), Some(project)) if valid_segment(project) => {
            (format!("/projects/{org}/{project}/environments/"), "name")
        }
        _ => anyhow::bail!("invalid project"),
    })
}

impl Client {
    pub(super) async fn discover_sentry(
        &self,
        key: &str,
        org: Option<&str>,
        project: Option<&str>,
    ) -> Result<Vec<String>> {
        let (path, field) = directory(org, project)?;
        let url = format!("{}{path}", api(self));
        self.sentry_pages(key, &url, field, org.is_none(), project.is_some())
            .await
    }

    async fn sentry_pages(
        &self,
        key: &str,
        url: &str,
        field: &str,
        organization: bool,
        environment: bool,
    ) -> Result<Vec<String>> {
        let _slot = self.slots.try_acquire()?;
        let mut values = std::collections::BTreeSet::new();
        let mut cursor = None::<String>;
        for _ in 0..20 {
            let mut req = self.http.get(url).bearer_auth(key);
            if let Some(c) = &cursor {
                req = req.query(&[("cursor", c)]);
            }
            let start = std::time::Instant::now();
            let result = super::retry::read_page("sentry.discovery", req, 4 * 1024 * 1024).await;
            let (data, link) = result.inspect_err(|e| {
                crate::diag::provider_error("sentry", "discovery", start, e, true);
            })?;
            crate::diag::provider_ok("sentry", "discovery", start, &data, true, true);
            for item in data.as_array().context("invalid Sentry directory")? {
                let value = item[field].as_str().context("missing Sentry name")?;
                if valid_segment(value)
                    && (!organization || !value.contains(['.', '_']))
                    && (!environment || value != "None")
                {
                    values.insert(value.to_owned());
                }
            }
            ensure!(values.len() <= 2000, "Sentry directory too large");
            cursor = next_cursor(
                link.as_ref()
                    .map(|h| h.to_str())
                    .transpose()?
                    .unwrap_or_default(),
            )?
            .map(str::to_owned);
            if cursor.is_none() {
                return Ok(values.into_iter().collect());
            }
        }
        anyhow::bail!("incomplete Sentry directory")
    }
}

impl Client {
    pub(super) async fn verify_project(&self, key: &str, source: &Source) -> Result<String> {
        validate(source)?;
        let base = format!("{}/projects/{}/{}/", api(self), source.org, source.project);
        let project = self
            .request("sentry.project", self.http.get(&base), key, MAX_BODY)
            .await?;
        let id = project_id(&project, source)?;
        let env = self
            .request(
                "sentry.environment",
                self.http
                    .get(format!("{base}environments/{}/", source.environment)),
                key,
                MAX_BODY,
            )
            .await?;
        ensure!(
            env["name"] == source.environment,
            "Sentry environment mismatch"
        );
        // project:read is not evidence that the integration also has event:read.
        let bound = Source {
            project_id: id.clone(),
            ..source.clone()
        };
        self.read_issues(key, &bound, 1).await?;
        Ok(id)
    }

    /// The issue read behind Slack evidence, `sentry_list_issues` and `sentry_list_project_issues`.
    pub(super) async fn read_issues(
        &self,
        key: &str,
        source: &Source,
        minutes: u32,
    ) -> Result<Evidence> {
        let end = Utc::now();
        let url = issue_url(api(self), source, minutes, end)?;
        let read = plan("issues", json!({})).await?;
        let data = self
            .request("sentry.issues", self.http.get(url), key, MAX_BODY)
            .await?;
        summarize(read, &data, source, minutes, end).await
    }
}

async fn summarize(
    read: Read,
    data: &Value,
    source: &Source,
    minutes: u32,
    end: DateTime<Utc>,
) -> Result<Evidence> {
    let rows = data
        .as_array()
        .ok_or_else(|| anyhow!("invalid Sentry response"))?;
    let mut checked = Vec::new();
    let mut expected = Vec::new();
    // Never follow pagination links or use vendor-supplied permalinks.
    for row in rows.iter().take(MAX_ISSUES) {
        let id = row["id"].as_str().unwrap_or_default();
        ensure!(
            valid_id(id)
                && row["project"]["id"] == source.project_id
                && row["project"]["slug"] == source.project
                && row
                    .get("environment")
                    .is_none_or(|env| *env == source.environment),
            "Sentry issue scope mismatch"
        );
        // Organization issues reports time-range counts at the top level.
        // Never substitute lifetime counts or convert missing counts to zero.
        let count = count(&row["count"]).ok_or_else(|| anyhow!("missing Sentry count"))?;
        let mut row = row.clone();
        row["count"] = json!(count.to_string());
        checked.push(row);
        expected.push((id.to_owned(), count));
    }
    let output = read
        .finish(Value::Array(checked), String::new())
        .await?
        .data;
    let items = output["issues"].as_array().context("missing issues")?;
    ensure!(
        items.len() == expected.len(),
        "Sentry plugin changed issues"
    );
    let mut issues = Vec::new();
    for (item, (id, count)) in items.iter().zip(expected) {
        ensure!(
            item["id"] == id.as_str() && item["count"].as_str() == Some(count.to_string().as_str()),
            "Sentry plugin changed issue identity"
        );
        let title = category(&item["category"])?;
        issues.push(Issue {
            url: sentry_url(source, &id)?,
            id,
            title: title.into(),
            count,
        });
    }
    let (from, to) = bounds(minutes, end);
    Ok(Evidence {
        issues,
        minutes,
        from,
        to,
    })
}

fn category(value: &Value) -> Result<&'static str> {
    let label = value.as_str().context("missing category")?;
    CATEGORIES
        .iter()
        .copied()
        .find(|c| *c == label)
        .context("unapproved Sentry category")
}

fn project_parts(name: &str) -> Result<(&str, &str)> {
    let (org, project) = name.split_once('/').context("expected org/project")?;
    directory(Some(org), Some(project))?;
    Ok((org, project))
}

fn permitted_project(w: &crate::Workspace, name: &str) -> Result<()> {
    let (org, project) = project_parts(name)?;
    ensure!(
        w.project_id == Source::ALL
            || (!w.project_id.is_empty() && w.org == org && w.project == project),
        "outside Sentry scope"
    );
    Ok(())
}

/// Cursor `org:project`, both indexes into the host's sorted directory.
fn cursor(after: Option<&str>, orgs: usize) -> Result<(usize, usize)> {
    let Some(cursor) = after else {
        return Ok((0, 0));
    };
    let (a, b) = cursor.split_once(':').context("invalid cursor")?;
    let canonical = |s: &str| s.parse::<usize>().ok().filter(|n| n.to_string() == s);
    let (start, offset) = canonical(a).zip(canonical(b)).context("invalid cursor")?;
    ensure!(start <= orgs && offset <= 2000, "invalid cursor");
    Ok((start, offset))
}

/// One organization's matches. The plugin filters; the host checks that it
/// returned exactly the matching directory entries in order and that `next`
/// is the first match that did not fit, so a cursor never skips, invents or
/// repeats a project.
async fn project_page(
    org: &str,
    rows: &[String],
    query: &str,
    offset: usize,
    remaining: usize,
) -> Result<(Vec<String>, Option<usize>)> {
    // A cursor from a directory that has since shrunk resumes at its end.
    let offset = offset.min(rows.len());
    let args = json!({"org":org,"query":query,"offset":offset,"remaining":remaining});
    let page = plan("projects", args)
        .await?
        .finish(json!(rows), String::new())
        .await?
        .data;
    let next = match &page["next"] {
        Value::Null => None,
        n => Some(n.as_u64().context("invalid next")? as usize),
    };
    let end = next.unwrap_or(rows.len());
    ensure!(
        offset <= end && end <= rows.len() && next.is_none_or(|n| n < rows.len()),
        "invalid Sentry page"
    );
    let name = |slug: &str| format!("{org}/{slug}");
    let matches = |slug: &&String| name(slug).to_ascii_lowercase().contains(query);
    let expected: Vec<String> = rows[offset..end]
        .iter()
        .filter(matches)
        .map(|s| name(s))
        .collect();
    let projects: Vec<String> = page["projects"]
        .as_array()
        .context("projects")?
        .iter()
        .map(|p| p.as_str().map(str::to_owned).context("project"))
        .collect::<Result<_>>()?;
    ensure!(
        projects == expected
            && projects.len() <= remaining
            && next.is_none_or(|n| projects.len() == remaining && matches(&&rows[n])),
        "unlisted Sentry project"
    );
    Ok((projects, next))
}

async fn list_projects(
    provider: &dyn crate::Providers,
    key: &str,
    w: &crate::Workspace,
    d: &crate::tools::SentryProjects,
) -> Result<Value> {
    let all = w.project_id == Source::ALL;
    let orgs = if all {
        provider.sentry_choices(key, None, None).await?
    } else {
        vec![w.org.clone()]
    };
    let (start, offset) = cursor(d.after.as_deref(), orgs.len())?;
    let query = d.query.as_deref().unwrap_or_default().to_ascii_lowercase();
    let mut projects = vec![];
    let mut next = None;
    for (i, org) in orgs.iter().enumerate().skip(start) {
        if i - start >= 5 {
            next = Some(format!("{i}:0"));
            break;
        }
        let rows = if all {
            provider.sentry_choices(key, Some(org), None).await?
        } else {
            vec![w.project.clone()]
        };
        let skip = if i == start { offset } else { 0 };
        let (page, more) = project_page(org, &rows, &query, skip, PAGE - projects.len()).await?;
        projects.extend(page);
        if let Some(j) = more {
            next = Some(format!("{i}:{j}"));
            break;
        }
    }
    Ok(json!({"projects":projects,"next_cursor":next}))
}

pub(crate) async fn discovery(
    provider: &dyn crate::Providers,
    key: &str,
    w: &crate::Workspace,
    action: &crate::tools::Action,
) -> Result<super::apps::Summary> {
    ensure!(!w.project_id.is_empty(), "Sentry not shared");
    let data = match action {
        crate::tools::Action::SentryProjects(d) => list_projects(provider, key, w, d).await?,
        crate::tools::Action::SentryEnvironments(d) => {
            permitted_project(w, &d.project)?;
            let (org, project) = project_parts(&d.project)?;
            let environments = if w.project_id == Source::ALL {
                provider
                    .sentry_choices(key, Some(org), Some(project))
                    .await?
            } else {
                vec![w.environment.clone()]
            };
            let data = plan("environments", json!({"project":d.project}))
                .await?
                .finish(json!(environments), String::new())
                .await?
                .data;
            ensure!(
                data["project"] == d.project.as_str()
                    && data["environments"]
                        .as_array()
                        .context("environments")?
                        .iter()
                        .all(|e| environments.iter().any(|v| e == v.as_str())),
                "unlisted Sentry environment"
            );
            data
        }
        _ => anyhow::bail!("not a directory request"),
    };
    Ok(super::apps::Summary {
        data,
        link: String::new(),
    })
}

async fn resolve(
    client: &Client,
    key: &str,
    w: &crate::Workspace,
    action: &crate::tools::Action,
) -> Result<Source> {
    use crate::tools::Action::*;
    let (name, env) = match action {
        ProjectIssues(d) => (Some(d.project.as_str()), Some(d.environment.as_str())),
        Details(d) => (d.project.as_deref(), d.environment.as_deref()),
        Stack(d) => (d.project.as_deref(), d.environment.as_deref()),
        Events(d) => (d.project.as_deref(), d.environment.as_deref()),
        Releases(d) => (d.project.as_deref(), None),
        _ => anyhow::bail!("unknown Sentry tool"),
    };
    if let Some(name) = name {
        permitted_project(w, name)?;
    }
    if w.project_id != Source::ALL {
        ensure!(
            env.is_none_or(|e| e == w.environment),
            "outside approved environment"
        );
        return Ok(Source {
            org: w.org.clone(),
            project: w.project.clone(),
            project_id: w.project_id.clone(),
            environment: w.environment.clone(),
        });
    }
    let (org, project) = project_parts(name.context("select a project")?)?;
    // Releases are project-wide and do not use an environment query parameter.
    let environment = if matches!(action, Releases(_)) {
        "all"
    } else {
        env.context("select an environment")?
    };
    let mut source = Source {
        org: org.into(),
        project: project.into(),
        environment: environment.into(),
        project_id: String::new(),
    };
    validate(&source)?;
    let url = format!("{}/projects/{org}/{project}/", api(client));
    let data = super::retry::read(
        "sentry.project",
        client.http.get(url).bearer_auth(key),
        MAX_BODY,
    )
    .await?;
    source.project_id = project_id(&data, &source)?;
    Ok(source)
}

pub(super) async fn query(
    client: &Client,
    key: &str,
    w: &crate::Workspace,
    action: &crate::tools::Action,
) -> Result<super::apps::Summary> {
    use crate::tools::Action::*;
    let source = resolve(client, key, w, action).await?;
    let w = &source;
    if let ProjectIssues(d) = action {
        let data = client.read_issues(key, &source, d.minutes).await?;
        let issues: Vec<_> = data
            .issues
            .iter()
            .map(|i| json!({"id":i.id,"category":i.title,"count":i.count}))
            .collect();
        return Ok(super::apps::Summary {
            data: json!({"project":d.project,"environment":d.environment,"from":data.from,"to":data.to,"issues":issues}),
            link: format!(
                "https://{}.sentry.io/issues/?project={}&environment={}",
                source.org, source.project_id, source.environment
            ),
        });
    }
    validate(&source)?;
    ensure!(valid_id(&w.project_id), "project");
    let org = &w.org;
    let project = &w.project;
    let api = api(client);
    let base = format!("{api}/organizations/{org}");
    let now = Utc::now();
    let operation = match action {
        Details(_) => "details",
        Stack(_) => "stack",
        Events(_) => "events",
        Releases(_) => "releases",
        _ => anyhow::bail!("unsupported"),
    };
    let read = plan(operation, json!({})).await?;
    let (mut url, link) = match action {
        Details(d) => (
            Url::parse(&format!("{base}/issues/{}/", d.issue_id))?,
            sentry_url(&source, &d.issue_id)?,
        ),
        Stack(s) => (
            Url::parse(&format!(
                "{api}/projects/{org}/{project}/events/{}/",
                s.event_id
            ))?,
            sentry_url(&source, &s.issue_id)?,
        ),
        Events(e) => {
            let mut url = Url::parse(&format!("{base}/events/"))?;
            let (from, to) = bounds(e.minutes, now);
            let limit = read.limit().context("missing event limit")?;
            url.query_pairs_mut()
                .append_pair("dataset", "errors")
                .append_pair("project", &w.project_id)
                .append_pair("start", &from)
                .append_pair("end", &to)
                .append_pair("query", &e.query)
                .append_pair("sort", "-timestamp")
                .append_pair("per_page", &limit.to_string());
            for field in ["id", "issue.id", "timestamp", "error.type", "release"] {
                url.query_pairs_mut().append_pair("field", field);
            }
            let link = format!("https://{org}.sentry.io/issues/?project={}", w.project_id);
            (url, link)
        }
        Releases(_) => {
            let limit = read.limit().context("missing release limit")?;
            let mut url = Url::parse(&format!("{api}/projects/{org}/{project}/releases/"))?;
            url.query_pairs_mut()
                .append_pair("per_page", &limit.to_string());
            let link = format!("https://{org}.sentry.io/releases/?project={}", w.project_id);
            (url, link)
        }
        _ => unreachable!(),
    };
    if !matches!(action, Releases(_)) {
        url.query_pairs_mut()
            .append_pair("environment", &w.environment);
    }
    let data = rest::fetch("sentry", client.http.get(url).bearer_auth(key), 256 * 1024).await?;
    checked(read, action, w, data, now, link).await
}

/// Check identity and the time window in Rust, let the plugin project the
/// response, then confirm it kept every identifier the host verified.
async fn checked(
    read: Read,
    action: &crate::tools::Action,
    w: &Source,
    mut data: Value,
    now: DateTime<Utc>,
    link: String,
) -> Result<super::apps::Summary> {
    use crate::tools::Action::*;
    match action {
        Details(d) => {
            ensure!(
                data["id"] == d.issue_id
                    && data["project"]["id"] == w.project_id
                    && data["project"]["slug"] == w.project,
                "scope mismatch"
            );
            let total = count(&data["count"]).map(|n| n.to_string());
            data["count"] = json!(total);
            let summary = read.finish(data, link).await?;
            ensure!(
                summary.data["issue"] == d.issue_id
                    && summary.data["count"] == json!(total)
                    && category(&summary.data["category"]).is_ok(),
                "Sentry plugin changed issue identity"
            );
            Ok(summary)
        }
        Stack(s) => {
            ensure!(
                data["groupID"] == s.issue_id
                    && data["eventID"] == s.event_id
                    && data["tags"].as_array().is_some_and(|a| a
                        .iter()
                        .any(|t| t["key"] == "environment" && t["value"] == w.environment)),
                "scope mismatch"
            );
            let summary = read.finish(data, link).await?;
            ensure!(
                summary.data["event"] == s.event_id,
                "Sentry plugin changed event identity"
            );
            Ok(summary)
        }
        Events(_) => {
            let limit = read.limit().context("missing event limit")? as usize;
            let rows: Vec<Value> = data["data"]
                .as_array()
                .context("events")?
                .iter()
                .take(limit)
                .map(|row| {
                    let mut row = row.clone();
                    row["id"] = json!(event_id(&row["id"]));
                    row["issue.id"] = json!(canonical_id(&row["issue.id"]));
                    row
                })
                .collect();
            let summary = read.finish(json!({"data":rows}), link).await?;
            let events = summary.data["events"].as_array().context("events")?;
            ensure!(
                events.len() == rows.len()
                    && events
                        .iter()
                        .zip(&rows)
                        .all(|(e, r)| e["event_id"] == r["id"] && e["issue_id"] == r["issue.id"]),
                "Sentry plugin changed event identity"
            );
            Ok(summary)
        }
        Releases(p) => {
            let since = now - chrono::Duration::minutes(p.minutes.into());
            // Only releases created inside the window, with UTC creation times.
            let rows: Vec<Value> = data
                .as_array()
                .context("releases")?
                .iter()
                .filter_map(|r| {
                    let created = DateTime::parse_from_rfc3339(r["dateCreated"].as_str()?).ok()?;
                    let created = created.with_timezone(&Utc);
                    (created >= since).then(|| {
                        let mut r = r.clone();
                        r["dateCreated"] =
                            json!(created.to_rfc3339_opts(SecondsFormat::AutoSi, true));
                        r
                    })
                })
                .collect();
            let summary = read.finish(Value::Array(rows.clone()), link).await?;
            let releases = summary.data["project_releases"]
                .as_array()
                .context("releases")?;
            ensure!(
                releases.len() <= 10
                    && releases
                        .iter()
                        .zip(&rows)
                        .all(|(r, row)| r["created"] == row["dateCreated"]),
                "Sentry plugin changed release window"
            );
            Ok(summary)
        }
        _ => anyhow::bail!("unsupported"),
    }
}

#[cfg(test)]
mod tests;
