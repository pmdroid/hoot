//! The Slack approval is a short-lived, encrypted view of one sealed result.
//! The model can choose a result and title, never a destination or patch.
use crate::{
    App, Job, Operation, Stage,
    actions::Outcome,
    publish,
    repositories::SeedProvider,
    results,
    sandbox::{
        policy::Mode,
        seed::{
            Binding,
            tree::{Node, Tree},
        },
        verify::{self, Patch, Sealed},
    },
    tools::{Action, ProposePr},
    visuals, worker,
};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fmt::Write;
use uuid::Uuid;

pub(crate) const TOOL: &str = "sandbox_propose_pr";

// Deliberately below Slack's 12,000 character ceiling. A review must
// fit one private message with its controls, without any truncation.
const MAX_CARD: usize = 11_800;

#[derive(Serialize, Deserialize)]
pub(crate) struct Frozen {
    pub id: Uuid,
    pub result: Uuid,
    pub provider: String,
    pub repository: String,
    pub repository_id: u64,
    pub base: String,
    pub target: String,
    pub branch: String,
    pub title: String,
    pub digest: String,
    pub grant: String,
    source: Uuid,
    policy_revision: i64,
    connection_revision: i64,
    scope_revision: i64,
    actor: String,
    channel: String,
    root: String,
    expires: DateTime<Utc>,
    review: String,
}

/// The publisher receives precisely the reviewed patch and its trusted base.
pub(crate) struct Approved {
    frozen: Frozen,
    pub patch: Patch,
    pub baseline: Tree,
    pub binding: Binding,
}

impl std::ops::Deref for Approved {
    type Target = Frozen;
    fn deref(&self) -> &Frozen {
        &self.frozen
    }
}

pub(crate) async fn offered(app: &App, job: &Job) -> bool {
    !job.unattended() && possible(app, job).await
}

/// Whether a person could get a pull request in this channel. An app's post
/// never does, but Hoot may offer one in its answer.
pub(crate) async fn possible(app: &App, job: &Job) -> bool {
    job.edit_of.is_none()
        && publish::enabled(app, &job.channel)
        && crate::sandbox::policy::setting(&app.db, &job.team_id, job.generation, &job.channel)
            .await
            .ok()
            .flatten()
            .is_some_and(|s| s.enabled)
        && SeedProvider::new(app, job).await.is_some()
}

async fn baseline(app: &App, job: &Job, sealed: &Sealed) -> Result<Tree> {
    let provider = SeedProvider::new(app, job)
        .await
        .context("repository unavailable")?;
    Ok(verify::baseline(Mode::Repository, Some(&sealed.binding), &provider).await?)
}

impl Frozen {
    fn matches(&self, job: &Job, id: Uuid, result: &Sealed, grant: Option<&str>) -> Result<()> {
        let target = &result.binding.target;
        ensure!(
            self.id == id
                && self.expires > Utc::now()
                && self.actor == job.actor
                && self.channel == job.channel
                && self.root == job.root
                && self.scope_revision == job.scope_revision
                && self.result == result.id
                && self.source == result.job
                && self.policy_revision == target.policy_revision
                && self.connection_revision == target.connection_revision
                && self.provider == target.provider
                && self.repository == target.repository
                && self.base == result.base
                && self.base == result.binding.commit
                && self.digest == result.patch_digest
                && self.digest == result.patch.digest()?
                && self.branch == publish::branch(id)
                && grant == Some(self.grant.as_str()),
            "review changed"
        );
        publish::check_patch(&result.patch)
    }

    async fn current(&self, app: &App, job: &Job, id: Uuid) -> Result<Sealed> {
        worker::authorized(app, job, &[Operation::Deliver]).await?;
        let grant = publish::grant(app, &job.channel, &self.provider, &self.repository);
        let result = results::load(app, job, self.result).await?;
        self.matches(job, id, &result, grant.as_deref())?;
        Ok(result)
    }
}

/// Prepare a private review. No patch text, connection information or
/// provider response is ever returned to the model or stored in the answer.
pub(crate) async fn prepare(app: &App, job: &Job, request: &ProposePr) -> Result<Value> {
    ensure!(
        Action::ProposePr(request.clone()).valid() && offered(app, job).await,
        "not available"
    );
    worker::authorized(app, job, &[Operation::Deliver]).await?;
    let result = results::load(app, job, request.result).await?;
    publish::check_patch(&result.patch)?;
    let repo = &result.binding.target;
    let grant = publish::grant(app, &job.channel, &repo.provider, &repo.repository)
        .context("no write grant")?;
    let (target, repository_id) =
        publish::target(app, job, &repo.repository, &grant, &result.base).await?;
    let tree = baseline(app, job, &result).await?;
    let mut frozen = Frozen {
        id: job.id,
        result: result.id,
        source: result.job,
        actor: job.actor.clone(),
        channel: job.channel.clone(),
        root: job.root.clone(),
        scope_revision: job.scope_revision,
        policy_revision: repo.policy_revision,
        connection_revision: repo.connection_revision,
        provider: repo.provider.clone(),
        repository: repo.repository.clone(),
        repository_id,
        base: result.base.clone(),
        target,
        branch: publish::branch(job.id),
        title: request.title.clone(),
        grant,
        digest: result.patch_digest.clone(),
        expires: result.expires.min(Utc::now() + TimeDelta::minutes(10)),
        review: String::new(),
    };
    frozen.review = render(&frozen, &result.patch, &tree, &result.binding)?;
    frozen.current(app, job, job.id).await?;
    let sealed = visuals::seal(&app.config, job.id, TOOL, &serde_json::to_vec(&frozen)?)?;
    let inserted = sqlx::query(
        "INSERT INTO pr_reviews(run_id,result_id,team_id,generation,key_id,sealed,expires_at)
         SELECT id,$3,team_id,generation,$4,$5,least(expires_at,$6) FROM queue_runs
         WHERE id=$1 AND token=$2 AND stage='read' AND lease_until>clock_timestamp()
           AND expires_at>clock_timestamp() AND $6>clock_timestamp()
         ON CONFLICT DO NOTHING",
    )
    .bind(job.id)
    .bind(job.token)
    .bind(result.id)
    .bind(&app.config.key_id)
    .bind(sealed)
    .bind(frozen.expires)
    .execute(&app.db)
    .await?;
    ensure!(
        inserted.rows_affected() == 1,
        "review unavailable or already requested"
    );
    Ok(json!({"review": job.id}))
}

async fn open(
    app: &App,
    job: &Job,
    id: Uuid,
    request: &ProposePr,
    target: &Value,
) -> Result<(Frozen, Sealed)> {
    ensure!(*target == json!({"review": id}), "different review");
    let (key, bytes): (String, Vec<u8>) = sqlx::query_as(
        "SELECT key_id,sealed FROM pr_reviews WHERE run_id=$1 AND result_id=$2
         AND team_id=$3 AND generation=$4 AND expires_at>clock_timestamp()",
    )
    .bind(id)
    .bind(request.result)
    .bind(&job.team_id)
    .bind(job.generation)
    .fetch_one(&app.db)
    .await?;
    let frozen: Frozen =
        serde_json::from_slice(&visuals::open(&app.config, &key, id, TOOL, &bytes)?)?;
    ensure!(
        crate::sandbox::seed::tree::sha256(frozen.title.as_bytes()) == request.title
            && frozen.result == request.result,
        "review mismatch"
    );
    let result = frozen.current(app, job, id).await?;
    Ok((frozen, result))
}

/// Store only a commitment in the queue. The title lives with the private review.
pub(crate) fn receipt(request: &ProposePr) -> ProposePr {
    ProposePr {
        result: request.result,
        title: crate::sandbox::seed::tree::sha256(request.title.as_bytes()),
    }
}

pub(crate) async fn validate(
    app: &App,
    job: &Job,
    request: &ProposePr,
    target: &Value,
) -> Result<()> {
    open(app, job, job.id, &receipt(request), target).await?;
    Ok(())
}

/// Only expand an actual persisted proposal on the requester-only send path.
pub(crate) async fn preview(app: &App, job: &Job) -> Result<Option<String>> {
    let Some(p) = &job.proposal else {
        return Ok(None);
    };
    let Some(args) = p["action"].get("ProposePr") else {
        return Ok(None);
    };
    ensure!(
        job.stage == Stage::Send && p["ephemeral"] == true && job.slack_parts.is_none(),
        "private review required"
    );
    let request = serde_json::from_value(args.clone())?;
    let (frozen, _) = open(app, job, job.id, &request, &p["target"]).await?;
    Ok(Some(frozen.review))
}

/// A single-use approval has already been consumed by the current read lease.
/// Check it and the exact live grant again at every external write.
pub(crate) async fn recheck(app: &App, job: &Job, approved: &Approved) -> Result<()> {
    let result = approved.current(app, job, approved.id).await?;
    ensure!(
        result.patch == approved.patch && result.binding == approved.binding,
        "result changed"
    );
    let authorized: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM queue_runs j JOIN queue_runs p ON j.edit_of=p.id
           JOIN pr_reviews v ON v.run_id=p.id
           WHERE j.id=$1 AND j.token=$2 AND j.stage='read' AND j.edit_version=1
             AND j.lease_until>clock_timestamp() AND p.id=$3 AND p.consumed_at IS NOT NULL
             AND p.proposal_until>clock_timestamp() AND p.stage='sent'
             AND v.result_id=$4 AND v.expires_at>clock_timestamp()
             AND (p.actor,p.channel,p.root,p.scope_revision,p.grants)
               = (j.actor,j.channel,j.root,j.scope_revision,j.grants))",
    )
    .bind(job.id)
    .bind(job.token)
    .bind(approved.id)
    .bind(approved.result)
    .fetch_one(&app.db)
    .await?;
    ensure!(authorized, "approval unavailable");
    Ok(())
}

async fn approved(
    app: &App,
    job: &Job,
    id: Uuid,
    request: &ProposePr,
    target: &Value,
) -> Result<Approved> {
    let (frozen, result) = open(app, job, id, request, target).await?;
    let tree = baseline(app, job, &result).await?;
    ensure!(
        render(&frozen, &result.patch, &tree, &result.binding)? == frozen.review,
        "different review"
    );
    let current =
        publish::target(app, job, &frozen.repository, &frozen.grant, &frozen.base).await?;
    ensure!(
        current.0 == frozen.target && current.1 == frozen.repository_id,
        "repository changed"
    );
    let approved = Approved {
        frozen,
        patch: result.patch,
        binding: result.binding,
        baseline: tree,
    };
    recheck(app, job, &approved).await?;
    Ok(approved)
}

pub(crate) async fn apply(
    app: &App,
    job: &Job,
    id: Uuid,
    request: &ProposePr,
    target: &Value,
) -> Result<Outcome> {
    let outcome = match approved(app, job, id, request, target).await {
        Err(_) => Outcome::Changed,
        Ok(value) => match publish::publish(app, job, &value).await {
            Ok(link) => Outcome::Succeeded {
                label: Some("Pull request opened".into()),
                title: None,
                identifier: None,
                link: Some(link),
            },
            Err(error) if publish::conflict(&error) => Outcome::Changed,
            Err(_) => Outcome::Unknown,
        },
    };
    discard(app, id).await?;
    Ok(outcome)
}

/// The FK removes the sealed review together with the sealed patch.
pub(crate) async fn discard(app: &App, id: Uuid) -> Result<()> {
    sqlx::query(
        "DELETE FROM sandbox_results r USING pr_reviews p WHERE p.run_id=$1
         AND p.team_id=$2 AND p.generation=$3 AND r.id=p.result_id",
    )
    .bind(id)
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .execute(&app.db)
    .await?;
    Ok(())
}

pub(crate) async fn cleanup(app: &App) -> Result<()> {
    sqlx::query(
        "DELETE FROM sandbox_results r USING pr_reviews p WHERE p.team_id=$1 AND p.generation=$2
         AND r.id=p.result_id AND p.expires_at<=clock_timestamp()",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .execute(&app.db)
    .await?;
    Ok(())
}

fn safe_text(text: &str) -> bool {
    !text.chars().any(|c| {
        c.is_control() && !matches!(c, '\n' | '\r' | '\t')
            || matches!(c, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
    })
}

fn text(node: Option<&Node>) -> Result<&str> {
    match node {
        None => Ok(""),
        Some(Node::File { content, .. }) => Ok(std::str::from_utf8(content)?),
        Some(Node::Link { .. }) => anyhow::bail!("links cannot be reviewed"),
    }
}

/// A single complete replacement hunk per changed path. Only the unchanged
/// prefix and suffix are omitted. Line endings and missing final newlines
/// are explicit. Never clip a line or trust a guest-generated diff.
fn hunk(diff: &mut String, before: &str, after: &str) -> Result<(usize, usize)> {
    let old: Vec<_> = before.split_inclusive('\n').collect();
    let new: Vec<_> = after.split_inclusive('\n').collect();
    let start = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let tail = old[start..]
        .iter()
        .rev()
        .zip(new[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let old = &old[start..old.len() - tail];
    let new = &new[start..new.len() - tail];
    if old.is_empty() && new.is_empty() {
        return Ok((0, 0));
    }
    writeln!(
        diff,
        "@@ -{},{} +{},{} @@",
        start + usize::from(!old.is_empty()),
        old.len(),
        start + usize::from(!new.is_empty()),
        new.len()
    )?;
    for (sign, lines) in [('-', old), ('+', new)] {
        for line in lines {
            ensure!(
                line.len() <= MAX_CARD && safe_text(line),
                "line cannot be displayed safely"
            );
            diff.push(sign);
            diff.push_str(
                &line
                    .replace('\\', "\\\\")
                    .replace('\r', "\\r")
                    .replace('\t', "\\t"),
            );
            if !line.ends_with('\n') {
                diff.push_str("\n\\ No newline at end of file\n");
            }
            ensure!(diff.len() <= MAX_CARD, "diff too large for private review");
        }
    }
    Ok((new.len(), old.len()))
}

fn render(frozen: &Frozen, patch: &Patch, tree: &Tree, binding: &Binding) -> Result<String> {
    let applied = verify::apply(patch, tree, binding)?;
    let mut diff = String::new();
    let mut files = String::new();
    let (mut added, mut deleted) = (0, 0);
    for path in patch.ops.iter().flat_map(verify::Op::paths) {
        let old = tree.nodes.get(path);
        let new = applied.nodes.get(path);
        let (a, b) = (old.map_or(0, Node::mode), new.map_or(0, Node::mode));
        let name = serde_json::to_string(path)?;
        writeln!(diff, "File {name}  {a:o} → {b:o}")?;
        let (plus, minus) = hunk(&mut diff, text(old)?, text(new)?)?;
        writeln!(files, "{name}  +{plus} −{minus}")?;
        added += plus;
        deleted += minus;
    }
    let Frozen {
        repository,
        provider,
        base,
        branch,
        target,
        title,
        digest,
        expires,
        ..
    } = frozen;
    let card = format!(
        "Proposed action\nOpen a pull request on {provider} for {repository}\nTitle: {title}\nSource commit: {base}\nProposed branch: {branch}\nTarget branch: {target}\nPatch SHA-256: {digest}\n\nChanged files (+{added} −{deleted})\n{files}\nPushing the branch or opening this PR may start CI. Protected automation paths are blocked.\n\nFull diff (tabs, carriage returns and backslashes escaped)\n{diff}\nOnly you can approve or cancel. Expires at {} UTC.",
        expires.format("%Y-%m-%d %H:%M:%S")
    );
    ensure!(
        card.len() <= MAX_CARD && safe_text(&card),
        "review unsafe or too large"
    );
    Ok(card)
}

#[cfg(test)]
mod tests;
