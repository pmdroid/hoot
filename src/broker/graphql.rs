//! Bounded GraphQL and hosted MCP workflows for connections whose existing host loader
//! supplies an Authorization value. A confirmed call gets one mutation only.
use super::{
    Broker, Planned, Registry,
    manifest::{Access, Credential, Declaration},
};
use crate::{
    diag::{Class, Fault},
    plugins::{self, Bundle},
    providers::{self, apps::Summary, retry},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn plan(
    d: &Declaration,
    source: Bundle,
    operation: &str,
    access: Access,
    index: usize,
    step: Value,
) -> Result<Planned> {
    ensure!(
        matches!(d.credential, Credential::HostAuthorization { .. }) && d.plugin == source.id,
        "wrong connection"
    );
    let name = step["call"]["operation"]
        .as_str()
        .context("missing call")?
        .to_owned();
    let op = d.operations.get(&name).context("undeclared document")?;
    ensure!(
        op.access == access
            && op
                .steps
                .get(operation)
                .is_some_and(|positions| positions.contains(&index)),
        "unexpected workflow step"
    );
    Broker::validate(&Value::Null, d, &name, op, step, Value::Null, source)
}

fn data(mut response: Value) -> Result<Value> {
    if !response["errors"].is_null() || !response["data"].is_object() {
        let class = if response["data"].is_object() {
            Class::GraphqlPartial
        } else {
            Class::GraphqlErrors
        };
        return Err(Fault::new(class, "GraphQL request rejected").into());
    }
    Ok(response["data"].take())
}

// Existing OAuth connections supply a complete header. Paired API keys
// supply just the selected reader or writer token.
fn workflow_bearer(key: &str) -> Result<reqwest::header::HeaderValue> {
    let token = key.strip_prefix("Bearer ").unwrap_or(key);
    ensure!(
        !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()),
        "invalid workflow credential"
    );
    let raw = zeroize::Zeroizing::new(format!("Bearer {token}"));
    let mut value = reqwest::header::HeaderValue::from_str(&raw)?;
    value.set_sensitive(true);
    Ok(value)
}

async fn send(
    http: &reqwest::Client,
    key: &str,
    plugin: &'static str,
    plan: Planned,
    success_field: Option<&str>,
    guard: Option<&dyn super::Guard>,
    #[cfg(test)] endpoint: Option<&str>,
) -> Result<Value> {
    crate::egress::admit(&plan.url)?;
    let url = plan.url.as_str();
    #[cfg(test)]
    let url = endpoint.unwrap_or(url);
    let hosted = plan.mcp.as_deref() == Some(super::mcp::AUTO);
    let mut value = if hosted {
        workflow_bearer(key)?
    } else {
        reqwest::header::HeaderValue::from_str(key)?
    };
    value.set_sensitive(true);
    let req = http.post(url).header("Authorization", value);
    let req = if hosted { req } else { req.json(&plan.body) };
    let start = Instant::now();
    let read = plan.access == Access::Read;
    let mut attempt = 1;
    let result = loop {
        if let Some(g) = guard {
            g.check().await?;
            g.check_target(&plan.url).await?;
        }
        let request = req.try_clone().context("invalid workflow request")?;
        let response = if hosted {
            let registry = Registry::bundled();
            super::mcp::hosted(registry.get(plugin)?, guard, request, &plan)
                .await
                .map_err(anyhow::Error::from)
                .and_then(|(reply, _)| {
                    ensure!(
                        reply["result"].get("isError").is_none_or(|v| v == false),
                        "MCP tool failed"
                    );
                    Ok(reply)
                })
        } else {
            providers::receive_page(
                request.send(),
                plan.max_bytes,
                plan.timeout.min(Duration::from_secs(12)),
                true,
            )
            .await
            .and_then(|(body, _)| {
                let result = data(body)?;
                if let Some(field) = success_field {
                    ensure!(
                        result[&plan.operation][field] == true,
                        Fault::new(Class::WriteRejected, "mutation rejected")
                    );
                }
                Ok(result)
            })
        };
        if read
            && let Err(e) = &response
            && let Some(delay) = e.downcast_ref::<retry::Temporary>()
            && retry::wait(plugin, attempt, *delay, crate::diag::classify(e).0.label()).await
        {
            attempt += 1;
        } else {
            break response;
        }
    };
    crate::diag::provider(plugin, &plan.operation, start, &result, true, read);
    result
}

impl Broker {
    pub(crate) async fn setup_graphql(
        &self,
        plugin: &str,
        operation: &str,
        key: &str,
        variables: Value,
    ) -> Result<Value> {
        ensure!(operation.starts_with("setup_"), "not a setup operation");
        let source = super::bundled_source(plugin).context("missing plugin")?;
        let request = plan(
            self.registry.get(plugin)?,
            source,
            operation,
            Access::Read,
            0,
            json!({"call":{"operation":operation,"params":{},"query":{},"body":variables}}),
        )?;
        #[cfg(test)]
        let url = self.wire(&request.url)?;
        send(
            &self.http,
            key,
            source.id,
            request,
            None,
            None,
            #[cfg(test)]
            Some(url.as_str()),
        )
        .await
    }
}

/// Reason label of a commit refused because its mutation is not the one
/// the requester confirmed. Nothing was sent.
pub(crate) const CHANGED: &str = "confirmed request changed";

/// The one mutation a confirmed workflow call sends, planned without any
/// request. Its digest binds the confirmation card to that exact request.
pub(crate) async fn draft(plugin: &str, operation: &str, args: Value) -> Result<Planned> {
    let registry = Registry::bundled();
    let d = registry.get(plugin)?;
    let source = super::bundled_source(plugin).context("missing plugin")?;
    let input = json!({"operation":operation,"args":args,"results":[]});
    let start = Instant::now();
    let step = plugins::run(&source, input).await?;
    providers::rest::contract(
        &source,
        start,
        plan(d, source, operation, Access::Write, 0, step),
    )
}

/// `confirmed` is the digest of the mutation shown on the confirmation card.
/// A write whose planned mutation has another digest is refused unsent.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn invoke(
    http: &reqwest::Client,
    plugin: &str,
    key: &str,
    operation: &str,
    args: Value,
    access: Access,
    confirmed: Option<&str>,
    guard: Option<&dyn super::Guard>,
    #[cfg(test)] endpoint: Option<&str>,
) -> Result<Summary> {
    let registry = Registry::bundled();
    let d = registry.get(plugin)?;
    let source = super::bundled_source(plugin).context("missing plugin")?;
    let mut results = Vec::<Value>::new();
    loop {
        let input = json!({"operation":operation,"args":args,"results":results});
        let start = Instant::now();
        let step = plugins::run(&source, input).await?;
        if let Some(done) = step.get("done") {
            let checked = (|| {
                ensure!(
                    step.as_object().is_some_and(|o| o.len() == 1)
                        && (access == Access::Read || results.len() == 1),
                    "unexpected workflow result"
                );
                Ok(Summary {
                    data: done.get("data").context("missing result")?.clone(),
                    link: done["link"].as_str().context("missing link")?.into(),
                })
            })();
            return providers::rest::contract(&source, start, checked);
        }
        let request = providers::rest::contract(
            &source,
            start,
            plan(d, source, operation, access, results.len(), step),
        )?;
        if access == Access::Write && confirmed.is_some_and(|digest| digest != request.digest()) {
            tracing::warn!(
                event = "run.confirm",
                outcome = "refused",
                reason = "request_changed",
                plugin = source.id,
                operation,
                "planned mutation differs from the confirmed request"
            );
            return Err(crate::agent::Failure::App(CHANGED).into());
        }
        let success_field = d.operations[&request.operation].success_field.as_deref();
        results.push(
            send(
                http,
                key,
                source.id,
                request,
                success_field,
                guard,
                #[cfg(test)]
                endpoint,
            )
            .await?,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hosted_credentials_preserve_oauth_and_wrap_selected_keys() -> Result<()> {
        for key in ["token", "Bearer token"] {
            let value = workflow_bearer(key)?;
            assert!(value.is_sensitive());
            assert_eq!(value, "Bearer token");
        }
        assert!(workflow_bearer("Bearer ").is_err());
        assert!(workflow_bearer("Bearer Bearer token").is_err());
        Ok(())
    }

    #[tokio::test]
    async fn a_confirmed_write_sends_only_the_mutation_its_card_was_bound_to() -> Result<()> {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let plugin = crate::providers::connection::id();
        let args = |body: &str| {
            json!({"input":{"identifier":"ENG-42","body":body},
                "target":{"identifier":"ENG-42","issue_id":"11111111-2222-4333-8444-555555555555","project":null}})
        };
        let shown = draft(plugin, "Comment", args("Looks good")).await?;
        assert!(shown.preview()["body"].to_string().contains("Looks good"));
        let same = draft(plugin, "Comment", args("Looks good")).await?;
        assert_eq!(shown.digest(), same.digest());
        let other = draft(plugin, "Comment", args("Something else")).await?;
        assert_ne!(shown.digest(), other.digest());

        let sent = Arc::new(AtomicUsize::new(0));
        let seen = sent.clone();
        let router = axum::Router::new().route(
            "/",
            axum::routing::post(move || {
                seen.fetch_add(1, Ordering::SeqCst);
                async { axum::Json(json!({"errors":[{"message":"stop"}]})) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let http = reqwest::Client::builder().no_proxy().build()?;
        let run = |body: &'static str| {
            invoke(
                &http,
                plugin,
                "writer",
                "Comment",
                args(body),
                Access::Write,
                Some(shown.digest()),
                None,
                Some(&endpoint),
            )
        };
        let refused = run("Something else").await.err().context("refused")?;
        assert_eq!(
            refused.downcast_ref::<crate::agent::Failure>(),
            Some(&crate::agent::Failure::App(CHANGED))
        );
        assert_eq!(sent.load(Ordering::SeqCst), 0);
        // The bound mutation is sent. The fixture rejects it afterwards.
        let failed = run("Looks good").await.err().context("rejected")?;
        assert!(failed.downcast_ref::<crate::agent::Failure>().is_none());
        assert!(sent.load(Ordering::SeqCst) > 0);
        server.abort();
        Ok(())
    }

    #[test]
    fn hosted_workflows_require_pinned_writes_and_approved_positions() -> Result<()> {
        let mut d: Declaration = serde_json::from_value(json!({
            "version":1,"plugin":"paired_fixture","origins":["https://fixture.example"],
            "credential":{"kind":"host_authorization","fields":[],"resource":{"scope":"account"}},
            "operations":{"add":{"access":"write","method":"POST","origin":"https://fixture.example","route":"/mcp","body":true,"mcp":"auto","mcp_tool":"create_issue","steps":{"Add":[0]},"query":[],"max_bytes":1024,"timeout_ms":500}}
        }))?;
        d.check()?;
        let source = Bundle {
            id: "paired_fixture",
            source: "",
        };
        let call = |name| {
            json!({"call":{"operation":"add","params":{},"query":{},"body":{
                "jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":{},"_meta":{"io.modelcontextprotocol/protocolVersion":super::super::mcp::SDK_VERSION}}
            }}})
        };
        assert!(plan(&d, source, "Add", Access::Write, 0, call("create_issue")).is_ok());
        assert!(plan(&d, source, "Add", Access::Write, 0, call("other")).is_err());
        assert!(plan(&d, source, "Add", Access::Read, 0, call("create_issue")).is_err());
        assert!(plan(&d, source, "Add", Access::Write, 1, call("create_issue")).is_err());
        d.operations.get_mut("add").unwrap().mcp_tool = None;
        assert!(d.check().is_err());
        Ok(())
    }

    #[test]
    fn identity_operation_requires_independent_approval() -> Result<()> {
        let mut paired: Declaration = serde_json::from_value(json!({
            "version":1,"plugin":"paired_fixture","origins":["https://fixture.example"],
            "credential":{"kind":"host_authorization","fields":[],"resource":{"scope":"account"},"pair_identity":"who"},
            "operations":{"who":{"access":"read","method":"POST","origin":"https://fixture.example","route":"/graphql","body":true,"graphql":"query Who { account { id } }","steps":{"who":[0]},"query":[],"max_bytes":1024,"timeout_ms":500}}
        }))?;
        let approval = serde_json::from_value(json!({
            "origins":["https://fixture.example"],"operations":{"who":"read"},
            "credential":{"kind":"host_authorization","resource":{"scope":"account"},"pair_identity":"who"}
        }))?;
        let admit = |d: &Declaration| crate::broker::policy::admit(d, Some(&approval));
        admit(&paired)?;
        if let Credential::HostAuthorization { pair_identity, .. } = &mut paired.credential {
            *pair_identity = Some("unreviewed".into());
        }
        assert!(admit(&paired).is_err());
        Ok(())
    }

    #[test]
    fn only_approved_steps_can_use_a_host_credential() -> Result<()> {
        let d: Declaration = serde_json::from_value(json!({
          "version":1,"plugin":"workflow_fixture","origins":["https://fixture.example"],
          "credential":{"kind":"host_authorization","fields":[],"resource":{"area":"all"}},
          "operations":{
            "find":{"access":"read","method":"POST","origin":"https://fixture.example","route":"/graphql","body":true,"graphql":"query Find { items { id } }","steps":{"Add":[0]},"query":[],"max_bytes":1024,"timeout_ms":500},
            "add":{"access":"write","method":"POST","origin":"https://fixture.example","route":"/graphql","body":true,"graphql":"mutation Add { add { ok } }","steps":{"Add":[0]},"success_field":"ok","query":[],"max_bytes":1024,"timeout_ms":500}
          }
        }))?;
        d.check()?;
        let source = Bundle {
            id: "workflow_fixture",
            source: "",
        };
        let call = |name: &str| json!({"call":{"operation":name,"params":{},"query":{},"body":{"id":"a"}}});
        let run = |operation, access, index, step| plan(&d, source, operation, access, index, step);
        assert!(run("Add", Access::Read, 0, call("find")).is_ok());
        assert!(run("Add", Access::Read, 0, call("add")).is_err());
        assert!(run("Add", Access::Write, 0, call("find")).is_err());
        assert!(run("Follow", Access::Write, 0, call("add")).is_err());
        assert!(run("Add", Access::Write, 1, call("add")).is_err());
        let mut injected = call("find");
        injected["call"]["url"] = json!("https://other.example");
        assert!(run("Add", Access::Read, 0, injected).is_err());
        let write = run("Add", Access::Write, 0, call("add"))?;
        assert_eq!(
            write.preview()["body"]["query"],
            "mutation Add { add { ok } }"
        );
        Ok(())
    }
}
