use crate::{Access, App, Job, broker, channels, policy::Operation, registry, settings, worker};
use anyhow::Result;
use std::sync::Arc;
use url::Url;

#[derive(Clone)]
pub(super) struct Provider {
    pub(super) id: String,
    connection: String,
    stamp: (i64, String),
    pub(super) source: broker::repository::Source,
    installed: Option<Arc<registry::Portable>>,
    oauth: bool,
}

#[derive(Clone)]
pub(crate) struct Connections {
    pub(super) setting: channels::repositories::Setting,
    providers: Vec<Provider>,
}

pub(crate) async fn connections(app: &App, job: &Job) -> Option<Connections> {
    let setting = channels::repositories::offered(app, job).await?;
    let mut providers = Vec::new();
    let bundled = broker::Registry::bundled();
    for declaration in bundled.declarations() {
        if let Some(source) = &declaration.repository
            && let Ok(Some(stamp)) =
                stamp(app, &declaration.plugin, broker::SHARED, oauth(declaration)).await
        {
            providers.push(Provider {
                id: declaration.plugin.clone(),
                connection: broker::SHARED.into(),
                stamp,
                source: source.clone(),
                installed: None,
                oauth: oauth(declaration),
            });
        }
    }
    if !job.pinned_grants().is_empty()
        && let Ok(snapshot) = registry::load(app, Some(job)).await
    {
        for grant in job
            .pinned_grants()
            .iter()
            .filter(|grant| grant.operation == Access::Read)
        {
            if !grant
                .capabilities
                .contains(&broker::repository::read_capability(&grant.plugin))
            {
                continue;
            }
            let Some(plugin) = snapshot.installed.get(&grant.plugin) else {
                continue;
            };
            let Ok(declaration) = plugin.access.get(&grant.plugin) else {
                continue;
            };
            let Some(source) = &declaration.repository else {
                continue;
            };
            if let Ok(Some(stamp)) =
                stamp(app, &grant.plugin, &grant.connection, oauth(declaration)).await
            {
                providers.push(Provider {
                    id: grant.plugin.clone(),
                    connection: grant.connection.clone(),
                    stamp,
                    source: source.clone(),
                    installed: Some(plugin.clone()),
                    oauth: oauth(declaration),
                });
            }
        }
    }
    (!providers.is_empty()).then_some(Connections { setting, providers })
}

impl Connections {
    pub(crate) fn offers(&self, tool: &str) -> bool {
        tool != super::LIST
            || self
                .providers
                .iter()
                .any(|provider| provider.source.listing.is_some())
    }

    pub(super) fn provider(&self, id: Option<&str>, listing: bool) -> Option<&Provider> {
        let mut matches = self.providers.iter().filter(|provider| {
            (!listing || provider.source.listing.is_some()) && id.is_none_or(|id| provider.id == id)
        });
        let provider = matches.next()?;
        matches.next().is_none().then_some(provider)
    }

    pub(crate) fn description(&self) -> String {
        let mut ids: Vec<_> = self
            .providers
            .iter()
            .map(|provider| provider.id.as_str())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        let mut text = format!("Connected providers are {}.", ids.join(", "));
        if let Some(repositories) = &self.setting.repositories {
            text.push_str(&format!(
                " Allowed repositories are {}.",
                repositories.join(", ")
            ));
        }
        text
    }
}

fn oauth(declaration: &broker::manifest::Declaration) -> bool {
    matches!(
        declaration.credential,
        broker::manifest::Credential::Oauth2 { .. }
    )
}

async fn stamp(
    app: &App,
    plugin: &str,
    connection: &str,
    oauth: bool,
) -> sqlx::Result<Option<(i64, String)>> {
    sqlx::query_as(
        "SELECT i.revision,encode(sha256(convert_to(jsonb_agg(jsonb_build_array(c.field_name,c.key_id,encode(c.nonce,'hex'))
             ORDER BY c.field_name)::text,'UTF8')),'hex')
         FROM plugin_installations i JOIN workspace w USING(team_id)
         JOIN plugin_credentials c USING(team_id,plugin_id)
         WHERE i.team_id=$1 AND w.generation=$2 AND i.plugin_id=$3 AND c.connection_id=$4 AND i.state='enabled'
           AND (NOT $5 OR EXISTS (SELECT FROM plugin_grants g
                                  WHERE g.team_id=i.team_id AND g.plugin_id=i.plugin_id
                                    AND g.connection_id=c.connection_id))
         GROUP BY i.revision HAVING min(c.revision)=max(c.revision)",
    )
    .bind(&app.config.team_id)
    .bind(app.config.generation)
    .bind(plugin)
    .bind(connection)
    .bind(oauth)
    .fetch_optional(&app.db)
    .await
}

impl Provider {
    pub(super) fn cache_key(&self, repository: &str) -> String {
        format!(
            "{}:{}:{}:{}:{repository}",
            self.id, self.connection, self.stamp.0, self.stamp.1
        )
    }

    pub(super) fn broker(
        &self,
        app: &App,
        job: &Job,
        setting: &channels::repositories::Setting,
    ) -> broker::Broker {
        let broker = match &self.installed {
            Some(installed) => installed.broker(app, &self.id, Some((job, Access::Read))),
            None => broker::Broker::new(
                broker::Registry::bundled(),
                Arc::new(settings::grants::PgStore(app.clone())),
                app.egress.clone(),
            ),
        };
        #[cfg(test)]
        let broker = match &app.setup.endpoint {
            Some(base) => broker.with_rewrite(base),
            None => broker,
        };
        broker.guarded(Guard {
            app: app.clone(),
            job: job.clone(),
            provider: self.clone(),
            setting: setting.clone(),
        })
    }

    pub(super) fn connection(&self) -> &str {
        &self.connection
    }
}

struct Guard {
    app: App,
    job: Job,
    provider: Provider,
    setting: channels::repositories::Setting,
}

#[async_trait::async_trait]
impl broker::Guard for Guard {
    async fn check(&self) -> Result<()> {
        let (app, job, provider) = (&self.app, &self.job, &self.provider);
        worker::authorized(app, job, &[Operation::ModelInput])
            .await
            .map_err(|_| super::Unavailable::Scope)?;
        let live = channels::repositories::offered(app, job).await;
        let credential = stamp(app, &provider.id, &provider.connection, provider.oauth).await?;
        if live.as_ref() != Some(&self.setting) || credential.as_ref() != Some(&provider.stamp) {
            return Err(super::Unavailable::Scope.into());
        }
        self.check_origin(&provider.source.origin).await?;
        if let Some(origin) = &provider.source.redirect_origin {
            self.check_origin(origin).await?;
        }
        Ok(())
    }

    async fn check_target(&self, url: &Url) -> Result<()> {
        self.check_origin(&url.origin().ascii_serialization()).await
    }
}

impl Guard {
    async fn check_origin(&self, origin: &str) -> Result<()> {
        let (app, job) = (&self.app, &self.job);
        if channels::network_allowed(app, &job.team_id, job.generation, &job.channel, origin)
            .await?
        {
            return Ok(());
        }
        let _ = channels::audit_network_denied(app, job, "destination_restricted").await;
        Err(super::Unavailable::Network.into())
    }
}
