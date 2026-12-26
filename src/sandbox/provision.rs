use super::{
    cache, lease, npm, policy, readiness,
    runtimes::{self, resolve},
    seed, toolset,
};
use crate::App;
use async_trait::async_trait;
use std::sync::atomic::Ordering;
use std::time::Duration;
use url::Url;

pub(super) const CACHE_DIR: &str = ".tool-cache";

pub(super) struct Host {
    trusted: runtimes::Trusted,
    npm: bool,
    cache: cache::Cache,
    tools: toolset::Tools,
}

impl Host {
    pub fn from_env(
        settings: &readiness::Settings,
        get: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> anyhow::Result<Option<Self>> {
        let trusted = runtimes::Trusted::from_env(&get)?;
        let npm = match get("HOOT_SANDBOX_NPM_LOCKS").as_deref() {
            None => false,
            Some(v) if v == "repository" => true,
            _ => anyhow::bail!("invalid HOOT_SANDBOX_NPM_LOCKS"),
        };
        if trusted.sources.is_empty() && !npm {
            return Ok(None);
        }
        let root = settings
            .runtime
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("missing sandbox runtime directory"))?;
        let limits = cache::Limits::from_env(|name| get(name)?.into_string().ok());
        let cache = cache::Cache::open(root.join(CACHE_DIR), limits)?;
        cache.prune();
        Ok(Some(Self {
            trusted,
            npm,
            cache,
            tools: toolset::Tools::from_env(get),
        }))
    }
}

pub(super) struct Request<'a> {
    pub host: &'a Host,
    pub repository: Option<(&'a seed::Seeded, &'a dyn seed::Provider)>,
    pub tools: &'a [(String, String)],
}

#[derive(Default)]
pub(super) struct Prepared {
    pub disk: Option<toolset::Toolset>,
    pub inventory: toolset::Inventory,
}

fn lockfile(tree: &seed::tree::Tree, manifest: &seed::tree::Manifest) -> Option<toolset::Lockfile> {
    let path = "package-lock.json";
    let entry = manifest.get(path)?;
    let seed::tree::Node::File { content, .. } = tree.nodes.get(path)? else {
        return None;
    };
    Some(toolset::Lockfile {
        bytes: content.clone(),
        sha256: cache::Digest::sha256_hex(&entry.sha256)?,
        registries: npm::Registries::default(),
    })
}

impl Request<'_> {
    pub async fn prepare(
        self,
        app: &App,
        binding: &lease::Binding,
    ) -> Result<Prepared, lease::Refused> {
        let access = Access {
            app,
            binding,
            repository: self
                .repository
                .map(|(seed, provider)| (&seed.binding.target, provider)),
        };
        let baseline = self
            .repository
            .map(|(seed, _)| runtimes::Baseline::of(seed))
            .transpose()
            .map_err(|_| lease::Refused::Denied("invalid_runtime_baseline"))?;
        let selected = runtimes::select(&self.host.trusted, baseline, self.tools);
        let plan = resolve::resolve(selected, &access, &access).await;
        let scope = format!(
            "{}:{}:{}:{}",
            binding.team_id, binding.generation, binding.channel, binding.scope_revision
        );
        let mut selection = toolset::Selection::from_plan(&scope, &plan);
        if self.host.npm
            && let Some((seed, _)) = self.repository
        {
            selection.lockfile = lockfile(&seed.tree, &seed.binding.manifest);
        }
        let result = toolset::prepare(
            &self.host.cache,
            &self.host.tools,
            selection,
            &access,
            &access,
            cache::Downloads::Allowed,
        )
        .await;
        if !access.active().await || !access.repository_allowed().await {
            return Err(lease::Refused::Denied("sandbox_revoked"));
        }
        let (disk, inventory) = result.map_err(|reason| {
            tracing::warn!(
                event = "sandbox.provision",
                reason = reason.reason(),
                "Runtime disk build failed"
            );
            lease::Refused::Boot
        })?;
        tracing::info!(
            event = "sandbox.provision",
            runtimes = inventory.runtimes.len(),
            missing = inventory.missing.len(),
            packages = inventory.npm.as_ref().map(|n| n.packages),
            mounted = disk.is_some(),
            "Sandbox tools prepared"
        );
        Ok(Prepared { disk, inventory })
    }
}

struct Access<'a> {
    app: &'a App,
    binding: &'a lease::Binding,
    repository: Option<(&'a seed::Target, &'a dyn seed::Provider)>,
}

impl Access<'_> {
    async fn active(&self) -> bool {
        let b = self.binding;
        !b.cancelled.load(Ordering::Acquire)
            && policy::peek_for(self.app, b.lessee, &b.request(policy::Action::Fetch, 0))
                .await
                .allowed
    }

    async fn repository_allowed(&self) -> bool {
        match self.repository {
            Some((target, provider)) => provider.check(target).await.is_ok(),
            None => true,
        }
    }

    async fn destination(&self, url: &Url) -> bool {
        let b = self.binding;
        resolve::approved(url)
            && crate::egress::admit(url).is_ok()
            && crate::channels::network_allowed(
                self.app,
                &b.team_id,
                b.generation,
                &b.channel,
                &url.origin().ascii_serialization(),
            )
            .await
            .unwrap_or(false)
    }
}

#[async_trait]
impl resolve::Permit for Access<'_> {
    async fn allow(&self) -> bool {
        let b = self.binding;
        !b.cancelled.load(Ordering::Acquire)
            && self.repository_allowed().await
            && policy::check_for(self.app, b.lessee, &b.request(policy::Action::Fetch, 0))
                .await
                .allowed
    }

    async fn revoked(&self) {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            if !self.active().await || !self.repository_allowed().await {
                return;
            }
        }
    }
}

#[async_trait]
impl resolve::Fetch for Access<'_> {
    async fn get(
        &self,
        url: &Url,
        format: resolve::Format,
        limit: usize,
    ) -> Result<Vec<u8>, resolve::Failure> {
        if !self.destination(url).await {
            return Err(resolve::Failure::Refused);
        }
        resolve::Egress::new(self.app).get(url, format, limit).await
    }
}

#[async_trait]
impl cache::Authorize for Access<'_> {
    async fn allows(&self, artifact: &cache::Artifact) -> bool {
        self.active().await
            && match artifact.url.as_ref() {
                Some(url) => self.destination(url).await,
                None => artifact.kind == cache::Kind::Toolset,
            }
    }
}

#[async_trait]
impl cache::Fetch for Access<'_> {
    async fn fetch(
        &self,
        artifact: &cache::Artifact,
        sink: &mut cache::Sink,
    ) -> Result<(), cache::FetchError> {
        use cache::FetchError;
        use resolve::Permit;
        let url = artifact.url.as_ref().ok_or(FetchError::Denied)?;
        if !self.allow().await || !self.destination(url).await {
            return Err(FetchError::Denied);
        }
        let download = async {
            let mut response = self
                .app
                .egress
                .get(url.clone())
                .header(reqwest::header::ACCEPT, "application/octet-stream")
                .timeout(Duration::from_secs(120))
                .send()
                .await
                .map_err(|_| FetchError::Failed)?;
            if response.status().is_redirection() {
                return Err(FetchError::Denied);
            }
            if response.status() == reqwest::StatusCode::NOT_FOUND {
                return Err(FetchError::NotFound);
            }
            if response.status() != reqwest::StatusCode::OK {
                return Err(FetchError::Failed);
            }
            if response
                .content_length()
                .is_some_and(|len| len > sink.limit())
            {
                return Err(FetchError::TooLarge);
            }
            while let Some(bytes) = response.chunk().await.map_err(|_| FetchError::Failed)? {
                sink.write(&bytes)?;
            }
            Ok(())
        };
        tokio::select! {
            result=download=>result,
            ()=self.revoked()=>Err(FetchError::Denied),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seed::tree::{Node, Tree};

    #[test]
    fn npm_only_uses_the_manifest_digest_of_the_root_file() {
        let mut tree = Tree::default();
        let file = Node::File {
            executable: false,
            content: br#"{"lockfileVersion":3,"packages":{}}"#.to_vec(),
        };
        tree.nodes
            .insert("app/package-lock.json".into(), file.clone());
        assert!(lockfile(&tree, &tree.manifest()).is_none());
        tree.nodes.insert("package-lock.json".into(), file);
        let manifest = tree.manifest();
        let verify = |tree: &Tree| {
            let pinned = lockfile(tree, &manifest).unwrap();
            npm::verify(
                npm::Approved {
                    bytes: &pinned.bytes,
                    sha256: &pinned.sha256,
                },
                &pinned.registries,
            )
        };
        assert!(verify(&tree).is_ok());
        tree.nodes.insert(
            "package-lock.json".into(),
            Node::File {
                executable: false,
                content: b"{}".to_vec(),
            },
        );
        assert!(matches!(verify(&tree), Err(npm::Refusal::LockfileChanged)));
    }

    #[test]
    fn runtime_downloads_do_not_enable_package_downloads() {
        let dir = crate::sandbox::testing::Dir::new("provision-settings");
        let mut settings = readiness::Settings::from_env(|_| None);
        settings.runtime = Some(dir.0.clone());
        assert!(Host::from_env(&settings, |_| None).unwrap().is_none());
        let host = Host::from_env(&settings, |key| {
            (key == "HOOT_SANDBOX_TOOL_SOURCES").then(|| "node".into())
        })
        .unwrap()
        .unwrap();
        assert!(!host.npm);
        let packages = Host::from_env(&settings, |key| {
            (key == "HOOT_SANDBOX_NPM_LOCKS").then(|| "repository".into())
        })
        .unwrap()
        .unwrap();
        assert!(packages.npm && packages.trusted.sources.is_empty());
    }
}
