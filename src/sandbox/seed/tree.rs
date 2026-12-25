//! The trusted tree of a repository at one pinned revision, read on the host.
//!
//! [`Tree::from_archive`] reads a provider's gzip tar archive in memory and
//! refuses anything it cannot reproduce faithfully: duplicate or conflicting
//! paths, traversal, links that leave the tree or are walked through, hard
//! links and device files, a `.git` directory, submodules, Git LFS pointers
//! and `.gitattributes` export rules, which make an archive differ from the
//! commit it names. Every refusal is a fixed [`Refusal`], never a partial
//! tree.
//!
//! [`Tree::manifest`] records each path's Git mode, size, link target and
//! SHA-256 outside the editing VM. That manifest, not anything the guest
//! reports, is the baseline later verification compares against.
//! [`Tree::to_tar`] is the only form of the tree that goes to a guest: a
//! normalized tar with fixed owners, times and modes and no extended headers,
//! so nothing from the provider's response other than paths, modes and
//! contents can reach it.
use super::Refusal;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Read as _},
    path::Path,
};

/// The largest compressed archive Hoot downloads.
pub const ARCHIVE_BYTES: usize = 24 * 1024 * 1024;
/// The most file content an archive may expand to.
pub const EXPANDED_BYTES: u64 = 192 * 1024 * 1024;
/// What tar headers, long names and padding may add to that.
const HEADER_BYTES: u64 = 48 * 1024 * 1024;
/// The most entries an archive may hold, directories included.
pub const ENTRIES: usize = 25_000;
/// The longest path, in bytes, below the archive's root directory.
pub const PATH_BYTES: usize = 384;
/// Files above this are kept but marked `large`, because the file tools and
/// the read-only cache skip them.
pub const LARGE_FILE_BYTES: u64 = 128 * 1024;
/// The largest single file.
pub const FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Git's file modes.
pub const MODE_FILE: u32 = 0o100644;
pub const MODE_EXECUTABLE: u32 = 0o100755;
pub const MODE_LINK: u32 = 0o120000;

const LFS_POINTER: &[u8] = b"version https://git-lfs.github.com/spec/v1";

/// One path of a tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    File { executable: bool, content: Vec<u8> },
    Link { target: String },
}

impl Node {
    pub fn mode(&self) -> u32 {
        match self {
            Self::File {
                executable: true, ..
            } => MODE_EXECUTABLE,
            Self::File { .. } => MODE_FILE,
            Self::Link { .. } => MODE_LINK,
        }
    }

    fn bytes(&self) -> &[u8] {
        match self {
            Self::File { content, .. } => content,
            Self::Link { target } => target.as_bytes(),
        }
    }
}

/// A repository's files and links at one revision, keyed by their path
/// below the archive's root. Directories are implied by the paths, as in Git.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tree {
    pub nodes: BTreeMap<String, Node>,
}

/// One path of a [`Manifest`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub path: String,
    /// [`MODE_FILE`], [`MODE_EXECUTABLE`] or [`MODE_LINK`].
    pub mode: u32,
    pub size: u64,
    /// Hex SHA-256 of the content, or of the link target for a link.
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// Not UTF-8 text, or contains a NUL byte.
    pub binary: bool,
    /// Larger than [`LARGE_FILE_BYTES`].
    pub large: bool,
}

/// What the host keeps of a tree: every path's mode, size, link and digest,
/// sorted by path.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub entries: Vec<Entry>,
}

impl Manifest {
    pub fn get(&self, path: &str) -> Option<&Entry> {
        self.entries
            .binary_search_by(|entry| entry.path.as_str().cmp(path))
            .ok()
            .map(|index| &self.entries[index])
    }

    /// Hex SHA-256 over every entry, in path order. Two manifests have the
    /// same digest exactly when they describe the same tree.
    pub fn digest(&self) -> String {
        let mut hash = Sha256::new();
        for entry in &self.entries {
            for part in [
                entry.path.as_bytes(),
                format!("{:o}", entry.mode).as_bytes(),
                entry.sha256.as_bytes(),
            ] {
                hash.update((part.len() as u64).to_be_bytes());
                hash.update(part);
            }
        }
        hex(&hash.finalize())
    }

    /// Whether `tree` is exactly the tree this manifest describes.
    pub fn matches(&self, tree: &Tree) -> bool {
        *self == tree.manifest()
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn sha256(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// A path below the root: the read-only cache's rule and the guest's own
/// path rule (at most 32 components), with no `.git` component, so the workspace's own Git baseline cannot be replaced.
pub fn valid_path(path: &str) -> bool {
    path.len() <= PATH_BYTES
        && crate::repositories::valid_path(path)
        && hoot_sandbox_protocol::edit::check_path(path).is_ok()
        && path
            .split('/')
            .all(|part| !part.eq_ignore_ascii_case(".git"))
}

/// Resolves a relative link target against the link's directory without
/// leaving the tree. `None` for an absolute target or one that climbs out.
pub(crate) fn resolve_link(path: &str, target: &str) -> Option<String> {
    if target.is_empty()
        || target.len() > PATH_BYTES
        || target.starts_with('/')
        || target.contains('\\')
        || target.chars().any(char::is_control)
    {
        return None;
    }
    let mut parts: Vec<&str> = path.split('/').collect();
    parts.pop();
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

/// Reads at most `left` bytes in all, then fails, so an archive that expands
/// past the limit is told apart from a damaged one.
struct Bounded<R> {
    inner: R,
    left: std::rc::Rc<std::cell::Cell<u64>>,
}

impl<R: io::Read> io::Read for Bounded<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.left.get();
        if left == 0 {
            return Err(io::Error::other("archive expands past the limit"));
        }
        let take = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        let read = self.inner.read(&mut buf[..take])?;
        self.left.set(left - read as u64);
        Ok(read)
    }
}

fn global_comment(data: &[u8]) -> Option<String> {
    let mut rest = data;
    while !rest.is_empty() {
        let space = rest.iter().position(|&b| b == b' ')?;
        let length: usize = std::str::from_utf8(&rest[..space]).ok()?.parse().ok()?;
        if length <= space || length > rest.len() {
            return None;
        }
        let record = &rest[space + 1..length];
        let record = record.strip_suffix(b"\n")?;
        if let Some(value) = record.strip_prefix(b"comment=") {
            return std::str::from_utf8(value).ok().map(str::to_owned);
        }
        rest = &rest[length..];
    }
    None
}

fn exclusion_rules(attributes: &[u8]) -> bool {
    String::from_utf8_lossy(attributes).lines().any(|line| {
        let line = line.trim();
        !line.starts_with('#')
            && line
                .split_whitespace()
                .skip(1)
                .any(|attribute| attribute.starts_with("export-"))
    })
}

impl Tree {
    /// Reads a gzip tar archive of `commit`. A pax global comment, as GitHub
    /// writes, must name `commit`.
    pub fn from_archive(data: &[u8], commit: &str) -> Result<Tree, Refusal> {
        if data.len() > ARCHIVE_BYTES {
            return Err(Refusal::ArchiveTooLarge);
        }
        let left = std::rc::Rc::new(std::cell::Cell::new(EXPANDED_BYTES + HEADER_BYTES));
        let input = Bounded {
            inner: flate2::read::MultiGzDecoder::new(data),
            left: left.clone(),
        };
        let mut archive = tar::Archive::new(input);
        let mut nodes = BTreeMap::new();
        let mut directories = BTreeSet::new();
        let mut root: Option<String> = None;
        let mut total = 0u64;
        // Trailing bytes after the gzip stream read as a damaged second
        // member, so they are refused here too.
        let unreadable = |_: io::Error| {
            if left.get() == 0 {
                Refusal::ExpandedTooLarge
            } else {
                Refusal::Unreadable
            }
        };
        for (index, entry) in archive.entries().map_err(unreadable)?.enumerate() {
            if index >= ENTRIES {
                return Err(Refusal::TooManyEntries);
            }
            let mut entry = entry.map_err(unreadable)?;
            let kind = entry.header().entry_type();
            if kind.is_pax_global_extensions() {
                let mut data = Vec::new();
                (&mut entry)
                    .take(64 * 1024)
                    .read_to_end(&mut data)
                    .map_err(unreadable)?;
                if let Some(comment) = global_comment(&data)
                    && comment != commit
                {
                    return Err(Refusal::RevisionMismatch);
                }
                continue;
            }
            let raw = entry.path_bytes();
            let full = std::str::from_utf8(&raw).map_err(|_| Refusal::InvalidPath)?;
            let full = full.trim_end_matches('/');
            let (top, path) = match full.split_once('/') {
                Some((top, path)) => (top, Some(path)),
                None => (full, None),
            };
            if !crate::repositories::valid_path(top) {
                return Err(Refusal::InvalidPath);
            }
            match &root {
                Some(root) if root != top => return Err(Refusal::InvalidPath),
                Some(_) => {}
                None => root = Some(top.to_owned()),
            }
            let Some(path) = path.map(str::to_owned) else {
                if kind.is_dir() {
                    continue;
                }
                return Err(Refusal::InvalidPath);
            };
            if path.split('/').any(|part| part == "..") {
                return Err(Refusal::Traversal);
            }
            if path.len() > PATH_BYTES {
                return Err(Refusal::PathTooLong);
            }
            if !valid_path(&path) {
                return Err(Refusal::InvalidPath);
            }
            if nodes.contains_key(&path) || directories.contains(&path) {
                return Err(Refusal::DuplicatePath);
            }
            if kind.is_dir() {
                directories.insert(path);
                continue;
            }
            let node = if kind.is_file() {
                let size = entry.size();
                if size > FILE_BYTES {
                    return Err(Refusal::FileTooLarge);
                }
                total += size;
                if total > EXPANDED_BYTES {
                    return Err(Refusal::ExpandedTooLarge);
                }
                let mut content = Vec::with_capacity(size as usize);
                (&mut entry)
                    .take(size)
                    .read_to_end(&mut content)
                    .map_err(unreadable)?;
                if content.len() as u64 != size {
                    return Err(Refusal::Unreadable);
                }
                let mode = entry.header().mode().map_err(unreadable)?;
                Node::File {
                    executable: mode & 0o111 != 0,
                    content,
                }
            } else if kind.is_symlink() {
                let target = entry
                    .link_name_bytes()
                    .ok_or(Refusal::UnsafeLink)
                    .and_then(|bytes| {
                        String::from_utf8(bytes.into_owned()).map_err(|_| Refusal::UnsafeLink)
                    })?;
                resolve_link(&path, &target).ok_or(Refusal::UnsafeLink)?;
                Node::Link { target }
            } else {
                return Err(Refusal::UnsupportedEntry);
            };
            nodes.insert(path, node);
        }
        let mut input = archive.into_inner();
        io::copy(&mut input, &mut io::sink()).map_err(unreadable)?;
        let tree = Tree { nodes };
        tree.check_shape(&directories)?;
        Ok(tree)
    }

    /// Refusals that need the whole tree: a path below a file or a link, an
    /// empty directory (a submodule in a Git archive), and content that makes
    /// the archive differ from its commit.
    fn check_shape(&self, directories: &BTreeSet<String>) -> Result<(), Refusal> {
        if self.nodes.is_empty() {
            return Err(Refusal::Empty);
        }
        for path in self.nodes.keys() {
            let mut prefix = path.as_str();
            while let Some((parent, _)) = prefix.rsplit_once('/') {
                match self.nodes.get(parent) {
                    Some(Node::Link { .. }) => return Err(Refusal::UnsafeLink),
                    Some(Node::File { .. }) => return Err(Refusal::DuplicatePath),
                    None => {}
                }
                prefix = parent;
            }
        }
        for directory in directories {
            let below = format!("{directory}/");
            if self.nodes.contains_key(directory) {
                return Err(Refusal::DuplicatePath);
            }
            if !self
                .nodes
                .range(below.clone()..)
                .next()
                .is_some_and(|(path, _)| path.starts_with(&below))
            {
                return Err(Refusal::Submodules);
            }
        }
        for (path, node) in &self.nodes {
            let name = path.rsplit('/').next().unwrap_or(path);
            if let Node::File { content, .. } = node {
                if name == ".gitmodules" {
                    return Err(Refusal::Submodules);
                }
                if content.starts_with(LFS_POINTER) {
                    return Err(Refusal::LargeFilePointers);
                }
                if name == ".gitattributes" && exclusion_rules(content) {
                    return Err(Refusal::ArchiveExclusions);
                }
            }
        }
        Ok(())
    }

    pub fn manifest(&self) -> Manifest {
        Manifest {
            entries: self
                .nodes
                .iter()
                .map(|(path, node)| {
                    let bytes = node.bytes();
                    let binary = matches!(node, Node::File { content, .. }
                        if content.contains(&0) || std::str::from_utf8(content).is_err());
                    Entry {
                        path: path.clone(),
                        mode: node.mode(),
                        size: bytes.len() as u64,
                        sha256: sha256(bytes),
                        link: match node {
                            Node::Link { target } => Some(target.clone()),
                            Node::File { .. } => None,
                        },
                        binary,
                        large: bytes.len() as u64 > LARGE_FILE_BYTES,
                    }
                })
                .collect(),
        }
    }

    /// The normalized, uncompressed tar the guest unpacks: paths in order,
    /// owner 0, time 0, mode 0644 or 0755, links 0777, and no extended
    /// headers other than GNU long names.
    pub fn to_tar(&self) -> io::Result<Vec<u8>> {
        let mut builder = tar::Builder::new(Vec::new());
        builder.mode(tar::HeaderMode::Deterministic);
        for (path, node) in &self.nodes {
            let mut header = tar::Header::new_gnu();
            header.set_uid(0);
            header.set_gid(0);
            header.set_mtime(0);
            match node {
                Node::File {
                    executable,
                    content,
                } => {
                    header.set_entry_type(tar::EntryType::Regular);
                    header.set_mode(if *executable { 0o755 } else { 0o644 });
                    header.set_size(content.len() as u64);
                    builder.append_data(&mut header, path, content.as_slice())?;
                }
                Node::Link { target } => {
                    header.set_entry_type(tar::EntryType::Symlink);
                    header.set_mode(0o777);
                    header.set_size(0);
                    builder.append_link(&mut header, path, target)?;
                }
            }
        }
        builder.into_inner()
    }

    /// Reads a normalized tar from [`Tree::to_tar`] back, with the same
    /// checks as [`Tree::from_archive`] apart from the root directory.
    pub fn from_tar(data: &[u8]) -> Result<Tree, Refusal> {
        let mut archive = tar::Archive::new(data);
        let mut nodes = BTreeMap::new();
        for (index, entry) in archive
            .entries()
            .map_err(|_| Refusal::Unreadable)?
            .enumerate()
        {
            if index >= ENTRIES {
                return Err(Refusal::TooManyEntries);
            }
            let mut entry = entry.map_err(|_| Refusal::Unreadable)?;
            let path = std::str::from_utf8(&entry.path_bytes())
                .map_err(|_| Refusal::InvalidPath)?
                .to_owned();
            if !valid_path(&path) {
                return Err(Refusal::InvalidPath);
            }
            let kind = entry.header().entry_type();
            let node = if kind.is_file() {
                let mode = entry.header().mode().map_err(|_| Refusal::Unreadable)?;
                let mut content = Vec::new();
                (&mut entry)
                    .take(FILE_BYTES + 1)
                    .read_to_end(&mut content)
                    .map_err(|_| Refusal::Unreadable)?;
                Node::File {
                    executable: mode & 0o111 != 0,
                    content,
                }
            } else if kind.is_symlink() {
                let target = entry
                    .link_name_bytes()
                    .and_then(|bytes| String::from_utf8(bytes.into_owned()).ok())
                    .ok_or(Refusal::UnsafeLink)?;
                resolve_link(&path, &target).ok_or(Refusal::UnsafeLink)?;
                Node::Link { target }
            } else {
                return Err(Refusal::UnsupportedEntry);
            };
            if nodes.insert(path, node).is_some() {
                return Err(Refusal::DuplicatePath);
            }
        }
        let tree = Tree { nodes };
        tree.check_shape(&BTreeSet::new())?;
        Ok(tree)
    }

    /// Writes the tree into `dir`, which must not exist yet. On any failure
    /// the directory is removed, so no partial tree is left behind. For host
    /// checks of a clean tree only: a guest-written disk is never mounted on
    /// the host.
    pub fn extract_into(&self, dir: &Path) -> io::Result<()> {
        std::fs::create_dir(dir)?;
        let result = self.write_nodes(dir);
        if result.is_err() {
            let _ = std::fs::remove_dir_all(dir);
        }
        result
    }

    fn write_nodes(&self, dir: &Path) -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        for (path, node) in &self.nodes {
            let target = dir.join(path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            match node {
                Node::File {
                    executable,
                    content,
                } => {
                    std::fs::write(&target, content)?;
                    let mode = if *executable { 0o755 } else { 0o644 };
                    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(mode))?;
                }
                Node::Link { target: link } => std::os::unix::fs::symlink(link, &target)?,
            }
        }
        Ok(())
    }

    /// Reads a directory written by [`Tree::extract_into`] back. Never
    /// follows links.
    pub fn read_dir(dir: &Path) -> io::Result<Tree> {
        use std::os::unix::fs::PermissionsExt;
        let mut nodes = BTreeMap::new();
        let mut pending = vec![(dir.to_path_buf(), String::new())];
        while let Some((at, prefix)) = pending.pop() {
            for item in std::fs::read_dir(&at)? {
                let item = item?;
                let name = item
                    .file_name()
                    .into_string()
                    .map_err(|_| io::Error::other("non-UTF-8 name"))?;
                let path = if prefix.is_empty() {
                    name
                } else {
                    format!("{prefix}/{name}")
                };
                let meta = std::fs::symlink_metadata(item.path())?;
                if meta.file_type().is_symlink() {
                    let target = std::fs::read_link(item.path())?
                        .into_os_string()
                        .into_string()
                        .map_err(|_| io::Error::other("non-UTF-8 link"))?;
                    nodes.insert(path, Node::Link { target });
                } else if meta.is_dir() {
                    pending.push((item.path(), path));
                } else if meta.is_file() {
                    nodes.insert(
                        path,
                        Node::File {
                            executable: meta.permissions().mode() & 0o111 != 0,
                            content: std::fs::read(item.path())?,
                        },
                    );
                } else {
                    return Err(io::Error::other("unsupported file type"));
                }
            }
        }
        Ok(Tree { nodes })
    }
}
