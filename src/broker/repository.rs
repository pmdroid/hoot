use super::{Broker, credential, fill, manifest};
use crate::egress;
use anyhow::{Context, Result, ensure};
use reqwest::{Response, StatusCode, header};
use serde::Deserialize;
use std::collections::BTreeSet;
use url::Url;

pub(crate) fn read_capability(plugin: &str) -> String {
    format!("{plugin}.repository")
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Source {
    pub origin: String,
    revision_route: String,
    archive_route: String,
    revision_pointer: Option<String>,
    revision_accept: Option<String>,
    pub redirect_origin: Option<String>,
    pub listing: Option<Listing>,
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Listing {
    route: String,
    items_pointer: Option<String>,
    pub name_pointer: String,
}

fn valid_pointer(pointer: &str) -> bool {
    pointer.starts_with('/')
        && pointer.len() <= 100
        && pointer
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'~'))
}

impl Listing {
    pub(crate) fn items<'a>(
        &self,
        response: &'a serde_json::Value,
    ) -> Option<&'a [serde_json::Value]> {
        let value = match &self.items_pointer {
            Some(pointer) => response.pointer(pointer)?,
            None => response,
        };
        value.as_array().map(Vec::as_slice)
    }
}

impl Source {
    pub(super) fn validate(&self, plugin: &manifest::Declaration) -> Result<()> {
        use manifest::Credential;
        let authorized = match &plugin.credential {
            Credential::ApiKey { .. }
            | Credential::PrivateKey {
                exchange: Some(_), ..
            } => true,
            Credential::Oauth2 {
                resource: None,
                write_scopes,
                allow_write_without_scope: false,
                ..
            } => write_scopes.is_empty(),
            _ => false,
        };
        ensure!(
            plugin.origins.contains(&self.origin)
                && self
                    .redirect_origin
                    .as_ref()
                    .is_none_or(|origin| plugin.origins.contains(origin))
                && plugin.destination.is_none()
                && authorized,
            "repository source requires reviewed origins and supported authentication"
        );
        fn fields(route: &str) -> Result<BTreeSet<&str>> {
            Ok(manifest::placeholders(route)?.into_iter().collect())
        }
        ensure!(
            fields(&self.revision_route)? == BTreeSet::from(["owner", "repo"])
                && fields(&self.archive_route)? == BTreeSet::from(["owner", "repo", "revision"]),
            "invalid repository routes"
        );
        if let Some(listing) = &self.listing {
            ensure!(
                fields(&listing.route)?.is_empty()
                    && valid_pointer(&listing.name_pointer)
                    && listing.items_pointer.as_deref().is_none_or(valid_pointer),
                "invalid repository listing"
            );
        }
        ensure!(
            self.revision_pointer.as_deref().is_none_or(valid_pointer)
                && self.revision_accept.as_deref().is_none_or(|value| {
                    value.starts_with("application/")
                        && value.len() <= 80
                        && value.bytes().all(|b| {
                            b.is_ascii_alphanumeric()
                                || matches!(b, b'/' | b'+' | b'.' | b'-' | b'_')
                        })
                }),
            "invalid repository revision format"
        );
        Ok(())
    }

    fn url(&self, repository: &str, revision: Option<&str>) -> Result<Url> {
        ensure!(
            crate::repositories::valid_repository(repository),
            "invalid repository"
        );
        let (owner, repo) = repository.split_once('/').context("invalid repository")?;
        let route = if revision.is_some() {
            &self.archive_route
        } else {
            &self.revision_route
        };
        fill(&self.origin, route, |field| match field {
            "owner" => Some(owner.into()),
            "repo" => Some(repo.into()),
            "revision" => revision.map(str::to_owned),
            _ => None,
        })
    }

    pub(crate) fn revision(&self, bytes: &[u8]) -> Result<String> {
        let revision = if let Some(pointer) = &self.revision_pointer {
            let data: serde_json::Value = serde_json::from_slice(bytes)?;
            data.pointer(pointer)
                .and_then(serde_json::Value::as_str)
                .context("missing repository revision")?
                .to_owned()
        } else {
            std::str::from_utf8(bytes)?
                .trim_end_matches('\n')
                .to_owned()
        };
        ensure!(
            matches!(revision.len(), 40 | 64) && revision.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid repository revision"
        );
        Ok(revision)
    }

    fn redirect(&self, response: &Response) -> Result<Url> {
        let origin = self
            .redirect_origin
            .as_ref()
            .context("unexpected archive redirect")?;
        let destination = Url::parse(
            response
                .headers()
                .get(header::LOCATION)
                .context("missing archive redirect")?
                .to_str()?,
        )?;
        ensure!(
            destination.origin().ascii_serialization() == *origin
                && destination.username().is_empty()
                && destination.password().is_none()
                && destination.fragment().is_none(),
            "unapproved archive redirect"
        );
        egress::admit(&destination)?;
        Ok(destination)
    }
}

impl Broker {
    pub(crate) async fn verify_repository(&self) -> Result<()> {
        self.accept_step().await
    }

    pub(crate) async fn repository_listing(
        &self,
        plugin: &str,
        connection: &str,
        page: u32,
        page_size: usize,
    ) -> Result<Response> {
        let declaration = self.registry.get(plugin)?;
        let source = declaration
            .repository
            .as_ref()
            .context("missing repository source")?;
        let listing = source
            .listing
            .as_ref()
            .context("missing repository listing")?;
        let mut url = fill(&source.origin, &listing.route, |_| None)?;
        url.query_pairs_mut()
            .append_pair("page", &page.to_string())
            .append_pair("per_page", &page_size.to_string());
        self.repository_get(declaration, connection, &url, Some("application/json"))
            .await
    }

    pub(crate) async fn repository_response(
        &self,
        plugin: &str,
        connection: &str,
        repository: &str,
        revision: Option<&str>,
    ) -> Result<Response> {
        let declaration = self.registry.get(plugin)?;
        let source = declaration
            .repository
            .as_ref()
            .context("missing repository source")?;
        let url = source.url(repository, revision)?;
        let accept = revision
            .is_none()
            .then_some(source.revision_accept.as_deref())
            .flatten();
        let response = self
            .repository_get(declaration, connection, &url, accept)
            .await?;
        if revision.is_some()
            && matches!(
                response.status(),
                StatusCode::FOUND | StatusCode::TEMPORARY_REDIRECT
            )
        {
            let destination = source.redirect(&response)?;
            self.accept_step().await?;
            self.check_target(&destination).await?;
            return Ok(self.http.get(self.wire(&destination)?).send().await?);
        }
        Ok(response)
    }

    async fn repository_get(
        &self,
        declaration: &manifest::Declaration,
        connection: &str,
        url: &Url,
        accept: Option<&str>,
    ) -> Result<Response> {
        self.accept_step().await?;
        self.check_target(url).await?;
        let headers = credential::headers_for(
            self,
            declaration,
            connection,
            manifest::Access::Read,
            url,
            "",
        )
        .await?;
        let mut request = self
            .http
            .get(self.wire(url)?)
            .header(header::CACHE_CONTROL, "no-cache");
        if let Some(accept) = accept {
            request = request.header(header::ACCEPT, accept);
        }
        for (name, value) in headers {
            let mut value = header::HeaderValue::from_str(value.as_str())
                .map_err(|_| anyhow::anyhow!("invalid repository credential"))?;
            value.set_sensitive(true);
            request = request.header(name, value);
        }
        self.accept_step().await?;
        Ok(request.send().await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn repository_source_is_independently_reviewed_and_pins_repository_and_commit() {
        let source = json!({
            "origin":"https://code.example",
            "revisionRoute":"/projects/{owner}/{repo}/head",
            "revisionPointer":"/commit/id",
            "archiveRoute":"/projects/{owner}/{repo}/archive/{revision}",
            "redirectOrigin":"https://archives.example"
        });
        let access = json!({"version":1,"plugins":[{
            "version":1,"plugin":"forge_fixture","origins":["https://code.example","https://archives.example"],
            "credential":{"kind":"api_key","fields":[{"name":"api_key","label":"Token","kind":"secret","max_bytes":1024}],
                "headers":[{"name":"Authorization","field":"api_key","prefix":"Bearer "}]},
            "operations":{"setup_validate":{"method":"GET","access":"read","origin":"https://code.example","route":"/user","body":false,"query":[],"max_bytes":1024,"timeout_ms":1000}},"repository":source
        }]});
        let manifest = manifest::parse(&access.to_string()).unwrap();
        let declaration = &manifest.plugins[0];
        let mut approval = json!({"version":1, "plugins":{"forge_fixture":{
            "origins":["https://code.example","https://archives.example"],
            "credential":{"kind":"api_key","headers":["Authorization"]},
            "operations":{"setup_validate":"read"}
        }}});
        let unchecked = super::super::policy::parse(&approval.to_string()).unwrap();
        assert!(super::super::policy::admit(declaration, unchecked.get("forge_fixture")).is_err());
        approval["plugins"]["forge_fixture"]["repository"] = source;
        let approvals = super::super::policy::parse(&approval.to_string()).unwrap();
        super::super::policy::admit(declaration, approvals.get("forge_fixture")).unwrap();

        let source = declaration.repository.as_ref().unwrap();
        let commit = "a".repeat(40);
        assert_eq!(
            source
                .revision(json!({"commit":{"id":commit}}).to_string().as_bytes())
                .unwrap(),
            commit
        );
        assert_eq!(
            source.url("owner/sample", Some(&commit)).unwrap().as_str(),
            format!("https://code.example/projects/owner/sample/archive/{commit}")
        );
        assert!(source.url("owner/..", None).is_err());
    }
}
