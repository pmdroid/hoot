//! Host-only writes for an approved, immutable sandbox result. The GitHub
//! Code connectors remain read-only. No model or guest has this credential.
use crate::{
    App, Job,
    proposals::{self, Approved},
    repositories,
    sandbox::{
        seed::tree::{self, Node, Tree},
        verify::{self, Op, Patch},
    },
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{collections::BTreeMap, env};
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

/// A separate fine-grained GitHub token plus exact channel-to-repo grants.
/// An absent connection disables all writes, independently of read access.
pub(crate) struct Connection {
    token: Zeroizing<String>,
    grants: BTreeMap<String, Vec<String>>,
    revision: String,
}

impl Connection {
    fn allows(&self, channel: &str, repository: &str) -> bool {
        self.grants.get(channel).is_some_and(|repos| {
            repos
                .iter()
                .any(|name| name.eq_ignore_ascii_case(repository))
        })
    }

    pub(crate) fn from_env() -> Result<Option<Self>> {
        match (
            env::var_os("HOOT_GITHUB_WRITE_TOKEN"),
            env::var_os("HOOT_GITHUB_WRITE_GRANTS"),
        ) {
            (None, None) => Ok(None),
            _ => Self::parse(
                crate::config::required("HOOT_GITHUB_WRITE_TOKEN")?,
                &crate::config::required("HOOT_GITHUB_WRITE_GRANTS")?,
            )
            .map(Some),
        }
    }

    pub(crate) fn parse(token: String, raw: &str) -> Result<Self> {
        let token = Zeroizing::new(token);
        let grants: BTreeMap<String, Vec<String>> =
            serde_json::from_str(raw).context("invalid HOOT_GITHUB_WRITE_GRANTS")?;
        ensure!(
            !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()),
            "invalid GitHub write token"
        );
        ensure!(
            !grants.is_empty()
                && grants.iter().all(|(channel, repos)| {
                    !channel.is_empty()
                        && channel.bytes().all(|b| b.is_ascii_alphanumeric())
                        && !repos.is_empty()
                        && repos
                            .iter()
                            .all(|repo| repositories::valid_repository(repo))
                }),
            "expected exact Slack channels and GitHub repositories"
        );
        let revision = tree::sha256(format!("{}:{raw}", tree::sha256(token.as_bytes())).as_bytes());
        Ok(Self {
            token,
            grants,
            revision,
        })
    }
}

pub(crate) fn enabled(app: &App, channel: &str) -> bool {
    app.config
        .github_writes
        .as_ref()
        .is_some_and(|c| c.grants.contains_key(channel))
}

pub(crate) fn grant(app: &App, channel: &str, provider: &str, repository: &str) -> Option<String> {
    let connection = app.config.github_writes.as_ref()?;
    // Only a bundled repository reader for this same GitHub host can
    // supply a base. An installed plugin cannot opt itself into publishing.
    let registry = crate::broker::Registry::bundled();
    let reader = registry.get(provider).ok()?.repository.as_ref()?;
    (reader.origin == github::ORIGIN && connection.allows(channel, repository))
        .then(|| connection.revision.clone())
}

pub(crate) fn branch(id: Uuid) -> String {
    format!("hoot/{}", id.simple())
}

// Check both sides of moves. A protected path cannot be introduced via a
// rename, casing change, symlink or a Git metadata alias.
fn protected(path: &str) -> bool {
    path.split('/').any(|part| {
        let name = part.trim_end_matches([' ', '.']).to_ascii_lowercase();
        matches!(
            name.as_str(),
            ".git"
                | ".github"
                | ".gitlab"
                | ".circleci"
                | ".buildkite"
                | ".ci"
                | "ci"
                | ".githooks"
                | ".husky"
                | ".gitmodules"
                | ".gitattributes"
                | "codeowners"
                | ".travis.yml"
                | "bitbucket-pipelines.yml"
                | "azure-pipelines.yml"
                | "azure-pipelines.yaml"
                | ".drone.yml"
                | ".drone.yaml"
                | ".woodpecker.yml"
                | ".woodpecker"
                | ".teamcity"
                | ".gitlab-ci.yml"
                | ".gitlab-ci.yaml"
        ) || name.starts_with("jenkinsfile")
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
    repository: &str,
    grant: &str,
    base_sha: &str,
) -> Result<(String, u64)> {
    github::Client::new(app, job, repository, grant, None)?
        .target(base_sha)
        .await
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
        grant(app, &job.channel, &a.provider, &a.repository).as_ref() == Some(&a.grant),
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
    let api = github::Client::new(app, job, &a.repository, &a.grant, Some(a))?;
    let review = github::Review {
        id: a.id,
        repository_id: a.repository_id,
        base: &a.base,
        target: &a.target,
        branch: &a.branch,
        title: &a.title,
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
    proposals::recheck(app, job, a).await?;
    // Never forward provider-supplied URLs or error bodies to Slack.
    Ok(format!("https://github.com/{}/pull/{number}", a.repository))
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
