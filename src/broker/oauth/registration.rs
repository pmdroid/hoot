//! Only Apps may initiate registration. Issuer responses stay in the host.
use super::*;
use crate::broker::manifest::Registration;
use serde_json::json;
use std::time::Duration;

pub(crate) struct Request<'a> {
    broker: &'a Broker,
    registration: &'a Registration,
    callback: String,
    pub binding: String,
}

impl<'a> Request<'a> {
    pub fn new(broker: &'a Broker, plugin: &str, public_url: &str) -> Result<Self> {
        let declaration = broker.registry.get(plugin)?;
        let Credential::Oauth2 {
            registration: Some(registration),
            authorization_url,
            token_url,
            ..
        } = &declaration.credential
        else {
            bail!("registration unavailable")
        };
        let callback = redirect_uri(public_url, plugin);
        let binding = state_digest(&serde_json::to_string(&(
            &registration.issuer,
            &registration.registration_endpoint,
            authorization_url,
            token_url,
            &callback,
        ))?);
        Ok(Self {
            broker,
            registration,
            callback,
            binding,
        })
    }

    pub async fn verify(&self) -> Result<()> {
        self.registration
            .verified_endpoint(&self.broker.http)
            .await?;
        Ok(())
    }

    pub async fn send(&self) -> Result<Zeroizing<String>> {
        let endpoint = crate::broker::manifest::endpoint(&self.registration.registration_endpoint)?;
        if let Some(runtime) = &self.broker.runtime {
            runtime.check().await?;
        }
        let request = self
            .broker
            .http
            .post(self.broker.wire(&endpoint)?)
            .header("Accept", "application/json")
            .json(&json!({
                "client_name":"Hoot",
                "redirect_uris":[self.callback],
                "grant_types":["authorization_code","refresh_token"],
                "response_types":["code"],
                "token_endpoint_auth_method":"none"
            }));
        let (data, _) = crate::broker::receive_page(
            request,
            crate::broker::MAX_TOKEN_RESPONSE,
            Duration::from_secs(8),
            crate::broker::ResponseKind::Registration,
            None,
        )
        .await?;
        validate(&data, &self.callback)?;
        Ok(Zeroizing::new(serde_json::to_string(&data)?))
    }

    pub fn fields(&self, raw: &str) -> Result<crate::broker::store::Fields> {
        let data: Value =
            serde_json::from_str(raw).map_err(|_| anyhow::anyhow!("invalid registration"))?;
        let id = validate(&data, &self.callback)?;
        Ok(std::collections::BTreeMap::from([
            ("client_id".into(), Zeroizing::new(id.as_bytes().to_vec())),
            (
                "registration_binding".into(),
                Zeroizing::new(self.binding.as_bytes().to_vec()),
            ),
        ]))
    }
}

fn validate<'a>(data: &'a Value, callback: &str) -> Result<&'a str> {
    let id = data["client_id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 256 && id.bytes().all(|b| b.is_ascii_graphic()))
        .context("invalid public client")?;
    ensure!(
        data.get("error").is_none()
            && data["redirect_uris"] == json!([callback])
            && data["response_types"] == json!(["code"])
            && data["token_endpoint_auth_method"] == "none"
            && data["grant_types"].as_array().is_some_and(|g| g.len() == 2
                && g.contains(&json!("authorization_code"))
                && g.contains(&json!("refresh_token"))),
        "issuer changed client metadata"
    );
    for key in ["client_secret", "registration_access_token"] {
        if let Some(value) = data.get(key) {
            ensure!(
                value.as_str().is_some_and(|s| !s.is_empty()
                    && s != id
                    && s.bytes().all(|b| b.is_ascii_graphic())),
                "invalid registration credential"
            );
        }
    }
    for key in ["client_id_issued_at", "client_secret_expires_at"] {
        ensure!(
            data.get(key).is_none_or(Value::is_u64),
            "invalid registration timestamp"
        );
    }
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_rejects_changed_metadata_and_credential_confusion() {
        let callback = "https://hoot.example/auth/plugins/test/callback";
        let response = json!({
            "client_id":"public",
            "redirect_uris":[callback],
            "response_types":["code"],
            "grant_types":["refresh_token","authorization_code"],
            "token_endpoint_auth_method":"none"
        });
        assert_eq!(validate(&response, callback).unwrap(), "public");
        for (key, value) in [
            ("client_id", json!("")),
            ("client_id", json!("x".repeat(257))),
            ("client_id", json!("client\n")),
            ("redirect_uris", json!([callback, "https://other.example"])),
            ("grant_types", json!(["authorization_code"])),
            ("response_types", json!(["token"])),
            ("token_endpoint_auth_method", json!("client_secret_post")),
            ("client_secret", json!("public")),
            ("registration_access_token", json!("public")),
            ("client_secret_expires_at", json!(-1)),
            ("error", json!("invalid_redirect_uri")),
        ] {
            let mut changed = response.clone();
            changed[key] = value;
            assert!(validate(&changed, callback).is_err(), "{key}");
        }
    }
}
