//! Host-only writes for an immutable sandbox result. No model or guest has the
//! GitHub credential.
use crate::{
    App, Job,
    broker::{self, store::Store},
    channels,
    proposals::{self, Approved},
    repositories,
    sandbox::{
        seed::tree::{self, Node, Tree},
        verify::{self, Op, Patch},
    },
    settings::grants::PgStore,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use uuid::Uuid;
use zeroize::Zeroizing;

mod github;
#[cfg(test)]
pub(crate) mod tests;

#[derive(Debug)]
struct Conflict;

impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GitHub branch or pull request conflict")
    }
}

impl std::error::Error for Conflict {}

#[cfg(test)]
pub(crate) fn conflict(error: &anyhow::Error) -> bool {
    error.is::<Conflict>()
}

pub(crate) fn hosted(provider: &str) -> bool {
    broker::Registry::bundled()
        .get(provider)
        .ok()
        .and_then(|plugin| plugin.repository.as_ref())
        .is_some_and(|reader| reader.origin == github::ORIGIN)
}

async fn credential(app: &App, provider: &str) -> Option<(Zeroizing<String>, String)> {
    let (revision, digest) = repositories::stamp(app, provider, broker::SHARED, false)
        .await
        .ok()??;
    let token = PgStore(app.clone())
        .fields(provider, broker::SHARED)
        .await
        .ok()??
        .remove("api_key")?;
    let token = Zeroizing::new(std::str::from_utf8(&token).ok()?.to_owned());
    Some((token, format!("{revision}:{digest}")))
}

pub(crate) async fn enabled(app: &App) -> bool {
    let registry = broker::Registry::bundled();
    for provider in registry.ids().filter(|id| hosted(id)) {
        if credential(app, provider).await.is_some() {
            return true;
        }
    }
    false
}

pub(crate) async fn access(
    app: &App,
    job: &Job,
    provider: &str,
    repository: &str,
) -> Option<(Zeroizing<String>, String)> {
    if !hosted(provider) {
        return None;
    }
    channels::repositories::offered(app, job)
        .await?
        .assignment(repository)?;
    credential(app, provider).await
}

pub(crate) async fn grant(
    app: &App,
    job: &Job,
    provider: &str,
    repository: &str,
) -> Option<String> {
    access(app, job, provider, repository)
        .await
        .map(|(_, revision)| revision)
}

pub(crate) fn branch(id: Uuid) -> String {
    format!("hoot/{}", id.simple())
}

// Check both sides of moves. A protected path cannot be introduced via a
// rename, casing change, symlink or a Git metadata alias.
pub(crate) const PROTECTED: [&str; 23] = [
    ".git",
    ".github",
    ".gitlab",
    ".circleci",
    ".buildkite",
    ".ci",
    "ci",
    ".githooks",
    ".husky",
    ".gitmodules",
    ".gitattributes",
    "codeowners",
    ".travis.yml",
    "bitbucket-pipelines.yml",
    "azure-pipelines.yml",
    "azure-pipelines.yaml",
    ".drone.yml",
    ".drone.yaml",
    ".woodpecker.yml",
    ".woodpecker",
    ".teamcity",
    ".gitlab-ci.yml",
    ".gitlab-ci.yaml",
];

fn protected(path: &str) -> bool {
    path.split('/').any(|part| {
        let name = part.trim_end_matches([' ', '.']).to_ascii_lowercase();
        PROTECTED.contains(&name.as_str()) || name.starts_with("jenkinsfile")
    })
}

pub(crate) fn check_patch(patch: &Patch) -> Result<()> {
    ensure!(!patch.ops.is_empty(), "empty patch");
    for op in &patch.ops {
        for path in op.paths() {
            ensure!(
                tree::valid_path(path) && !protected(path),
                "protected or invalid automation path"
            );
        }
        ensure!(
            !op.binary()
                && match op {
                    Op::Add { new, .. } => new.mode() != tree::MODE_LINK,
                    Op::Modify { old_mode, new, .. } =>
                        *old_mode != tree::MODE_LINK && new.mode() != tree::MODE_LINK,
                    Op::Remove { old_mode, .. } | Op::Rename { old_mode, .. } =>
                        *old_mode != tree::MODE_LINK,
                },
            "only text file changes can be published"
        );
    }
    Ok(())
}

pub(crate) async fn target(
    app: &App,
    job: &Job,
    provider: &str,
    repository: &str,
    grant: &str,
    base_sha: &str,
    labels: &[String],
) -> Result<(String, u64)> {
    let api = github::Client::new(app, job, provider, repository, grant, None).await?;
    api.known_labels(labels).await?;
    api.target(base_sha).await
}

async fn requester(app: &App, job: &Job) -> Option<String> {
    app.slack
        .member(&job.actor)
        .await
        .ok()
        .map(|member| member.name)
}

pub(crate) async fn open_branch(
    app: &App,
    job: &Job,
    request: &crate::tools::ProposePr,
) -> Result<String> {
    let (Some(repository), Some(branch)) = (&request.repository, &request.branch) else {
        anyhow::bail!("no branch");
    };
    let labels = request.labels.as_deref().unwrap_or_default();
    let assignees = request.assignees.as_deref().unwrap_or_default();
    let registry = broker::Registry::bundled();
    let mut found = None;
    for provider in registry.ids().filter(|id| hosted(id)) {
        if let Some(revision) = grant(app, job, provider, repository).await {
            found = Some((provider.to_owned(), revision));
            break;
        }
    }
    let (provider, revision) = found.context("no write grant")?;
    let mut api = github::Client::new(app, job, &provider, repository, &revision, None).await?;
    api.scope = github::Scope::Branch(app, job);
    api.known_labels(labels).await?;
    let by = requester(app, job).await;
    let number = api
        .open_branch(job.id, branch, &request.title, &request.body, by.as_deref())
        .await?;
    let note = api.tag(number, labels, assignees).await;
    let url = format!("https://github.com/{repository}/pull/{number}");
    Ok(match note {
        Some(note) => format!("{url}\n{note}"),
        None => url,
    })
}

/// Build the Git Data tree entries from a clean host-only reapplication.
/// A rename emits a deletion and the full verified bytes at the new path.
fn entries(
    patch: &Patch,
    baseline: &Tree,
    binding: &crate::sandbox::seed::Binding,
) -> Result<Vec<Value>> {
    check_patch(patch)?;
    let result = verify::apply(patch, baseline, binding)?;
    let mut updates = Vec::new();
    for path in patch.ops.iter().flat_map(Op::paths) {
        if let Some(old) = binding.manifest.get(path) {
            ensure!(!old.binary, "binary changes cannot be published");
        }
        let change = match result.nodes.get(path) {
            Some(node @ Node::File { content, .. }) => json!({
                "path":path, "mode":format!("{:o}",node.mode()), "type":"blob",
                "content":std::str::from_utf8(content)?
            }),
            Some(Node::Link { .. }) => anyhow::bail!("links cannot be published"),
            None => json!({"path":path, "mode":format!("{:o}",baseline.nodes[path].mode()),
                "type":"blob", "sha":null}),
        };
        updates.push(change);
    }
    Ok(updates)
}

pub(crate) async fn publish(app: &App, job: &Job, approved: &Approved) -> Result<String> {
    let a = approved;
    ensure!(
        grant(app, job, &a.provider, &a.repository).await.as_ref() == Some(&a.grant),
        "GitHub writes revoked"
    );
    ensure!(
        a.patch.digest()? == a.digest && a.branch == branch(a.id) && a.branch != a.target,
        "reviewed inputs changed"
    );
    a.binding
        .follow_up(Some(&a.repository), Some(&a.provider), Some(&a.base))?;
    proposals::recheck(app, job, a).await?;
    let updates = entries(&a.patch, &a.baseline, &a.binding)?;
    let api = github::Client::new(app, job, &a.provider, &a.repository, &a.grant, Some(a)).await?;
    let by = requester(app, job).await;
    let review = github::Review {
        requester: by.as_deref(),
        id: a.id,
        repository_id: a.repository_id,
        base: &a.base,
        target: &a.target,
        branch: &a.branch,
        title: &a.title,
        body: &a.body,
    };
    claim(&app.db, &review, a.result, job.id, &a.digest).await?;
    let commit = api.prepare(&review, updates).await?;
    // Persist the exact commit before attempting the first visible change.
    // Only a branch pointing here can be resumed after a lost response.
    let saved: String = sqlx::query_scalar(
        "UPDATE sandbox_publications SET commit_sha=$2
         WHERE proposal_id=$1 AND commit_sha IS NULL RETURNING commit_sha",
    )
    .bind(a.id)
    .bind(&commit)
    .fetch_one(&app.db)
    .await?;
    let number = api.open(&review, &saved).await?;
    sqlx::query("UPDATE sandbox_publications SET pr_number=$2 WHERE proposal_id=$1")
        .bind(a.id)
        .bind(i64::try_from(number)?)
        .execute(&app.db)
        .await?;
    let note = api.tag(number, &a.labels, &a.assignees).await;
    proposals::recheck(app, job, a).await?;
    // Never forward provider-supplied URLs or error bodies to Slack.
    let url = format!("https://github.com/{}/pull/{number}", a.repository);
    Ok(match note {
        Some(note) => format!("{url}\n{note}"),
        None => url,
    })
}

/// The queue consumes the confirmation once. This additional unique claim
/// excludes replay even if two publishers receive the same action.
async fn claim(
    db: &sqlx::PgPool,
    review: &github::Review<'_>,
    result: Uuid,
    run: Uuid,
    digest: &str,
) -> Result<()> {
    let inserted = sqlx::query(
        "INSERT INTO sandbox_publications(proposal_id,result_id,run_id,repository_id,patch_digest,base_sha)
         VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING",
    )
    .bind(review.id)
    .bind(result)
    .bind(run)
    .bind(i64::try_from(review.repository_id)?)
    .bind(digest)
    .bind(review.base)
    .execute(db)
    .await?;
    ensure!(inserted.rows_affected() == 1, "proposal already consumed");
    Ok(())
}
