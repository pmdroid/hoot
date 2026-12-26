//! The live [`seed::Provider`]: the channel's repository selection and the
//! connected providers, reached through the same guarded broker as the
//! read-only cache, so every provider call rechecks the grant, the
//! connection version, the channel scope and its network rules, including
//! for archive redirects.
use super::{Connections, Unavailable, body, head, provider_response};
use crate::{App, Job, broker, sandbox::seed};
use reqwest::StatusCode;

pub(crate) struct Live {
    app: App,
    job: Job,
    connections: Connections,
}

impl Live {
    /// `None` when the channel offers no repository connections.
    pub(crate) async fn new(app: &App, job: &Job) -> Option<Self> {
        let connections = super::connections(app, job).await?;
        Some(Self {
            app: app.clone(),
            job: job.clone(),
            connections,
        })
    }

    fn provider(&self, target: &seed::Target) -> Result<&super::Provider, seed::Refusal> {
        let provider = self
            .connections
            .provider(Some(&target.provider), false)
            .ok_or(seed::Refusal::NoProvider)?;
        if provider.connection() != target.connection
            || provider.stamp.0 != target.connection_revision
            || provider.stamp.1 != target.connection_digest
        {
            return Err(seed::Refusal::AccessChanged);
        }
        Ok(provider)
    }

    /// Rebuild the pinned target under the preview grant, without creating a
    /// provider client or extending the chat job's read privileges.
    pub(crate) async fn check_preview(
        app: &App,
        job: &Job,
        target: &seed::Target,
    ) -> anyhow::Result<()> {
        use anyhow::ensure;
        use seed::Provider;
        let live = Self::new(app, job)
            .await
            .ok_or_else(|| anyhow::anyhow!("no repository"))?;
        ensure!(
            live.target(&target.repository, Some(&target.provider))
                .await?
                == *target
        );
        let provider = live.provider(target)?;
        for origin in
            std::iter::once(&provider.source.origin).chain(provider.source.redirect_origin.iter())
        {
            ensure!(
                crate::channels::network_allowed(
                    app,
                    &job.team_id,
                    job.generation,
                    &job.channel,
                    origin
                )
                .await?
            );
        }
        let workspace = sqlx::query_as::<_, crate::Workspace>(
            "SELECT * FROM channel_workspace
            WHERE team_id=$1 AND generation=$2 AND channel=$3 AND scope_revision=$4 AND active",
        )
        .bind(&job.team_id)
        .bind(job.generation)
        .bind(&job.channel)
        .bind(job.scope_revision)
        .fetch_one(&app.db)
        .await?;
        for grant in job.pinned_grants() {
            ensure!(workspace.grants.contains(grant));
            crate::worker::current_connection(app, &workspace, grant).await?;
        }
        Ok(())
    }

    fn broker(&self, provider: &super::Provider) -> broker::Broker {
        provider.broker(&self.app, Some((&self.job, &self.connections.setting)))
    }
}

pub(crate) fn refusal(reason: Unavailable) -> seed::Refusal {
    use seed::Refusal;
    match reason {
        Unavailable::Scope | Unavailable::Changed => Refusal::AccessChanged,
        Unavailable::Restricted => Refusal::NotSelected,
        Unavailable::Source => Refusal::NoProvider,
        Unavailable::Network => Refusal::Network,
        Unavailable::Repository => Refusal::Revoked,
        Unavailable::RateLimited => Refusal::RateLimited,
        Unavailable::Size => Refusal::ArchiveTooLarge,
        Unavailable::Archive => Refusal::Unreadable,
        Unavailable::Provider | Unavailable::Timeout | Unavailable::Busy => {
            Refusal::ProviderUnavailable
        }
    }
}

#[async_trait::async_trait]
impl seed::Provider for Live {
    async fn target(
        &self,
        repository: &str,
        provider: Option<&str>,
    ) -> Result<seed::Target, seed::Refusal> {
        let assignment = self
            .connections
            .setting
            .assignment(repository)
            .ok_or(seed::Refusal::NotSelected)?;
        let provider = self
            .connections
            .provider(provider, false)
            .ok_or(seed::Refusal::NoProvider)?;
        Ok(seed::Target {
            repository: assignment.name,
            provider: provider.id.clone(),
            connection: provider.connection().to_owned(),
            connection_revision: provider.stamp.0,
            connection_digest: provider.stamp.1.clone(),
            policy_revision: assignment.revision,
        })
    }

    async fn check(&self, target: &seed::Target) -> Result<(), seed::Refusal> {
        let provider = self.provider(target)?;
        // The guard compares the live channel setting, which carries each
        // repository's policy revision, and the live connection stamp.
        self.broker(provider)
            .verify_repository()
            .await
            .map_err(|error| refusal(Unavailable::from_broker(error)))?;
        let assignment = self
            .connections
            .setting
            .assignment(&target.repository)
            .ok_or(seed::Refusal::NotSelected)?;
        if assignment.revision != target.policy_revision
            || !assignment.name.eq_ignore_ascii_case(&target.repository)
        {
            return Err(seed::Refusal::AccessChanged);
        }
        Ok(())
    }

    async fn head(&self, target: &seed::Target) -> Result<String, seed::Refusal> {
        let provider = self.provider(target)?;
        head(&self.broker(provider), provider, &target.repository)
            .await
            .map_err(refusal)
    }

    async fn archive(&self, target: &seed::Target, commit: &str) -> Result<Vec<u8>, seed::Refusal> {
        let provider = self.provider(target)?;
        let response = self
            .broker(provider)
            .repository_response(
                &provider.id,
                provider.connection(),
                &target.repository,
                Some(commit),
            )
            .await
            .map_err(|error| refusal(Unavailable::from_broker(error)))?;
        let response = provider_response(response).map_err(refusal)?;
        if response.status() != StatusCode::OK {
            return Err(seed::Refusal::ProviderUnavailable);
        }
        body(response, seed::tree::ARCHIVE_BYTES, Unavailable::Size)
            .await
            .map_err(refusal)
    }
}
