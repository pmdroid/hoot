//! What a sandbox starts with: an empty scratch workspace and no repository.
//!
//! `sandbox_open` takes no repository argument for scratch work. Its run gets
//! a VM on a new, empty disk made for that run alone, mounted at
//! [`WORKSPACE_PATH`]. Nothing is downloaded, no provider is asked and no
//! credential is exchanged: opening reads PostgreSQL through
//! [`policy::open`] and asks the [`Backend`] for a VM, and nothing else.
//!
//! Any argument that names or describes a repository is refused, and so is a
//! malformed one. The refusal is audited as a repository request and never
//! becomes scratch work: the caller has to ask again without a repository.
//! When the repository path ships, it needs its own authorization and its
//! own fresh disk, because a run records one mode when it opens and every
//! start gets a disk nobody has used before.
//!
//! The mode is [`Workspace`] everywhere: in `sandbox_runs.mode`, in what the
//! backend is asked to start and in the tool result. Scratch has no
//! repository, revision or path field, so there is nothing to fill with a
//! placeholder.
//!
//! The [`Backend`] is the VM supervisor's narrow side: start one VM on a
//! fresh disk, and stop it and delete what it owned. [`Sandboxes`] keeps at
//! most one VM per run, so a repeated open in the same run reaches the same
//! workspace and a later run never sees an earlier one's files.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::policy::{self, Mode};
use crate::{App, Job};

/// Where the workspace is mounted in the guest, and where commands start.
pub const WORKSPACE_PATH: &str = "/workspace";

/// What a sandbox works on. Only scratch exists for now.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum Workspace {
    /// An empty, writable workspace on a disk made for one run.
    Scratch {},
}

impl From<Workspace> for Mode {
    fn from(workspace: Workspace) -> Self {
        match workspace {
            Workspace::Scratch {} => Mode::Scratch,
        }
    }
}

/// Fields that describe a repository. On a call without `repository` they
/// are refused, never ignored.
const REPOSITORY_FIELDS: &[&str] = &[
    "branch",
    "clone_url",
    "commit",
    "owner",
    "path",
    "provider",
    "ref",
    "repo",
    "revision",
    "sha",
    "subdirectory",
    "tag",
    "token",
    "url",
];

/// Why `sandbox_open` was refused. Each reason is a fixed word, safe to log
/// and to show the model.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refused {
    /// A well-formed repository. The repository path is not available yet.
    RepositoryUnavailable,
    /// A `repository` argument that is not `owner/name`.
    MalformedRepository,
    /// Repository details on a call without a repository.
    RepositoryMetadata,
    /// An argument `sandbox_open` does not have.
    UnknownArgument,
    /// Arguments that are not an object.
    InvalidArguments,
}

impl Refused {
    pub fn reason(self) -> &'static str {
        match self {
            Self::RepositoryUnavailable => "repository_unavailable",
            Self::MalformedRepository => "malformed_repository",
            Self::RepositoryMetadata => "repository_metadata",
            Self::UnknownArgument => "unknown_argument",
            Self::InvalidArguments => "invalid_arguments",
        }
    }

    /// Whether the call asked for a repository in some form. Those are
    /// authorized and audited as repository requests.
    fn repository(self) -> bool {
        matches!(
            self,
            Self::RepositoryUnavailable | Self::MalformedRepository | Self::RepositoryMetadata
        )
    }
}

/// Reads `sandbox_open` arguments. No arguments, or `{}`, is scratch.
pub fn parse(args: &Value) -> Result<Workspace, Refused> {
    let fields = match args {
        Value::Null => return Ok(Workspace::Scratch {}),
        Value::Object(fields) => fields,
        _ => return Err(Refused::InvalidArguments),
    };
    if let Some(repository) = fields.get("repository") {
        return Err(match repository.as_str() {
            Some(name) if well_formed(name) => Refused::RepositoryUnavailable,
            _ => Refused::MalformedRepository,
        });
    }
    if fields
        .keys()
        .any(|key| REPOSITORY_FIELDS.contains(&key.as_str()))
    {
        return Err(Refused::RepositoryMetadata);
    }
    if !fields.is_empty() {
        return Err(Refused::UnknownArgument);
    }
    Ok(Workspace::Scratch {})
}

/// `owner/name`, each part 1 to 100 of `A-Z a-z 0-9 - _ .`, and neither `.`
/// nor `..`.
fn well_formed(name: &str) -> bool {
    let mut parts = name.split('/');
    let (Some(owner), Some(repo), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    [owner, repo].iter().all(|part| {
        (1..=100).contains(&part.len())
            && *part != "."
            && *part != ".."
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    })
}

/// What the backend is asked to start.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Start {
    pub run: Uuid,
    pub workspace: Workspace,
    /// A new id for the workspace disk. The backend creates a new, empty
    /// disk under it and refuses an id that already exists, so no start
    /// ever reuses a disk.
    pub disk: Uuid,
}

/// The VM supervisor, as far as opening a workspace needs it.
#[async_trait::async_trait]
pub trait Backend: Send + Sync {
    /// Boot a VM for `start` on a new, empty disk with no repository, host
    /// share, credential or network card. Returns the VM's id.
    async fn start(&self, start: &Start) -> anyhow::Result<String>;
    /// Stop the VM and delete its disk and runtime files.
    async fn stop(&self, vm: &str) -> anyhow::Result<()>;
}

/// A run's open sandbox.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Opened {
    pub run: Uuid,
    pub workspace: Workspace,
    pub vm: String,
    pub disk: Uuid,
}

/// What a `sandbox_open` call came to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Outcome {
    Opened(Opened),
    /// Refused by its arguments or by policy, with a fixed reason.
    Refused(&'static str),
    /// Allowed, but no VM could be started. Nothing was kept.
    Failed,
}

impl Outcome {
    /// The tool result. It names the mode and the working directory, and
    /// never a VM id, a disk, a host path or an error's text.
    pub fn to_json(&self) -> Value {
        match self {
            Self::Opened(opened) => json!({
                "status": "opened",
                "workspace": opened.workspace,
                "cwd": WORKSPACE_PATH,
            }),
            Self::Refused(reason) => json!({"status": "refused", "reason": reason}),
            Self::Failed => json!({"status": "failed", "reason": "start_failed"}),
        }
    }
}

/// One run's sandbox. `Closed` stays in a slot a caller may still hold
/// after [`Sandboxes::close`] removed it, so a late open cannot start a VM
/// nobody would stop.
#[derive(Default)]
enum State {
    #[default]
    Empty,
    Open(Opened),
    Closed,
}

type Slot = Arc<tokio::sync::Mutex<State>>;

/// The open sandboxes of this worker, one per run.
#[derive(Default)]
pub struct Sandboxes {
    runs: Mutex<HashMap<Uuid, Slot>>,
}

impl Sandboxes {
    fn slot(&self, run: Uuid) -> Slot {
        self.runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(run)
            .or_default()
            .clone()
    }

    /// The run's open sandbox, if any.
    pub async fn get(&self, run: Uuid) -> Option<Opened> {
        let slot = self
            .runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&run)
            .cloned()?;
        match &*slot.lock().await {
            State::Open(opened) => Some(opened.clone()),
            State::Empty | State::Closed => None,
        }
    }

    /// Handle `sandbox_open` for a claimed run, offered the sandbox under
    /// sandbox revision `offered`. A repeated open in the same run returns
    /// the same workspace once policy allows it again.
    pub async fn open(
        &self,
        app: &App,
        job: &Job,
        args: &Value,
        offered: i64,
        backend: &dyn Backend,
    ) -> Outcome {
        let workspace = match parse(args) {
            Ok(workspace) => workspace,
            Err(refused) if refused.repository() => {
                // Audited as a repository request. A denial for the lease,
                // a pause or the audience says so; otherwise the argument's
                // own reason does.
                let decision = policy::open(app, job, Mode::Repository, offered).await;
                return Outcome::Refused(match decision.reason {
                    "repository_unavailable" => refused.reason(),
                    reason => reason,
                });
            }
            Err(refused) => return Outcome::Refused(refused.reason()),
        };
        let slot = self.slot(job.id);
        let mut state = slot.lock().await;
        if matches!(*state, State::Closed) {
            return Outcome::Refused("closed");
        }
        let decision = policy::open(app, job, workspace.into(), offered).await;
        if !decision.allowed {
            return Outcome::Refused(decision.reason);
        }
        if let State::Open(opened) = &*state {
            return Outcome::Opened(opened.clone());
        }
        let start = Start {
            run: job.id,
            workspace,
            disk: Uuid::new_v4(),
        };
        match backend.start(&start).await {
            Ok(vm) => {
                let opened = Opened {
                    run: job.id,
                    workspace,
                    vm,
                    disk: start.disk,
                };
                *state = State::Open(opened.clone());
                Outcome::Opened(opened)
            }
            Err(error) => {
                tracing::warn!(run = %job.id, error = %error, "sandbox start failed");
                Outcome::Failed
            }
        }
    }

    /// Stop the run's sandbox and delete its disk, when the run completes or
    /// is stopped. Closing a run with no sandbox does nothing.
    pub async fn close(&self, run: Uuid, backend: &dyn Backend) -> anyhow::Result<()> {
        let slot = self
            .runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&run);
        let Some(slot) = slot else { return Ok(()) };
        let state = std::mem::replace(&mut *slot.lock().await, State::Closed);
        match state {
            State::Open(opened) => backend.stop(&opened.vm).await,
            State::Empty | State::Closed => Ok(()),
        }
    }
}

#[cfg(test)]
mod db_tests;
#[cfg(test)]
mod tests;
