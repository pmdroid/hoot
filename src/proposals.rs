use crate::{
    App, Job, Operation, publish,
    repositories::SeedProvider,
    results,
    sandbox::{
        policy::Mode,
        seed::{Binding, tree::Tree},
        verify::{self, Patch, Sealed},
    },
    tools::{Action, ProposePr},
    worker,
};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, TimeDelta, Utc};
use uuid::Uuid;

pub(crate) const TOOL: &str = "sandbox_propose_pr";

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
    pub body: String,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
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
}

/// The publisher receives precisely the sealed patch and its trusted base.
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
        && publish::enabled(app).await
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
        let grant = publish::grant(app, job, &self.provider, &self.repository).await;
        let result = results::load(app, job, self.result).await?;
        self.matches(job, id, &result, grant.as_deref())?;
        Ok(result)
    }
}

pub(crate) async fn open_pull_request(app: &App, job: &Job, request: &ProposePr) -> Result<String> {
    ensure!(
        Action::ProposePr(request.clone()).valid() && offered(app, job).await,
        "not available"
    );
    worker::authorized(app, job, &[Operation::Deliver]).await?;
    if request.branch.is_some() {
        return publish::open_branch(app, job, request).await;
    }
    let result = results::load(app, job, request.result.context("no result")?).await?;
    publish::check_patch(&result.patch)?;
    let repo = &result.binding.target;
    let grant = publish::grant(app, job, &repo.provider, &repo.repository)
        .await
        .context("no write grant")?;
    let labels = request.labels.as_deref().unwrap_or_default();
    let (target, repository_id) = publish::target(
        app,
        job,
        &repo.provider,
        &repo.repository,
        &grant,
        &result.base,
        labels,
    )
    .await?;
    let tree = baseline(app, job, &result).await?;
    let frozen = Frozen {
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
        body: request.body.clone(),
        labels: request.labels.clone().unwrap_or_default(),
        assignees: request.assignees.clone().unwrap_or_default(),
        grant,
        digest: result.patch_digest.clone(),
        expires: result.expires.min(Utc::now() + TimeDelta::minutes(10)),
    };
    let approved = Approved {
        frozen,
        patch: result.patch,
        binding: result.binding,
        baseline: tree,
    };
    publish::publish(app, job, &approved).await
}

pub(crate) async fn recheck(app: &App, job: &Job, approved: &Approved) -> Result<()> {
    let result = approved.current(app, job, approved.id).await?;
    ensure!(
        result.patch == approved.patch && result.binding == approved.binding,
        "result changed"
    );
    let running: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM queue_runs WHERE id=$1 AND token=$2 AND stage='read'
             AND lease_until>clock_timestamp() AND expires_at>clock_timestamp())",
    )
    .bind(job.id)
    .bind(job.token)
    .fetch_one(&app.db)
    .await?;
    ensure!(running, "run ended");
    Ok(())
}
