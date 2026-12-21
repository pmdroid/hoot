//! External hyperlinks are evidence, never network destinations. This host-only
//! receipt is issued from successful, schema-validated tool results; it does
//! not persist across a paused run and cannot be supplied by a model or plugin.
use super::Notes;
use crate::{Access, App, Grant, Job, tools::Invocation};
use serde_json::Value;
use std::collections::BTreeSet;
use uuid::Uuid;

const MAX_RECEIPTS: usize = 20;

pub(super) struct Receipt {
    run: Uuid,
    lease: Uuid,
    connection: Grant,
    call: Invocation,
    origin: String,
    link: String,
}

impl Receipt {
    fn matches(&self, run: Uuid, lease: Uuid, grants: &[Grant], link: Option<&String>) -> bool {
        self.run == run
            && self.lease == lease
            && grants.contains(&self.connection)
            && link == Some(&self.link)
    }
}

fn public_https(link: &str) -> bool {
    let Ok(url) = url::Url::parse(link) else {
        return false;
    };
    if link.len() > 768
        || !link.bytes().all(|b| b.is_ascii_graphic())
        || link.contains(['<', '>', '|', '&', '\\'])
        || url.scheme() != "https"
        || url.as_str() != link
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return false;
    }
    let Some(url::Host::Domain(domain)) = url.host() else {
        return false;
    };
    let labels: Vec<_> = domain.split('.').collect();
    labels.len() >= 2
        && labels.iter().all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        && !matches!(
            labels.last().copied(),
            Some(
                "local"
                    | "localhost"
                    | "internal"
                    | "localdomain"
                    | "corp"
                    | "lan"
                    | "home"
                    | "private"
                    | "test"
                    | "invalid"
                    | "example"
                    | "onion"
                    | "arpa"
            )
        )
}

fn origin(app: &App, call: &Invocation) -> Option<String> {
    if call.writes {
        return None;
    }
    let declaration = app.tools.registry.get(&call.plugin).ok()?;
    let op = declaration.operations.get(&call.operation)?;
    (op.public_citations && op.access == crate::broker::manifest::Access::Read)
        .then(|| op.origin.clone())
}

fn results(data: &Value) -> impl Iterator<Item = &str> {
    data["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row["citation"].as_str())
        .filter(|link| public_https(link))
}

impl Notes {
    pub(super) fn summary_plugin(
        &mut self,
        app: &App,
        job: &Job,
        call: &Invocation,
        summary: crate::providers::apps::Summary,
    ) -> String {
        self.summary_plugin_projection(app, job, call, summary, false)
    }

    pub(super) fn summary_plugin_projection(
        &mut self,
        app: &App,
        job: &Job,
        call: &Invocation,
        summary: crate::providers::apps::Summary,
        reviewable: bool,
    ) -> String {
        if let Some(origin) = origin(app, call)
            && let Some(connection) = job.pinned_grants().iter().find(|grant| {
                grant.plugin == call.plugin
                    && grant.approved
                    && grant.operation == Access::Read
                    && call.connection.as_deref() == Some(grant.connection.as_str())
            })
            && summary.data.get("clarification").is_none()
            && summary.data["isError"] != true
            && summary.data["is_error"] != true
            && summary.data["operation_failed"] != true
        {
            for link in results(&summary.data).take(MAX_RECEIPTS - self.public_citations.len()) {
                if let Some(id) = self.register(link.to_owned()) {
                    self.public_citations.insert(
                        id,
                        Receipt {
                            run: job.id,
                            lease: job.token,
                            connection: connection.clone(),
                            call: call.clone(),
                            origin: origin.clone(),
                            link: link.to_owned(),
                        },
                    );
                }
            }
        }
        self.summary_projection(summary, reviewable)
    }

    pub(crate) async fn live_public_citations(
        &self,
        app: &App,
        job: &Job,
        text: &str,
    ) -> BTreeSet<String> {
        let mut allowed = BTreeSet::new();
        for (id, receipt) in &self.public_citations {
            if !receipt.matches(job.id, job.token, job.pinned_grants(), self.links.get(id))
                || !text.contains(&format!("[[ref:{id}]]"))
                || !public_https(&receipt.link)
                || origin(app, &receipt.call).as_ref() != Some(&receipt.origin)
            {
                continue;
            }
            // Live workspace rechecks the same run lease, installation epoch,
            // channel audience, and connection/grant. Revalidate this tool too.
            if let Ok(live) = crate::worker::plugin_scope(app, job, &receipt.call).await
                && app.tools.verify_http(&receipt.call, &live, None).ok()
                    == Some(&receipt.connection)
                && crate::channels::network_allowed(
                    app,
                    &job.team_id,
                    job.generation,
                    &job.channel,
                    &receipt.origin,
                )
                .await
                .unwrap_or(false)
            {
                allowed.insert(id.clone());
            }
        }
        allowed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn public_receipts_reject_stale_runs_leases_and_grants() {
        let run = Uuid::from_u128(1);
        let lease = Uuid::from_u128(2);
        let link = "https://www.example.org/docs".to_owned();
        let connection = Grant {
            plugin: "mock".into(),
            connection: "shared".into(),
            operation: Access::Read,
            resource: json!({}),
            capabilities: vec!["lookup".into()],
            revision: 1,
            approved: true,
        };
        let receipt = Receipt {
            run,
            lease,
            connection: connection.clone(),
            call: Invocation {
                version: crate::tools::INVOCATION_VERSION,
                plugin: "mock".into(),
                revision: "1".repeat(64),
                tool: "mock_lookup".into(),
                operation: "lookup".into(),
                connection: Some("shared".into()),
                args: json!({}),
                capabilities: vec!["lookup".into()],
                writes: false,
            },
            origin: "https://www.example.org".into(),
            link: link.clone(),
        };
        let grants = [connection.clone()];
        assert!(receipt.matches(run, lease, &grants, Some(&link)));
        assert!(!receipt.matches(Uuid::from_u128(7), lease, &grants, Some(&link)));
        assert!(!receipt.matches(run, Uuid::from_u128(7), &grants, Some(&link)));
        assert!(!receipt.matches(run, lease, &[], Some(&link)));
        assert!(!receipt.matches(
            run,
            lease,
            &[Grant {
                revision: 2,
                ..connection
            }],
            Some(&link)
        ));
        assert!(!receipt.matches(
            run,
            lease,
            &grants,
            Some(&"https://www.example.org/other".into())
        ));
    }

    #[test]
    fn public_https_evidence_only_comes_from_the_reviewed_results_field() {
        let good = "https://www.example.org/docs";
        let data = json!({
            "citation": good,
            "others": [{"citation":"https://www.example.com/unreviewed"}],
            "results": [
                {"citation":good},
                {"url":"https://www.example.com/raw"},
                {"citation":"https://root:pass@www.example.org/"},
                {"citation":"https://127.0.0.1/"},
                {"citation":"https://[::1]/"},
                {"citation":"https://workstation.internal/"},
                {"citation":"https://workstation.local./"},
                {"citation":"https://www.example.org/?private=token"},
                {"citation":"https://www.example.org/#private"},
                {"citation":"https://www.example.org/|label"},
                {"citation":"https://www.example.org/\n"},
                {"citation":"http://www.example.org/"}
            ]
        });
        assert_eq!(results(&data).collect::<Vec<_>>(), vec![good]);
    }
}
