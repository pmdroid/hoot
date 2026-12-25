//! What a sandbox starts with: an empty scratch workspace and no repository.
//!
//! `sandbox_open` takes no repository argument for scratch work. Its run gets
//! a VM on a new, empty disk made for that run alone, mounted at
//! [`WORKSPACE_PATH`]. Nothing is downloaded, no provider is asked and no
//! credential is exchanged: opening reads PostgreSQL through the sandbox
//! policy and asks the VM supervisor for a VM, and nothing else.
//!
//! Any argument that names or describes a repository is refused, and so is a
//! malformed one. The refusal is audited as a repository request and never
//! becomes scratch work: the caller has to ask again without a repository.
//! When the repository path ships, it needs its own authorization and its
//! own fresh disk, because a run records one mode when it opens and every
//! VM gets a new ID and a disk nobody has used before.
//!
//! The mode is [`Workspace`] in the tool result and [`Mode::Scratch`] in
//! `sandbox_runs`, `sandbox_vms` and what the supervisor is asked to start.
//! Scratch has no repository, revision or path field, so there is nothing to
//! fill with a placeholder.
//!
//! The VM itself is a [`lease::Session`]: it holds the run's lease, the one
//! writer per thread and the stop conditions. [`Sandboxes`] keeps at most one
//! session per run, so a repeated open in the same run reaches the same
//! workspace and a later run never sees an earlier one's files.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use tokio::sync::OwnedMappedMutexGuard;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::lease::{self, Binding, Ended, Invalid, Session, Supervisor, Timing};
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

/// What a `sandbox_open` call came to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    Opened(Workspace),
    /// Refused by its arguments, by policy, by the thread's other VM or
    /// because no VM could be started, with a fixed reason. Nothing is kept.
    Refused(&'static str),
}

impl Outcome {
    /// The tool result. It names the mode and the working directory, and
    /// never a VM ID, a disk, a host path or an error's text.
    pub fn to_json(&self) -> Value {
        match self {
            Self::Opened(workspace) => json!({
                "status": "opened",
                "workspace": workspace,
                "cwd": WORKSPACE_PATH,
            }),
            Self::Refused(reason) => json!({"status": "refused", "reason": reason}),
        }
    }
}

/// A fixed word for why a VM was not opened.
fn refused(refused: lease::Refused) -> &'static str {
    match refused {
        lease::Refused::Invalid(Invalid::Repository | Invalid::RepositoryOnScratch) => {
            "repository_unavailable"
        }
        lease::Refused::Invalid(Invalid::Stage) => "stage",
        lease::Refused::Invalid(Invalid::Unattended) => "unattended",
        lease::Refused::Invalid(Invalid::Identity) => "identity",
        lease::Refused::Denied(reason) => reason,
        lease::Refused::Busy => "busy",
        lease::Refused::Boot => "start_failed",
    }
}

/// A fixed word for why an open VM stopped.
fn ended(ended: Ended) -> &'static str {
    match ended {
        Ended::Closed => "closed",
        Ended::Cancelled => "cancelled",
        Ended::Deadline => "deadline",
        Ended::Denied(reason) => reason,
    }
}

/// One run's sandbox. `Closed` stays in a slot a caller may still hold
/// after [`Sandboxes::close`] removed it, so a late open cannot start a VM
/// nobody would stop.
enum State<S: Supervisor> {
    Empty,
    Open(Workspace, Box<Session<S>>),
    Closed,
}

type Slot<S> = Arc<tokio::sync::Mutex<State<S>>>;

/// A run's open session, held for one operation at a time.
pub struct Held<S: Supervisor>(OwnedMappedMutexGuard<State<S>, Session<S>>);

impl<S: Supervisor> std::ops::Deref for Held<S> {
    type Target = Session<S>;
    fn deref(&self) -> &Session<S> {
        &self.0
    }
}

impl<S: Supervisor> std::ops::DerefMut for Held<S> {
    fn deref_mut(&mut self) -> &mut Session<S> {
        &mut self.0
    }
}

/// The open sandboxes of this worker, one per run.
pub struct Sandboxes<S: Supervisor> {
    supervisor: Arc<S>,
    timing: Timing,
    runs: Mutex<HashMap<Uuid, Slot<S>>>,
}

impl<S: Supervisor> Sandboxes<S> {
    pub fn new(supervisor: Arc<S>, timing: Timing) -> Self {
        Self {
            supervisor,
            timing,
            runs: Mutex::default(),
        }
    }

    fn slot(&self, run: Uuid) -> Slot<S> {
        self.runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(run)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(State::Empty)))
            .clone()
    }

    /// The run's open session, for its commands and edits. Held until it
    /// drops, so operations in one run take turns.
    pub async fn session(&self, run: Uuid) -> Option<Held<S>> {
        let slot = self
            .runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&run)
            .cloned()?;
        tokio::sync::OwnedMutexGuard::try_map(slot.lock_owned().await, |state| match state {
            State::Open(_, session) => Some(&mut **session),
            State::Empty | State::Closed => None,
        })
        .ok()
        .map(Held)
    }

    /// Handle `sandbox_open` for a claimed run, offered the sandbox under
    /// sandbox revision `offered`. A repeated open in the same run rechecks
    /// the lease and the policy and returns the same workspace.
    pub async fn open(&self, app: &App, job: &Job, args: &Value, offered: i64) -> Outcome {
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
        match &mut *state {
            State::Closed => return Outcome::Refused("closed"),
            State::Open(open, session) => {
                return match session.check().await {
                    Ok(()) => Outcome::Opened(*open),
                    Err(stopped) => Outcome::Refused(ended(stopped)),
                };
            }
            State::Empty => {}
        }
        let binding = match Binding::new(job, self.supervisor.host(), workspace.into(), None) {
            Ok(binding) => binding,
            Err(invalid) => return Outcome::Refused(refused(lease::Refused::Invalid(invalid))),
        };
        match Session::open(app, self.supervisor.clone(), binding, offered, self.timing).await {
            Ok(session) => {
                *state = State::Open(workspace, Box::new(session));
                Outcome::Opened(workspace)
            }
            Err(why) => Outcome::Refused(refused(why)),
        }
    }

    /// Stop the run's VM and delete its disk, when the run completes or is
    /// stopped. `true` once the stop is proven, also when there was no VM.
    /// `false` when the VM had already stopped for another reason, which its
    /// session recorded then.
    pub async fn close(&self, run: Uuid) -> bool {
        let slot = self
            .runs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&run);
        let Some(slot) = slot else { return true };
        let state = std::mem::replace(&mut *slot.lock().await, State::Closed);
        match state {
            State::Open(_, session) => session.close().await,
            State::Empty | State::Closed => true,
        }
    }
}

#[cfg(test)]
mod db_tests;
#[cfg(test)]
mod tests;
