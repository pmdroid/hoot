//! Verifying a repository sandbox's changes on the host and sealing the
//! patch for delivery.
//!
//! The guest's final workspace comes back as a [`Collected`] listing, which
//! the host treats as untrusted. [`changes`] compares it with the binding's
//! trusted manifest itself, so the model never asks for a diff: it finds
//! added, modified, removed and renamed paths, executable-bit and
//! file-to-link changes, link target changes and binary content. Generated
//! build output is left out by the fixed [`generated`] rule unless the path
//! is tracked in the manifest. Anything the host cannot represent is listed
//! in [`ChangeSet::unsupported`] and makes the result unverifiable; it is
//! never dropped.
//!
//! [`ChangeSet::patch`] exports a host-defined [`Patch`]: one operation per
//! path with the full new content, the old mode and digest as
//! preconditions, and the base commit and manifest digest from the binding.
//! It is never a diff the guest wrote. A patch over the limits for files
//! posted with an answer is refused whole, never truncated.
//!
//! [`verify`] applies the patch in memory to an independent baseline, read
//! from a second download at the pinned commit with [`baseline`], and checks
//! the result against the intended tree. [`Sealed`] keeps the verified
//! patch, the observed checks and who may receive it on the host.
//! [`Ledger::deliver`] refuses an expired, superseded, misaddressed or
//! revoked result, and verifies the patch again from host data alone,
//! because the editing VM is gone by then.
//!
//! A scratch sandbox has no repository and never reaches a provider here:
//! see [`diff_allowed`]. Nothing here is reachable from a Slack turn, and
//! [`super::policy`] still denies repository sandboxes.
use super::{
    policy::Mode,
    seed::{
        self, Binding, Provider,
        tree::{self, Manifest, Node, Tree},
    },
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[cfg(test)]
mod tests;

/// The patch format this host writes and reads.
pub const FORMAT: u32 = 1;
/// Changed paths one patch may carry, as for files posted with an answer.
/// A rename counts once.
pub const MAX_FILES: usize = crate::files::MAX_FILES;
/// Combined bytes of new content (text, binary and link targets) one patch
/// may carry, as for files posted with an answer.
pub const MAX_BYTES: usize = crate::files::MAX_BYTES;
/// The largest stored patch [`Patch::from_json`] reads. JSON escapes and
/// base64 make it larger than its content.
const JSON_BYTES: usize = MAX_BYTES * 6 + 64 * 1024;

/// Top-level directories that hold generated build output.
pub const GENERATED_ROOTS: [&str; 5] = ["target", "node_modules", "dist", "build", ".pytest_cache"];
/// Directories that hold generated build output at any depth.
pub const GENERATED_ANYWHERE: [&str; 1] = ["__pycache__"];

/// Why a change set, patch, verification or delivery was refused. Each
/// reason is a fixed word, safe to log and to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// A scratch sandbox has no repository baseline to compare against.
    Scratch,
    /// A repository sandbox without a host binding.
    BindingRequired,
    /// The workspace holds content the host cannot represent.
    Unsupported,
    NoChanges,
    /// Over [`MAX_FILES`] paths or [`MAX_BYTES`] of content.
    PatchTooLarge,
    /// Malformed, out of order, duplicated or not in canonical form.
    InvalidPatch,
    /// The patch names another base commit or manifest than the binding.
    WrongBase,
    /// The independent baseline lacks paths of the trusted manifest.
    BaselineIncomplete,
    /// The independent baseline has paths the trusted manifest lacks.
    BaselineUnexpected,
    /// The independent baseline differs from the trusted manifest.
    BaselineMismatch,
    /// Downloading or reading the independent baseline failed.
    Baseline(seed::Refusal),
    /// A path to change or remove is not as the patch expects, or a path to
    /// add already exists.
    PreconditionFailed,
    /// The patched baseline is not the intended tree.
    ResultMismatch,
    NotFound,
    Expired,
    /// A newer result was sealed for the same job or thread.
    Superseded,
    WrongRequester,
    WrongScope,
    /// The live authorization recheck at delivery failed.
    Revoked,
}

impl Refusal {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Scratch => "scratch_has_no_repository_changes",
            Self::BindingRequired => "repository_binding_required",
            Self::Unsupported => "workspace_content_unsupported",
            Self::NoChanges => "no_changes",
            Self::PatchTooLarge => "patch_too_large",
            Self::InvalidPatch => "patch_invalid",
            Self::WrongBase => "patch_base_mismatch",
            Self::BaselineIncomplete => "independent_baseline_incomplete",
            Self::BaselineUnexpected => "independent_baseline_unexpected_paths",
            Self::BaselineMismatch => "independent_baseline_mismatch",
            Self::Baseline(refusal) => refusal.reason(),
            Self::PreconditionFailed => "patch_precondition_failed",
            Self::ResultMismatch => "patch_result_mismatch",
            Self::NotFound => "sealed_result_not_found",
            Self::Expired => "sealed_result_expired",
            Self::Superseded => "sealed_result_superseded",
            Self::WrongRequester => "sealed_result_wrong_requester",
            Self::WrongScope => "sealed_result_wrong_scope",
            Self::Revoked => "delivery_access_revoked",
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(self.reason())
    }
}

impl std::error::Error for Refusal {}

/// Whether a session may have its changes computed. A scratch session, or a
/// repository session without a binding, is refused before any provider
/// call.
pub fn diff_allowed(mode: Mode, binding: Option<&Binding>) -> Result<&Binding, Refusal> {
    match (mode, binding) {
        (Mode::Scratch, _) => Err(Refusal::Scratch),
        (Mode::Repository, None) => Err(Refusal::BindingRequired),
        (Mode::Repository, Some(binding)) => Ok(binding),
    }
}

/// Whether `path` is generated build output: below one of
/// [`GENERATED_ROOTS`] at the top, or below a [`GENERATED_ANYWHERE`]
/// directory at any depth. Such a path is left out of a change set unless
/// the baseline manifest tracks it.
pub fn generated(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    let directories = &parts[..parts.len().saturating_sub(1)];
    directories
        .first()
        .is_some_and(|top| GENERATED_ROOTS.contains(top))
        || directories
            .iter()
            .any(|part| GENERATED_ANYWHERE.contains(part))
}

/// One entry of the guest's final workspace, as the guest reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reported {
    File {
        executable: bool,
        content: Vec<u8>,
    },
    Link {
        target: String,
    },
    /// A device, FIFO, socket, a name or link target that is not UTF-8, or
    /// anything else the collector cannot read as a file or a link.
    Other,
}

/// The guest's final workspace, collected by the host from the guest and
/// untrusted. Directories are implied by the paths. The collector leaves
/// out the workspace's own root `.git` directory; any other `.git` path it
/// reports is unsupported.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Collected {
    pub entries: BTreeMap<String, Reported>,
}

impl From<&Tree> for Collected {
    fn from(tree: &Tree) -> Self {
        Self {
            entries: tree
                .nodes
                .iter()
                .map(|(path, node)| {
                    let reported = match node {
                        Node::File {
                            executable,
                            content,
                        } => Reported::File {
                            executable: *executable,
                            content: content.clone(),
                        },
                        Node::Link { target } => Reported::Link {
                            target: target.clone(),
                        },
                    };
                    (path.clone(), reported)
                })
                .collect(),
        }
    }
}

/// Why a reported path cannot be represented in a patch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unrepresentable {
    InvalidPath,
    GitDirectory,
    /// An absolute link, or one that leaves the tree.
    UnsafeLink,
    BelowLink,
    BelowFile,
    /// A [`Reported::Other`] entry.
    Special,
    FileTooLarge,
}

impl Unrepresentable {
    pub fn reason(self) -> &'static str {
        match self {
            Self::InvalidPath => "invalid_path",
            Self::GitDirectory => "git_directory",
            Self::UnsafeLink => "unsafe_link",
            Self::BelowLink => "path_below_link",
            Self::BelowFile => "path_below_file",
            Self::Special => "special_entry",
            Self::FileTooLarge => "file_too_large",
        }
    }
}

/// A reported path that makes the result unverifiable. `path` is the
/// guest's text, untrusted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unsupported {
    pub path: String,
    pub why: Unrepresentable,
}

/// A collected workspace read against the trusted manifest.
struct Normalized {
    tree: Tree,
    unsupported: Vec<Unsupported>,
    excluded: Vec<String>,
}

fn path_problem(path: &str) -> Option<Unrepresentable> {
    if tree::valid_path(path) {
        None
    } else if path.len() <= tree::PATH_BYTES && crate::repositories::valid_path(path) {
        Some(Unrepresentable::GitDirectory)
    } else {
        Some(Unrepresentable::InvalidPath)
    }
}

fn normalize(manifest: &Manifest, collected: &Collected) -> Normalized {
    let mut out = Normalized {
        tree: Tree::default(),
        unsupported: Vec::new(),
        excluded: Vec::new(),
    };
    for (path, reported) in &collected.entries {
        let mut why = path_problem(path);
        if why.is_none() {
            let mut prefix = path.as_str();
            while let Some((parent, _)) = prefix.rsplit_once('/') {
                match collected.entries.get(parent) {
                    Some(Reported::Link { .. }) => why = Some(Unrepresentable::BelowLink),
                    Some(_) => why = Some(Unrepresentable::BelowFile),
                    None => {}
                }
                if why.is_some() {
                    break;
                }
                prefix = parent;
            }
        }
        if why.is_none() && generated(path) && manifest.get(path).is_none() {
            out.excluded.push(path.clone());
            continue;
        }
        let node = match (why, reported) {
            (Some(_), _) => None,
            (None, Reported::File { content, .. }) if content.len() as u64 > tree::FILE_BYTES => {
                why = Some(Unrepresentable::FileTooLarge);
                None
            }
            (
                None,
                Reported::File {
                    executable,
                    content,
                },
            ) => Some(Node::File {
                executable: *executable,
                content: content.clone(),
            }),
            (None, Reported::Link { target }) => {
                if tree::resolve_link(path, target).is_some() {
                    Some(Node::Link {
                        target: target.clone(),
                    })
                } else {
                    why = Some(Unrepresentable::UnsafeLink);
                    None
                }
            }
            (None, Reported::Other) => {
                why = Some(Unrepresentable::Special);
                None
            }
        };
        match (node, why) {
            (Some(node), None) => {
                out.tree.nodes.insert(path.clone(), node);
            }
            (_, why) => out.unsupported.push(Unsupported {
                path: path.clone(),
                why: why.unwrap_or(Unrepresentable::Special),
            }),
        }
    }
    out
}

/// The manifest digest of a collected workspace with generated output left
/// out: what an observed check is bound to. Unsupported content has no
/// digest.
pub fn tree_digest(binding: &Binding, collected: &Collected) -> Result<String, Refusal> {
    let normalized = normalize(&binding.manifest, collected);
    if normalized.unsupported.is_empty() {
        Ok(normalized.tree.manifest().digest())
    } else {
        Err(Refusal::Unsupported)
    }
}

/// The commit and trusted manifest a patch applies to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Base {
    pub commit: String,
    pub manifest_digest: String,
}

/// A path's full new content and mode.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Content {
    /// UTF-8 without a NUL byte.
    Text {
        executable: bool,
        text: String,
    },
    /// Anything else, in standard padded base64.
    Binary {
        executable: bool,
        base64: String,
    },
    Link {
        target: String,
    },
}

impl Content {
    fn of(node: &Node) -> Self {
        match node {
            Node::File {
                executable,
                content,
            } => match std::str::from_utf8(content) {
                Ok(text) if !content.contains(&0) => Self::Text {
                    executable: *executable,
                    text: text.to_owned(),
                },
                _ => Self::Binary {
                    executable: *executable,
                    base64: STANDARD.encode(content),
                },
            },
            Node::Link { target } => Self::Link {
                target: target.clone(),
            },
        }
    }

    /// The node this content describes, if it is in canonical form.
    fn node(&self) -> Result<Node, Refusal> {
        let node = match self {
            Self::Text { executable, text } => Node::File {
                executable: *executable,
                content: text.as_bytes().to_vec(),
            },
            Self::Binary { executable, base64 } => Node::File {
                executable: *executable,
                content: STANDARD.decode(base64).map_err(|_| Refusal::InvalidPatch)?,
            },
            Self::Link { target } => Node::Link {
                target: target.clone(),
            },
        };
        if Self::of(&node) == *self {
            Ok(node)
        } else {
            Err(Refusal::InvalidPatch)
        }
    }

    pub fn mode(&self) -> u32 {
        match self {
            Self::Text {
                executable: true, ..
            }
            | Self::Binary {
                executable: true, ..
            } => tree::MODE_EXECUTABLE,
            Self::Text { .. } | Self::Binary { .. } => tree::MODE_FILE,
            Self::Link { .. } => tree::MODE_LINK,
        }
    }
}

/// One path's change. Old modes and digests are preconditions checked
/// against the clean baseline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Op {
    Add {
        path: String,
        new: Content,
    },
    Modify {
        path: String,
        old_mode: u32,
        old_sha256: String,
        new: Content,
    },
    Remove {
        path: String,
        old_mode: u32,
        old_sha256: String,
    },
    /// `from` moved to `path` with the same content; `mode` may change the
    /// executable bit.
    Rename {
        from: String,
        path: String,
        old_mode: u32,
        sha256: String,
        mode: u32,
    },
}

impl Op {
    /// The path this operation leaves behind, or removes.
    pub fn path(&self) -> &str {
        match self {
            Self::Add { path, .. }
            | Self::Modify { path, .. }
            | Self::Remove { path, .. }
            | Self::Rename { path, .. } => path,
        }
    }

    /// Every path this operation touches.
    pub fn paths(&self) -> Vec<&str> {
        match self {
            Self::Rename { from, path, .. } => vec![from, path],
            other => vec![other.path()],
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Add { .. } => "added",
            Self::Modify { .. } => "modified",
            Self::Remove { .. } => "removed",
            Self::Rename { .. } => "renamed",
        }
    }

    /// The old and new Git mode, when they differ.
    pub fn mode_change(&self) -> Option<(u32, u32)> {
        let (old, new) = match self {
            Self::Modify { old_mode, new, .. } => (*old_mode, new.mode()),
            Self::Rename { old_mode, mode, .. } => (*old_mode, *mode),
            Self::Add { .. } | Self::Remove { .. } => return None,
        };
        (old != new).then_some((old, new))
    }

    /// Whether the new content is binary.
    pub fn binary(&self) -> bool {
        matches!(
            self,
            Self::Add {
                new: Content::Binary { .. },
                ..
            } | Self::Modify {
                new: Content::Binary { .. },
                ..
            }
        )
    }
}

/// A host-defined patch: what [`verify`] applies and [`Sealed`] keeps.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Patch {
    pub format: u32,
    pub base: Base,
    /// Sorted by [`Op::path`]; each path appears once.
    pub ops: Vec<Op>,
}

impl Patch {
    pub fn to_json(&self) -> Result<Vec<u8>, Refusal> {
        serde_json::to_vec(self).map_err(|_| Refusal::InvalidPatch)
    }

    /// Reads a stored patch. It is checked again when it is applied.
    pub fn from_json(data: &[u8]) -> Result<Patch, Refusal> {
        if data.len() > JSON_BYTES {
            return Err(Refusal::PatchTooLarge);
        }
        serde_json::from_slice(data).map_err(|_| Refusal::InvalidPatch)
    }

    /// Hex SHA-256 of the patch's JSON, whose fields and operations have
    /// one fixed order.
    pub fn digest(&self) -> Result<String, Refusal> {
        Ok(tree::sha256(&self.to_json()?))
    }

    /// Checks the format, limits, order and paths, and decodes the new
    /// content of each operation.
    fn decode(&self) -> Result<Vec<Option<Node>>, Refusal> {
        if self.format != FORMAT {
            return Err(Refusal::InvalidPatch);
        }
        if self.ops.len() > MAX_FILES {
            return Err(Refusal::PatchTooLarge);
        }
        if self.ops.is_empty() {
            return Err(Refusal::NoChanges);
        }
        if !self.ops.is_sorted_by(|a, b| a.path() < b.path()) {
            return Err(Refusal::InvalidPatch);
        }
        let mut touched = BTreeSet::new();
        let mut bytes = 0usize;
        let mut nodes = Vec::with_capacity(self.ops.len());
        for op in &self.ops {
            for path in op.paths() {
                if !tree::valid_path(path) || !touched.insert(path) {
                    return Err(Refusal::InvalidPatch);
                }
            }
            let node = match op {
                Op::Add { new, .. } | Op::Modify { new, .. } => Some(new.node()?),
                Op::Remove { .. } | Op::Rename { .. } => None,
            };
            bytes += match &node {
                Some(Node::File { content, .. }) => content.len(),
                Some(Node::Link { target }) => target.len(),
                None => 0,
            };
            if bytes > MAX_BYTES {
                return Err(Refusal::PatchTooLarge);
            }
            nodes.push(node);
        }
        Ok(nodes)
    }
}

/// The host's own comparison of a collected workspace with the trusted
/// manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeSet {
    pub base: Base,
    /// Sorted by [`Op::path`].
    pub ops: Vec<Op>,
    /// Reported paths the host cannot represent. Any makes the result
    /// unverifiable.
    pub unsupported: Vec<Unsupported>,
    /// Untracked generated output left out by [`generated`].
    pub excluded: Vec<String>,
    /// [`tree_digest`] of the collected workspace.
    pub tree_digest: String,
}

/// Computes the changes of `collected` against the binding's trusted
/// manifest. The base always comes from the binding, never from the guest.
pub fn changes(binding: &Binding, collected: &Collected) -> ChangeSet {
    let manifest = &binding.manifest;
    let normalized = normalize(manifest, collected);
    let current = normalized.tree.manifest();
    let mut ops = Vec::new();
    let mut removed = Vec::new();
    for old in &manifest.entries {
        match current.get(&old.path) {
            None => removed.push(old),
            Some(new) if new.mode == old.mode && new.sha256 == old.sha256 => {}
            Some(_) => {
                if let Some(node) = normalized.tree.nodes.get(&old.path) {
                    ops.push(Op::Modify {
                        path: old.path.clone(),
                        old_mode: old.mode,
                        old_sha256: old.sha256.clone(),
                        new: Content::of(node),
                    });
                }
            }
        }
    }
    let mut added: Vec<_> = current
        .entries
        .iter()
        .filter(|entry| manifest.get(&entry.path).is_none())
        .map(Some)
        .collect();
    let link = |mode: u32| mode == tree::MODE_LINK;
    for old in removed {
        // An empty file has no identity to follow.
        let renamed = (old.size > 0)
            .then(|| {
                added.iter_mut().find(|new| {
                    new.is_some_and(|new| {
                        new.sha256 == old.sha256 && link(new.mode) == link(old.mode)
                    })
                })
            })
            .flatten()
            .and_then(Option::take);
        ops.push(match renamed {
            Some(new) => Op::Rename {
                from: old.path.clone(),
                path: new.path.clone(),
                old_mode: old.mode,
                sha256: old.sha256.clone(),
                mode: new.mode,
            },
            None => Op::Remove {
                path: old.path.clone(),
                old_mode: old.mode,
                old_sha256: old.sha256.clone(),
            },
        });
    }
    for new in added.into_iter().flatten() {
        if let Some(node) = normalized.tree.nodes.get(&new.path) {
            ops.push(Op::Add {
                path: new.path.clone(),
                new: Content::of(node),
            });
        }
    }
    ops.sort_by(|a, b| a.path().cmp(b.path()));
    ChangeSet {
        base: Base {
            commit: binding.commit.clone(),
            manifest_digest: binding.manifest_digest.clone(),
        },
        ops,
        unsupported: normalized.unsupported,
        excluded: normalized.excluded,
        tree_digest: current.digest(),
    }
}

impl ChangeSet {
    /// Exports the patch. Refused whole when anything is unsupported, when
    /// nothing changed, or when it is over the limits.
    pub fn patch(&self) -> Result<Patch, Refusal> {
        if !self.unsupported.is_empty() {
            return Err(Refusal::Unsupported);
        }
        let patch = Patch {
            format: FORMAT,
            base: self.base.clone(),
            ops: self.ops.clone(),
        };
        patch.decode()?;
        Ok(patch)
    }
}

/// Compares an independently read baseline with the trusted manifest.
fn match_baseline(independent: &Tree, manifest: &Manifest) -> Result<(), Refusal> {
    let got = independent.manifest();
    if got == *manifest {
        return Ok(());
    }
    if manifest.entries.iter().any(|e| got.get(&e.path).is_none()) {
        Err(Refusal::BaselineIncomplete)
    } else if got.entries.iter().any(|e| manifest.get(&e.path).is_none()) {
        Err(Refusal::BaselineUnexpected)
    } else {
        Err(Refusal::BaselineMismatch)
    }
}

/// Reads the baseline again, independently of the seed and of the guest: a
/// second download of the bound commit through `provider`, read with
/// [`Tree::from_archive`] and compared with the trusted manifest. The
/// archive bytes may differ from the first download; the tree may not.
pub async fn baseline(
    mode: Mode,
    binding: Option<&Binding>,
    provider: &dyn Provider,
) -> Result<Tree, Refusal> {
    let binding = diff_allowed(mode, binding)?;
    let target = &binding.target;
    provider.check(target).await.map_err(Refusal::Baseline)?;
    let archive = provider
        .archive(target, &binding.commit)
        .await
        .map_err(Refusal::Baseline)?;
    if archive.len() > tree::ARCHIVE_BYTES {
        return Err(Refusal::Baseline(seed::Refusal::ArchiveTooLarge));
    }
    provider.check(target).await.map_err(Refusal::Baseline)?;
    let commit = binding.commit.clone();
    let tree = tokio::task::spawn_blocking(move || Tree::from_archive(&archive, &commit))
        .await
        .map_err(|_| Refusal::Baseline(seed::Refusal::Unreadable))?
        .map_err(Refusal::Baseline)?;
    match_baseline(&tree, &binding.manifest)?;
    Ok(tree)
}

/// Checks the patch's base and the independent baseline against the
/// binding, then applies the patch in memory.
fn apply(patch: &Patch, independent: &Tree, binding: &Binding) -> Result<Tree, Refusal> {
    if patch.base.commit != binding.commit
        || patch.base.manifest_digest != binding.manifest_digest
        || binding.manifest.digest() != binding.manifest_digest
    {
        return Err(Refusal::WrongBase);
    }
    match_baseline(independent, &binding.manifest)?;
    let nodes = patch.decode()?;
    let manifest = &binding.manifest;
    let expect = |path: &str, mode: u32, sha256: &str| {
        manifest
            .get(path)
            .filter(|old| old.mode == mode && old.sha256 == sha256)
            .ok_or(Refusal::PreconditionFailed)
    };
    let absent = |path: &str| {
        manifest
            .get(path)
            .is_none()
            .then_some(())
            .ok_or(Refusal::PreconditionFailed)
    };
    let mut result = independent.clone();
    let mut writes = Vec::new();
    for (op, node) in patch.ops.iter().zip(nodes) {
        match (op, node) {
            (Op::Add { path, .. }, Some(node)) => {
                absent(path)?;
                writes.push((path, node));
            }
            (
                Op::Modify {
                    path,
                    old_mode,
                    old_sha256,
                    ..
                },
                Some(node),
            ) => {
                expect(path, *old_mode, old_sha256)?;
                if independent.nodes.get(path) == Some(&node) {
                    return Err(Refusal::InvalidPatch);
                }
                writes.push((path, node));
            }
            (
                Op::Remove {
                    path,
                    old_mode,
                    old_sha256,
                },
                None,
            ) => {
                expect(path, *old_mode, old_sha256)?;
                result.nodes.remove(path);
            }
            (
                Op::Rename {
                    from,
                    path,
                    old_mode,
                    sha256,
                    mode,
                },
                None,
            ) => {
                expect(from, *old_mode, sha256)?;
                absent(path)?;
                let node = match (result.nodes.remove(from), *mode) {
                    (Some(Node::File { content, .. }), tree::MODE_FILE | tree::MODE_EXECUTABLE) => {
                        Node::File {
                            executable: *mode == tree::MODE_EXECUTABLE,
                            content,
                        }
                    }
                    (Some(link @ Node::Link { .. }), tree::MODE_LINK) => link,
                    _ => return Err(Refusal::InvalidPatch),
                };
                writes.push((path, node));
            }
            _ => return Err(Refusal::InvalidPatch),
        }
    }
    for (path, node) in writes {
        result.nodes.insert(path.clone(), node);
    }
    for (path, node) in &result.nodes {
        if let Node::Link { target } = node
            && tree::resolve_link(path, target).is_none()
        {
            return Err(Refusal::InvalidPatch);
        }
        let mut prefix = path.as_str();
        while let Some((parent, _)) = prefix.rsplit_once('/') {
            if result.nodes.contains_key(parent) {
                return Err(Refusal::InvalidPatch);
            }
            prefix = parent;
        }
    }
    Ok(result)
}

/// A patch that applied cleanly to an independent baseline and produced the
/// intended tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verified {
    pub patch: Patch,
    pub patch_digest: String,
    /// Manifest digest of the patched tree.
    pub manifest_digest: String,
    /// Every path the patch touches, sorted.
    pub changed: Vec<String>,
}

/// Verifies `patch` on the host. `independent` must be read separately from
/// the seed, as [`baseline`] does, and match the binding's manifest; the
/// patch's base must be the binding's; every precondition must hold on that
/// clean tree; and the result must equal `intended` with generated output
/// left out.
pub fn verify(
    patch: &Patch,
    independent: &Tree,
    binding: &Binding,
    intended: &Collected,
) -> Result<Verified, Refusal> {
    let result = apply(patch, independent, binding)?;
    let intended = normalize(&binding.manifest, intended);
    if !intended.unsupported.is_empty() {
        return Err(Refusal::Unsupported);
    }
    if result != intended.tree {
        return Err(Refusal::ResultMismatch);
    }
    let mut changed: Vec<String> = patch
        .ops
        .iter()
        .flat_map(Op::paths)
        .map(str::to_owned)
        .collect();
    changed.sort();
    Ok(Verified {
        patch: patch.clone(),
        patch_digest: patch.digest()?,
        manifest_digest: result.manifest().digest(),
        changed,
    })
}

/// How an observed command ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Passed,
    Failed,
    Skipped,
    /// A dependency it needed is not available offline.
    MissingDependency,
}

/// A test or build command the host saw run, bound to the [`tree_digest`]
/// of the workspace it ran on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observed {
    pub command: String,
    pub outcome: Outcome,
    pub tree_digest: String,
}

/// What a sealed result reports for one observed command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Passed,
    Failed,
    Skipped,
    MissingDependency,
    /// It ran on an earlier tree than the final one.
    UnverifiedOnFinalTree,
}

impl Status {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::MissingDependency => "missing_offline_dependency",
            Self::UnverifiedOnFinalTree => "unverified_on_final_tree",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckReport {
    pub command: String,
    pub observed: Outcome,
    pub status: Status,
}

/// Where a result may be delivered: the team, channel and thread root of
/// the request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Scope {
    pub team: String,
    pub channel: String,
    pub root: String,
}

/// A verified patch and what the host observed, kept on the host until
/// delivery. Delivery needs nothing from the guest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sealed {
    pub id: Uuid,
    pub job: Uuid,
    pub requester: String,
    pub scope: Scope,
    pub binding: Binding,
    /// The base commit.
    pub base: String,
    pub changed: Vec<String>,
    /// Observed commands, apart from patch verification.
    pub checks: Vec<CheckReport>,
    pub patch: Patch,
    pub patch_digest: String,
    /// Manifest digest of the patched tree.
    pub result_digest: String,
    pub created: DateTime<Utc>,
    pub expires: DateTime<Utc>,
}

impl Sealed {
    /// Seals a verified patch for `requester` in `scope`. A check counts
    /// only if it ran on the final tree.
    pub fn new(
        verified: Verified,
        binding: &Binding,
        requester: &str,
        scope: Scope,
        observed: &[Observed],
        now: DateTime<Utc>,
        ttl: TimeDelta,
    ) -> Result<Sealed, Refusal> {
        if verified.patch.base.commit != binding.commit
            || verified.patch.base.manifest_digest != binding.manifest_digest
        {
            return Err(Refusal::WrongBase);
        }
        if verified.patch.digest()? != verified.patch_digest {
            return Err(Refusal::InvalidPatch);
        }
        let checks = observed
            .iter()
            .map(|check| CheckReport {
                command: check.command.clone(),
                observed: check.outcome,
                status: if check.tree_digest != verified.manifest_digest {
                    Status::UnverifiedOnFinalTree
                } else {
                    match check.outcome {
                        Outcome::Passed => Status::Passed,
                        Outcome::Failed => Status::Failed,
                        Outcome::Skipped => Status::Skipped,
                        Outcome::MissingDependency => Status::MissingDependency,
                    }
                },
            })
            .collect();
        Ok(Sealed {
            id: Uuid::new_v4(),
            job: binding.job,
            requester: requester.to_owned(),
            scope,
            binding: binding.clone(),
            base: binding.commit.clone(),
            changed: verified.changed,
            checks,
            patch: verified.patch,
            patch_digest: verified.patch_digest,
            result_digest: verified.manifest_digest,
            created: now,
            expires: now + ttl,
        })
    }

    /// The reported checks with `status`.
    pub fn checks_with(&self, status: Status) -> impl Iterator<Item = &CheckReport> {
        self.checks.iter().filter(move |c| c.status == status)
    }

    /// The checks that need no live state.
    pub fn check(&self, now: DateTime<Utc>, requester: &str, scope: &Scope) -> Result<(), Refusal> {
        if requester != self.requester {
            Err(Refusal::WrongRequester)
        } else if *scope != self.scope {
            Err(Refusal::WrongScope)
        } else if now >= self.expires {
            Err(Refusal::Expired)
        } else {
            Ok(())
        }
    }
}

/// The live authorization recheck at delivery: the sandbox policy, the
/// repository grant and the requester's access to the thread. The live
/// implementation comes with Slack delivery; tests use a fake.
#[async_trait::async_trait]
pub trait Authorization: Send + Sync {
    async fn allowed(&self, sealed: &Sealed) -> bool;
}

/// Sealed results on the host, oldest first. A newer result for the same
/// job or thread supersedes an older one. This in-memory ledger stands in
/// for the durable store that comes with delivery.
#[derive(Default)]
pub struct Ledger(std::sync::Mutex<Vec<Sealed>>);

impl Ledger {
    fn all(&self) -> std::sync::MutexGuard<'_, Vec<Sealed>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn seal(&self, sealed: Sealed) -> Uuid {
        let id = sealed.id;
        self.all().push(sealed);
        id
    }

    fn current(&self, id: Uuid) -> Result<Sealed, Refusal> {
        let all = self.all();
        let index = all
            .iter()
            .position(|sealed| sealed.id == id)
            .ok_or(Refusal::NotFound)?;
        let sealed = &all[index];
        if all[index + 1..]
            .iter()
            .any(|newer| newer.job == sealed.job || newer.scope == sealed.scope)
        {
            return Err(Refusal::Superseded);
        }
        Ok(sealed.clone())
    }

    fn discard(&self, id: Uuid) {
        self.all().retain(|sealed| sealed.id != id);
    }

    /// Hands out a sealed result for delivery to `requester` in `scope`.
    /// It rechecks authorization live before and after verifying the patch
    /// again on a fresh baseline from `provider`, using host data alone. An
    /// expired or revoked result is discarded, and nothing of it is
    /// returned.
    pub async fn deliver(
        &self,
        id: Uuid,
        now: DateTime<Utc>,
        requester: &str,
        scope: &Scope,
        authorization: &dyn Authorization,
        provider: &dyn Provider,
    ) -> Result<Sealed, Refusal> {
        let sealed = self.current(id)?;
        if let Err(refusal) = sealed.check(now, requester, scope) {
            if refusal == Refusal::Expired {
                self.discard(id);
            }
            return Err(refusal);
        }
        if !authorization.allowed(&sealed).await {
            self.discard(id);
            return Err(Refusal::Revoked);
        }
        let independent = baseline(Mode::Repository, Some(&sealed.binding), provider).await?;
        let result = apply(&sealed.patch, &independent, &sealed.binding)?;
        if result.manifest().digest() != sealed.result_digest
            || sealed.patch.digest()? != sealed.patch_digest
        {
            return Err(Refusal::ResultMismatch);
        }
        if !authorization.allowed(&sealed).await {
            self.discard(id);
            return Err(Refusal::Revoked);
        }
        self.current(id)
    }
}
