//! Live repository collection. A digest listing fits the guest's command
//! stream even when the source tree does not. Fetch changed files only,
//! checking each against that listing. The independent provider baseline
//! supplies unchanged bytes. No command, hook or Git diff from the checkout
//! runs on the host.
use std::collections::BTreeMap;
use std::io::Read;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{TimeDelta, Utc};
use hoot_sandbox_protocol::{CommandSpec, OperationId};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::files::{FS_TIMEOUT, HelperRun};
use super::lease;
use super::ops::{Gate, Guest, MAX_RETAINED_OUTPUT, Session, timeout_ms};
use super::policy::{self, Action, Decision, Mode};
use super::seed::{
    self,
    tree::{self, Node, Tree},
};
use super::verify::{self, Collected, Refusal, Reported, Sealed};

pub struct Repository {
    pub(super) app: crate::App,
    pub(super) owner: lease::Binding,
    pub(super) provider: Arc<dyn seed::Provider>,
    pub(super) binding: Arc<seed::Binding>,
}

#[async_trait]
impl Gate for Repository {
    async fn allow(&self, action: Action) -> Decision {
        policy::check_for(&self.app, self.owner.lessee, &self.owner.request(action, 0)).await
    }
}

impl Repository {
    pub(super) async fn check(&self) -> Result<(), seed::Refusal> {
        self.provider.check(&self.binding.target).await
    }

    pub(super) async fn seal<G: Guest>(
        &self,
        session: &Session<G>,
    ) -> Result<Sealed, &'static str> {
        if !self.allow(Action::Read).await.allowed {
            return Err(Refusal::Revoked.reason());
        }
        let binding = &self.binding;
        let independent = verify::baseline(Mode::Repository, Some(binding), self.provider.as_ref())
            .await
            .map_err(Refusal::reason)?;
        let verified = collect(session, self, binding, &independent)
            .await
            .map_err(Refusal::reason)?;
        if self.check().await.is_err() || !self.allow(Action::Read).await.allowed {
            return Err(Refusal::Revoked.reason());
        }
        let scope = verify::Scope {
            team: self.owner.team_id.clone(),
            channel: self.owner.channel.clone(),
            root: self.owner.root.clone(),
        };
        // Never attest a test result without observing the exact final tree.
        Sealed::new(
            verified,
            binding,
            &self.owner.actor,
            scope,
            &[],
            Utc::now(),
            TimeDelta::minutes(30),
        )
        .map_err(Refusal::reason)
    }
}

async fn helper<G: Guest>(
    session: &Session<G>,
    gate: &dyn Gate,
    request: Value,
    max_bytes: u32,
) -> Result<Vec<u8>, Refusal> {
    let limits = session.guest().limits();
    let command = CommandSpec {
        argv: vec![
            "/usr/bin/python3".into(),
            "-I".into(),
            "-S".into(),
            "-c".into(),
            include_str!("repository.py").into(),
            request.to_string(),
        ],
        cwd: None,
        env: vec![],
        timeout_ms: timeout_ms(None, FS_TIMEOUT, FS_TIMEOUT, &limits),
        output_limit: max_bytes.min(limits.max_output_limit),
    };
    let op = OperationId::new(format!("collect-{}", Uuid::new_v4().simple()))
        .map_err(|_| Refusal::Unsupported)?;
    match session.run_helper(gate, &op, command).await {
        HelperRun::Done {
            code: 0, stdout, ..
        } => Ok(stdout),
        HelperRun::Refused(_) => Err(Refusal::Revoked),
        _ => Err(Refusal::Unsupported),
    }
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(untagged, deny_unknown_fields)]
enum Entry {
    File { file: String, executable: bool },
    Link { link: String },
}

type Index = BTreeMap<String, Entry>;

fn decode(bytes: &[u8]) -> Result<Index, Refusal> {
    const MAX_INDEX: u64 = 24 << 20;
    let mut data = Vec::new();
    flate2::read::ZlibDecoder::new(bytes)
        .take(MAX_INDEX + 1)
        .read_to_end(&mut data)
        .map_err(|_| Refusal::Unsupported)?;
    if data.len() as u64 > MAX_INDEX {
        return Err(Refusal::Unsupported);
    }
    let entries: Vec<(String, Entry)> =
        serde_json::from_slice(&data).map_err(|_| Refusal::Unsupported)?;
    if entries.len() > tree::ENTRIES {
        return Err(Refusal::Unsupported);
    }
    let mut index = Index::new();
    for (path, entry) in entries {
        if !tree::valid_path(&path) || index.insert(path, entry).is_some() {
            return Err(Refusal::Unsupported);
        }
    }
    Ok(index)
}

pub(super) async fn collect<G: Guest>(
    session: &Session<G>,
    gate: &dyn Gate,
    binding: &seed::Binding,
    baseline: &Tree,
) -> Result<verify::Verified, Refusal> {
    let skip: Vec<_> = verify::GENERATED_ROOTS
        .iter()
        .filter(|dir| {
            let prefix = format!("{dir}/");
            !binding
                .manifest
                .entries
                .iter()
                .any(|e| e.path.starts_with(&prefix))
        })
        .collect();
    let request = json!({"skip": skip});
    let index = decode(&helper(session, gate, request.clone(), MAX_RETAINED_OUTPUT).await?)?;
    let mut intended = Collected::default();
    let mut reads = 0;
    let mut remaining = verify::MAX_BYTES;
    for (path, entry) in &index {
        let old = binding.manifest.get(path);
        if old.is_none() && verify::generated(path) {
            continue;
        }
        let reported = match entry {
            Entry::Link { link } => Reported::Link {
                target: link.clone(),
            },
            Entry::File { file, executable } => {
                let data = match baseline.nodes.get(path) {
                    Some(Node::File { content, .. }) if old.is_some_and(|e| &e.sha256 == file) => {
                        content.clone()
                    }
                    _ => {
                        reads += 1;
                        if reads > verify::MAX_FILES {
                            return Err(Refusal::PatchTooLarge);
                        }
                        let content = helper(
                            session,
                            gate,
                            json!({"path":path,"limit":remaining}),
                            remaining.max(1) as u32,
                        )
                        .await?;
                        if content.len() > remaining || tree::sha256(&content) != *file {
                            return Err(Refusal::ResultMismatch);
                        }
                        remaining -= content.len();
                        content
                    }
                };
                Reported::File {
                    executable: *executable,
                    content: data,
                }
            }
        };
        intended.entries.insert(path.clone(), reported);
    }
    let patch = verify::changes(binding, &intended).patch()?;
    if index != decode(&helper(session, gate, request, MAX_RETAINED_OUTPUT).await?)? {
        return Err(Refusal::ResultMismatch);
    }
    verify::verify(&patch, baseline, binding, &intended)
}
