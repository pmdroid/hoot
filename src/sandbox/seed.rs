//! Seeding an approved repository into a fresh sandbox workspace at a pinned
//! revision, without credentials reaching the guest.
//!
//! [`seed`] is the one seed operation for interactive turns and background
//! jobs. It needs an explicitly named repository and a disk that was never
//! seeded or used before. It resolves the channel's selection and the
//! provider connection into a [`Target`], rechecks that target live before
//! and after every provider call (grant, connection version, channel scope
//! and repository policy revision), pins the upstream commit, downloads the
//! archive through the existing guarded broker, and reads it with
//! [`tree::Tree::from_archive`]. A scratch job never calls it.
//!
//! What comes back is a [`Seeded`]: the [`Binding`] the host keeps, which ties
//! the job to its repository, connection, commit, disk and trusted
//! [`tree::Manifest`], and the normalized tar the guest unpacks. The tar
//! holds paths, modes and contents only: no provider URL, header, token or
//! Hoot secret. A follow-up instruction cannot change the binding's target or
//! add another repository.
//!
//! [`guest::send`] streams that tar into a fresh VM's empty workspace, where
//! `hoot-guestd seed` unpacks it and records a Git baseline commit.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub mod guest;
pub mod guidance;
pub mod tree;

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(super) use tests::seed_fixture;

/// Why a seed or a follow-up was refused. Each reason is a fixed word, safe
/// to log and to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// No repository was named. A scratch job never seeds.
    RepositoryRequired,
    InvalidRepository,
    InvalidRevision,
    /// The channel does not select this repository.
    NotSelected,
    /// No single connected provider serves this repository.
    NoProvider,
    /// The grant, connection, channel scope or repository policy changed.
    AccessChanged,
    /// The provider says the repository is gone or access was revoked.
    Revoked,
    Network,
    RateLimited,
    ProviderUnavailable,
    /// The disk was seeded or used before.
    DiskNotFresh,
    ArchiveTooLarge,
    ExpandedTooLarge,
    TooManyEntries,
    PathTooLong,
    InvalidPath,
    DuplicatePath,
    Traversal,
    UnsafeLink,
    /// A hard link, device, FIFO or other entry Git does not store.
    UnsupportedEntry,
    FileTooLarge,
    /// A `.gitmodules` file or an empty directory left by a submodule.
    Submodules,
    LargeFilePointers,
    /// `.gitattributes` export rules make the archive differ from the commit.
    ArchiveExclusions,
    /// The archive names another commit than the pinned one.
    RevisionMismatch,
    /// Truncated, corrupt or trailing data.
    Unreadable,
    Empty,
    /// A follow-up tried to change the bound repository, provider or
    /// revision.
    TargetLocked,
    /// The guest did not stage, unpack or record the tree as expected.
    GuestSeedFailed,
}

impl Refusal {
    pub fn reason(self) -> &'static str {
        match self {
            Self::RepositoryRequired => "repository_required",
            Self::InvalidRepository => "invalid_repository",
            Self::InvalidRevision => "invalid_revision",
            Self::NotSelected => "repository_not_selected_for_channel",
            Self::NoProvider => "select_a_connected_repository_provider",
            Self::AccessChanged => "repository_access_changed",
            Self::Revoked => "repository_missing_or_access_revoked",
            Self::Network => "destination_restricted",
            Self::RateLimited => "repository_provider_rate_limited",
            Self::ProviderUnavailable => "repository_provider_unavailable",
            Self::DiskNotFresh => "workspace_disk_not_fresh",
            Self::ArchiveTooLarge => "archive_too_large",
            Self::ExpandedTooLarge => "archive_expands_too_large",
            Self::TooManyEntries => "archive_has_too_many_entries",
            Self::PathTooLong => "archive_path_too_long",
            Self::InvalidPath => "archive_path_invalid",
            Self::DuplicatePath => "archive_duplicate_path",
            Self::Traversal => "archive_path_traversal",
            Self::UnsafeLink => "archive_unsafe_link",
            Self::UnsupportedEntry => "archive_unsupported_entry",
            Self::FileTooLarge => "archive_file_too_large",
            Self::Submodules => "submodules_unsupported",
            Self::LargeFilePointers => "large_file_pointers_unsupported",
            Self::ArchiveExclusions => "archive_exclusions_unsupported",
            Self::RevisionMismatch => "archive_revision_mismatch",
            Self::Unreadable => "archive_unreadable",
            Self::Empty => "repository_empty",
            Self::TargetLocked => "repository_target_locked",
            Self::GuestSeedFailed => "guest_seed_failed",
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(self.reason())
    }
}

impl std::error::Error for Refusal {}

/// The repository, connection and policy a seed was authorized under.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub repository: String,
    pub provider: String,
    pub connection: String,
    /// The installation revision and credential digest of the connection.
    pub connection_revision: i64,
    pub connection_digest: String,
    /// The channel's repository policy revision for this repository.
    pub policy_revision: i64,
}

/// Which kind of job asks. Both use the same seed operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JobKind {
    Interactive,
    /// A background child job started from `parent`.
    Background {
        parent: Uuid,
    },
}

/// A disk the host created for one workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DiskId(pub Uuid);

/// What a job asks to seed.
#[derive(Clone, Debug)]
pub struct Request<'a> {
    pub job: Uuid,
    pub kind: JobKind,
    /// The explicitly named repository, `owner/repo`.
    pub repository: Option<&'a str>,
    /// A full commit SHA, or `None` for the provider's current head.
    pub revision: Option<&'a str>,
    /// Which provider to use when more than one is connected.
    pub provider: Option<&'a str>,
    pub disk: DiskId,
}

/// The provider side of a seed. The live implementation goes through the
/// guarded broker in [`crate::repositories`]; tests use a fake.
#[async_trait::async_trait]
pub trait Provider: Send + Sync {
    /// Resolves the channel's selection and the connection for `repository`.
    async fn target(&self, repository: &str, provider: Option<&str>) -> Result<Target, Refusal>;
    /// Rechecks the grant, connection version, channel scope and repository
    /// policy revision of `target` against live state.
    async fn check(&self, target: &Target) -> Result<(), Refusal>;
    /// The provider's current head commit.
    async fn head(&self, target: &Target) -> Result<String, Refusal>;
    /// The gzip tar archive of `commit`, at most [`tree::ARCHIVE_BYTES`].
    async fn archive(&self, target: &Target, commit: &str) -> Result<Vec<u8>, Refusal>;
}

/// Hands out each disk once.
pub trait Disks: Send + Sync {
    /// Claims `disk` for one seed. False if it was claimed or used before.
    fn claim(&self, disk: DiskId) -> bool;
}

/// What the host keeps for a seeded job. It never goes to the guest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub job: Uuid,
    pub kind: JobKind,
    pub disk: DiskId,
    pub target: Target,
    pub commit: String,
    pub archive_sha256: String,
    pub manifest_digest: String,
    pub manifest: tree::Manifest,
    #[serde(default, skip_serializing_if = "guidance::RepoGuidance::is_empty")]
    pub guidance: guidance::RepoGuidance,
}

impl Binding {
    /// Checks a follow-up instruction's target. Naming nothing, or the bound
    /// repository, provider and revision again, keeps the binding; anything
    /// else is refused.
    pub fn follow_up(
        &self,
        repository: Option<&str>,
        provider: Option<&str>,
        revision: Option<&str>,
    ) -> Result<(), Refusal> {
        let same_repository =
            repository.is_none_or(|name| name.eq_ignore_ascii_case(&self.target.repository));
        let same_provider = provider.is_none_or(|id| id == self.target.provider);
        let same_revision = revision.is_none_or(|sha| sha.eq_ignore_ascii_case(&self.commit));
        if same_repository && same_provider && same_revision {
            Ok(())
        } else {
            Err(Refusal::TargetLocked)
        }
    }
}

/// A seeded workspace: the host's binding and trusted tree, and the
/// normalized tar for the guest.
pub struct Seeded {
    pub binding: Binding,
    pub tree: tree::Tree,
    pub guest_tar: Vec<u8>,
}

pub fn valid_revision(revision: &str) -> bool {
    matches!(revision.len(), 40 | 64) && revision.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Seeds `request.repository` at a pinned revision. See the module docs.
pub async fn seed(
    provider: &dyn Provider,
    disks: &dyn Disks,
    request: Request<'_>,
) -> Result<Seeded, Refusal> {
    let repository = request
        .repository
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or(Refusal::RepositoryRequired)?;
    if !crate::repositories::valid_repository(repository) {
        return Err(Refusal::InvalidRepository);
    }
    let pinned = match request.revision {
        Some(revision) if valid_revision(revision) => Some(revision.to_ascii_lowercase()),
        Some(_) => return Err(Refusal::InvalidRevision),
        None => None,
    };
    let target = provider.target(repository, request.provider).await?;
    provider.check(&target).await?;
    let commit = match pinned {
        Some(commit) => commit,
        None => {
            let head = provider.head(&target).await?;
            if !valid_revision(&head) {
                return Err(Refusal::ProviderUnavailable);
            }
            provider.check(&target).await?;
            head.to_ascii_lowercase()
        }
    };
    if !disks.claim(request.disk) {
        return Err(Refusal::DiskNotFresh);
    }
    let archive = provider.archive(&target, &commit).await?;
    if archive.len() > tree::ARCHIVE_BYTES {
        return Err(Refusal::ArchiveTooLarge);
    }
    provider.check(&target).await?;
    let archive_sha256 = tree::sha256(&archive);
    let pinned_commit = commit.clone();
    let tree =
        tokio::task::spawn_blocking(move || tree::Tree::from_archive(&archive, &pinned_commit))
            .await
            .map_err(|_| Refusal::Unreadable)??;
    let guest_tar = tree.to_tar().map_err(|_| Refusal::Unreadable)?;
    let manifest = tree.manifest();
    let guidance = guidance::extract(&tree);
    provider.check(&target).await?;
    Ok(Seeded {
        binding: Binding {
            job: request.job,
            kind: request.kind,
            disk: request.disk,
            target,
            commit,
            archive_sha256,
            manifest_digest: manifest.digest(),
            manifest,
            guidance,
        },
        tree,
        guest_tar,
    })
}

/// Disks claimed in this process. A disk is claimed once, whether its seed
/// succeeds or not, so a failed or incomplete workspace is never reused.
#[derive(Default)]
pub struct ClaimedDisks(std::sync::Mutex<std::collections::HashSet<DiskId>>);

impl Disks for ClaimedDisks {
    fn claim(&self, disk: DiskId) -> bool {
        self.0.lock().is_ok_and(|mut claimed| claimed.insert(disk))
    }
}
