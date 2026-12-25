//! `hoot-guestd seed`: stages the host's archive and unpacks it into an
//! empty workspace with a Git baseline. See [`hoot_sandbox_protocol::seed`].
//!
//! The helper runs as the workload account and trusts nothing it is given:
//! it checks every path itself, writes only regular files and relative
//! symbolic links that stay in the tree, never writes below a link or a
//! file, and creates each file with `O_EXCL` and `O_NOFOLLOW`. When anything
//! fails it empties the workspace and removes the staging file, so a failed
//! seed never leaves a partial tree behind.

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use base64::Engine as _;
use hoot_sandbox_protocol::edit::check_path;
use hoot_sandbox_protocol::seed::{
    MAX_SEED_ARCHIVE_BYTES, MAX_SEED_CHUNK_BYTES, MAX_SEED_ENTRIES, MAX_SEED_EXPANDED_BYTES,
    MAX_SEED_FILE_BYTES, SeedOutcome, SeedStep,
};
use sha2::{Digest, Sha256};

/// What tar headers and padding may add to the content limit.
const HEADER_BYTES: u64 = 48 * 1024 * 1024;
/// A directory `mkfs.ext4` leaves in a new file system.
const LOST_FOUND: &str = "lost+found";

fn refused(reason: impl Into<String>) -> SeedOutcome {
    SeedOutcome::Refused {
        reason: reason.into(),
    }
}

/// Runs one step. `staging` is a file outside the workspace.
pub fn run(workspace: &Path, staging: &Path, step_json: &str) -> SeedOutcome {
    let step: SeedStep = match serde_json::from_str(step_json) {
        Ok(step) => step,
        Err(_) => return refused("the seed step is malformed"),
    };
    if let Err(why) = step.validate() {
        return refused(why);
    }
    match step {
        SeedStep::Append { offset, data } => append(staging, offset, &data),
        SeedStep::Finish {
            size,
            sha256,
            commit,
        } => {
            let mut started = false;
            let outcome = finish(workspace, staging, size, &sha256, &commit, &mut started);
            let _ = fs::remove_file(staging);
            // Only a tree this step began to write is removed: a workspace
            // that was not empty is left as it was.
            if started && matches!(outcome, SeedOutcome::Refused { .. }) {
                let _ = clear(workspace);
            }
            outcome
        }
    }
}

fn append(staging: &Path, offset: u64, data: &str) -> SeedOutcome {
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data) else {
        return refused("the chunk is not base64");
    };
    if bytes.is_empty() || bytes.len() > MAX_SEED_CHUNK_BYTES {
        return refused("the chunk is empty or too large");
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(staging);
    let mut file = match file {
        Ok(file) => file,
        Err(error) => return refused(format!("cannot open the staging file: {error}")),
    };
    let size = match file.metadata() {
        Ok(meta) if meta.is_file() => meta.len(),
        _ => return refused("the staging file is not a regular file"),
    };
    if size != offset {
        return refused(format!(
            "the chunk is for offset {offset}, but {size} bytes are staged"
        ));
    }
    let next = offset + bytes.len() as u64;
    if next > MAX_SEED_ARCHIVE_BYTES {
        return refused("the archive is too large");
    }
    if let Err(error) = file.write_all(&bytes).and_then(|()| file.sync_data()) {
        return refused(format!("cannot stage the chunk: {error}"));
    }
    SeedOutcome::Appended { size: next }
}

/// Reads at most `left` bytes, then fails.
struct Bounded<R> {
    inner: R,
    left: u64,
}

impl<R: Read> Read for Bounded<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            return Err(io::Error::other("the archive expands past the limit"));
        }
        let take = buf
            .len()
            .min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let read = self.inner.read(&mut buf[..take])?;
        self.left -= read as u64;
        Ok(read)
    }
}

fn valid(path: &str) -> Result<(), String> {
    check_path(path).map_err(|why| format!("{path}: {why}"))?;
    if path
        .split('/')
        .any(|part| part.eq_ignore_ascii_case(".git"))
    {
        return Err(format!("{path}: a .git path is not allowed"));
    }
    Ok(())
}

/// Whether a relative link target stays in the tree.
fn link_stays(path: &str, target: &str) -> bool {
    if target.is_empty()
        || target.len() > 384
        || target.starts_with('/')
        || target.contains('\\')
        || target.chars().any(char::is_control)
    {
        return false;
    }
    let mut depth = path.split('/').count() - 1;
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            }
            _ => depth += 1,
        }
    }
    true
}

fn finish(
    workspace: &Path,
    staging: &Path,
    size: u64,
    sha256: &str,
    commit: &str,
    started: &mut bool,
) -> SeedOutcome {
    let mut archive = Vec::new();
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(staging);
    match opened.and_then(|file| {
        file.take(MAX_SEED_ARCHIVE_BYTES + 1)
            .read_to_end(&mut archive)
    }) {
        Ok(_) => {}
        Err(error) => return refused(format!("cannot read the staged archive: {error}")),
    }
    if archive.len() as u64 != size {
        return refused(format!(
            "{} bytes are staged, but the host sent {size}",
            archive.len()
        ));
    }
    let digest: String = Sha256::digest(&archive)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if !digest.eq_ignore_ascii_case(sha256) {
        return refused("the staged archive does not match the host's digest");
    }
    match fs::read_dir(workspace) {
        Ok(entries) => {
            for entry in entries {
                match entry {
                    Ok(entry) if entry.file_name() == LOST_FOUND => {}
                    Ok(_) => return refused("the workspace is not empty"),
                    Err(error) => return refused(format!("cannot read the workspace: {error}")),
                }
            }
        }
        Err(error) => return refused(format!("cannot read the workspace: {error}")),
    }
    *started = true;
    let (files, links) = match unpack(workspace, &archive) {
        Ok(counts) => counts,
        Err(why) => return refused(why),
    };
    match baseline(workspace, commit) {
        Ok(baseline) => SeedOutcome::Seeded {
            files,
            links,
            baseline,
        },
        Err(why) => refused(why),
    }
}

fn unpack(workspace: &Path, archive: &[u8]) -> Result<(u64, u64), String> {
    let input = Bounded {
        inner: flate2::read::MultiGzDecoder::new(archive),
        left: MAX_SEED_EXPANDED_BYTES + HEADER_BYTES,
    };
    let mut tar = tar::Archive::new(input);
    let mut seen = BTreeSet::new();
    let mut leaves = BTreeSet::new();
    let (mut files, mut links, mut total) = (0u64, 0u64, 0u64);
    let entries = tar
        .entries()
        .map_err(|error| format!("cannot read the archive: {error}"))?;
    for (index, entry) in entries.enumerate() {
        if index >= MAX_SEED_ENTRIES {
            return Err("the archive has too many entries".into());
        }
        let mut entry = entry.map_err(|error| format!("cannot read the archive: {error}"))?;
        let raw = entry.path_bytes().into_owned();
        let path = String::from_utf8(raw).map_err(|_| "a path is not UTF-8".to_string())?;
        valid(&path)?;
        if !seen.insert(path.clone()) {
            return Err(format!("{path} appears twice"));
        }
        let mut prefix = path.as_str();
        while let Some((parent, _)) = prefix.rsplit_once('/') {
            if leaves.contains(parent) {
                return Err(format!("{path} is below a file or a link"));
            }
            prefix = parent;
        }
        if seen
            .range(format!("{path}/")..)
            .next()
            .is_some_and(|other| other.starts_with(&format!("{path}/")))
        {
            return Err(format!("{path} has paths below it"));
        }
        let target = workspace.join(&path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|error| format!("{path}: {error}"))?;
        }
        let kind = entry.header().entry_type();
        if kind.is_file() {
            let length = entry.size();
            if length > MAX_SEED_FILE_BYTES {
                return Err(format!("{path} is too large"));
            }
            total += length;
            if total > MAX_SEED_EXPANDED_BYTES {
                return Err("the archive expands past the limit".into());
            }
            let mode = entry
                .header()
                .mode()
                .map_err(|error| format!("{path}: {error}"))?;
            let mode = if mode & 0o111 != 0 { 0o755 } else { 0o644 };
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(mode)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&target)
                .map_err(|error| format!("{path}: {error}"))?;
            let copied = io::copy(&mut (&mut entry).take(length), &mut file)
                .map_err(|error| format!("{path}: {error}"))?;
            if copied != length {
                return Err(format!("{path} is truncated"));
            }
            file.set_permissions(fs::Permissions::from_mode(mode))
                .map_err(|error| format!("{path}: {error}"))?;
            files += 1;
        } else if kind.is_symlink() {
            let link = entry
                .link_name_bytes()
                .and_then(|bytes| String::from_utf8(bytes.into_owned()).ok())
                .ok_or_else(|| format!("{path}: the link target is not UTF-8"))?;
            if !link_stays(&path, &link) {
                return Err(format!("{path} links outside the tree"));
            }
            std::os::unix::fs::symlink(&link, &target)
                .map_err(|error| format!("{path}: {error}"))?;
            links += 1;
        } else {
            return Err(format!("{path} is not a file or a link"));
        }
        leaves.insert(path);
    }
    if files + links == 0 {
        return Err("the archive is empty".into());
    }
    Ok((files, links))
}

fn git(workspace: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.fileMode=true",
            "-c",
            "core.symlinks=true",
            "-c",
            "commit.gpgSign=false",
        ])
        .args(args)
        .current_dir(workspace)
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("HOME", workspace)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "Hoot")
        .env("GIT_AUTHOR_EMAIL", "hoot@sandbox.invalid")
        .env("GIT_AUTHOR_DATE", "1970-01-01T00:00:00Z")
        .env("GIT_COMMITTER_NAME", "Hoot")
        .env("GIT_COMMITTER_EMAIL", "hoot@sandbox.invalid")
        .env("GIT_COMMITTER_DATE", "1970-01-01T00:00:00Z")
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run git: {error}"))?;
    if !output.status.success() {
        return Err(format!("git {} failed", args.first().unwrap_or(&"")));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Records every unpacked file, ignored or not, in one baseline commit.
fn baseline(workspace: &Path, commit: &str) -> Result<String, String> {
    git(workspace, &["init", "-q", "--initial-branch=hoot-base"])?;
    git(workspace, &["add", "--all", "--force", "--", "."])?;
    let message = format!("Hoot baseline at {commit}");
    git(
        workspace,
        &[
            "commit",
            "-q",
            "--no-verify",
            "--allow-empty",
            "-m",
            &message,
        ],
    )?;
    git(workspace, &["tag", "hoot-base"])?;
    let head = git(workspace, &["rev-parse", "HEAD"])?;
    if !matches!(head.len(), 40 | 64) || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("git did not record a baseline commit".into());
    }
    Ok(head)
}

/// Removes everything in the workspace except `lost+found`, without
/// following links.
fn clear(workspace: &Path) -> io::Result<()> {
    for entry in fs::read_dir(workspace)? {
        let entry = entry?;
        if entry.file_name() == LOST_FOUND {
            continue;
        }
        let path: PathBuf = entry.path();
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(&path)?;
        } else {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

/// The exit code that goes with an outcome.
pub fn exit_code(outcome: &SeedOutcome) -> u8 {
    match outcome {
        SeedOutcome::Appended { .. } | SeedOutcome::Seeded { .. } => 0,
        SeedOutcome::Refused { .. } => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dirs {
        root: PathBuf,
        workspace: PathBuf,
        staging: PathBuf,
    }

    impl Dirs {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "hoot-seed-{name}-{}-{}",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            let workspace = root.join("workspace");
            fs::create_dir_all(&workspace).unwrap();
            Self {
                staging: root.join("seed.tar.gz"),
                root,
                workspace,
            }
        }

        fn step(&self, step: &SeedStep) -> SeedOutcome {
            run(
                &self.workspace,
                &self.staging,
                &serde_json::to_string(step).unwrap(),
            )
        }

        /// Sends `archive` in chunks and finishes.
        fn seed(&self, archive: &[u8]) -> SeedOutcome {
            let mut offset = 0u64;
            for chunk in archive.chunks(MAX_SEED_CHUNK_BYTES) {
                let data = base64::engine::general_purpose::STANDARD.encode(chunk);
                let outcome = self.step(&SeedStep::Append { offset, data });
                offset += chunk.len() as u64;
                assert_eq!(outcome, SeedOutcome::Appended { size: offset });
            }
            self.step(&SeedStep::Finish {
                size: archive.len() as u64,
                sha256: hex(archive),
                commit: "c0ffee".repeat(6) + "c0ff",
            })
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(&self.workspace)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Dirs {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn hex(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// One raw entry, written without the tar crate's own path checks.
    fn raw(
        out: &mut Vec<u8>,
        name: &str,
        kind: tar::EntryType,
        mode: u32,
        data: &[u8],
        link: &str,
    ) {
        let mut header = tar::Header::new_gnu();
        {
            let gnu = header.as_gnu_mut().unwrap();
            gnu.name[..name.len()].copy_from_slice(name.as_bytes());
            gnu.linkname[..link.len()].copy_from_slice(link.as_bytes());
        }
        header.set_entry_type(kind);
        header.set_mode(mode);
        header.set_size(data.len() as u64);
        header.set_cksum();
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(data);
        out.resize(out.len().div_ceil(512) * 512, 0);
    }

    fn gzip(mut tar: Vec<u8>) -> Vec<u8> {
        tar.extend_from_slice(&[0; 1024]);
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&tar).unwrap();
        encoder.finish().unwrap()
    }

    fn repository() -> Vec<u8> {
        use tar::EntryType::{Regular, Symlink};
        let mut tar = Vec::new();
        raw(&mut tar, ".gitignore", Regular, 0o644, b"*.log\n", "");
        raw(
            &mut tar,
            "bin/run.sh",
            Regular,
            0o755,
            b"#!/bin/sh\necho ok\n",
            "",
        );
        raw(
            &mut tar,
            "build/keep.log",
            Regular,
            0o644,
            b"tracked though ignored\n",
            "",
        );
        raw(
            &mut tar,
            "data/blob.bin",
            Regular,
            0o644,
            b"\x89PNG\0\x01",
            "",
        );
        raw(&mut tar, "src/alias.rs", Symlink, 0o777, b"", "lib.rs");
        raw(
            &mut tar,
            "src/lib.rs",
            Regular,
            0o644,
            b"pub fn add() {}\n",
            "",
        );
        gzip(tar)
    }

    fn git_out(dir: &Path, args: &[&str]) -> String {
        git(dir, args).unwrap()
    }

    #[test]
    fn seeds_an_empty_workspace_with_a_baseline_commit() {
        let dirs = Dirs::new("ok");
        fs::create_dir(dirs.workspace.join(LOST_FOUND)).unwrap();
        let outcome = dirs.seed(&repository());
        let SeedOutcome::Seeded {
            files,
            links,
            baseline,
        } = outcome
        else {
            panic!("{outcome:?}");
        };
        assert_eq!((files, links), (5, 1));
        assert_eq!(baseline.len(), 40);
        assert!(!dirs.staging.exists());
        let ws = &dirs.workspace;
        let mode = |p: &str| {
            fs::symlink_metadata(ws.join(p))
                .unwrap()
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(mode("bin/run.sh"), 0o755);
        assert_eq!(mode("src/lib.rs"), 0o644);
        assert_eq!(
            fs::read_link(ws.join("src/alias.rs")).unwrap(),
            Path::new("lib.rs")
        );
        assert_eq!(
            fs::read(ws.join("data/blob.bin")).unwrap(),
            b"\x89PNG\0\x01"
        );
        // The tracked ignored file is in the baseline, and the tree is clean.
        let tracked = git_out(ws, &["ls-files"]);
        assert!(tracked.lines().any(|l| l == "build/keep.log"), "{tracked}");
        assert_eq!(tracked.lines().count(), 6);
        assert_eq!(git_out(ws, &["status", "--porcelain"]), "");
        assert_eq!(git_out(ws, &["rev-parse", "hoot-base"]), baseline);
        let stages = git_out(ws, &["ls-files", "-s", "bin/run.sh", "src/alias.rs"]);
        assert!(
            stages.contains("100755") && stages.contains("120000"),
            "{stages}"
        );

        // A second seed into the now full workspace is refused and leaves it.
        let again = dirs.seed(&repository());
        assert!(
            matches!(again, SeedOutcome::Refused { ref reason } if reason.contains("not empty"))
        );
        assert!(ws.join("src/lib.rs").exists());
    }

    #[test]
    fn chunks_must_arrive_in_order_and_match_the_host_digest() {
        let dirs = Dirs::new("order");
        let data = base64::engine::general_purpose::STANDARD.encode(b"abc");
        assert_eq!(
            dirs.step(&SeedStep::Append {
                offset: 0,
                data: data.clone()
            }),
            SeedOutcome::Appended { size: 3 }
        );
        assert!(matches!(
            dirs.step(&SeedStep::Append {
                offset: 0,
                data: data.clone()
            }),
            SeedOutcome::Refused { .. }
        ));
        assert!(matches!(
            dirs.step(&SeedStep::Append { offset: 9, data }),
            SeedOutcome::Refused { .. }
        ));
        let finish = dirs.step(&SeedStep::Finish {
            size: 3,
            sha256: "0".repeat(64),
            commit: "a".repeat(40),
        });
        assert!(matches!(finish, SeedOutcome::Refused { ref reason } if reason.contains("digest")));
        assert!(!dirs.staging.exists());
        assert!(dirs.names().is_empty());

        let dirs = Dirs::new("size");
        let archive = repository();
        let data = base64::engine::general_purpose::STANDARD.encode(&archive);
        dirs.step(&SeedStep::Append { offset: 0, data });
        let finish = dirs.step(&SeedStep::Finish {
            size: archive.len() as u64 + 1,
            sha256: hex(&archive),
            commit: "a".repeat(40),
        });
        assert!(matches!(finish, SeedOutcome::Refused { .. }));
        assert!(dirs.names().is_empty());
        assert!(matches!(
            run(&dirs.workspace, &dirs.staging, "{\"step\":\"nope\"}"),
            SeedOutcome::Refused { .. }
        ));
    }

    #[test]
    fn hostile_entries_are_refused_and_the_workspace_is_emptied() {
        use tar::EntryType::{Char, Directory, Link, Regular, Symlink};
        type Case = Vec<(&'static str, tar::EntryType, &'static str)>;
        let cases: Vec<Case> = vec![
            vec![("../escape", Regular, "")],
            vec![("a/../../escape", Regular, "")],
            vec![("/abs", Regular, "")],
            vec![(".git/config", Regular, "")],
            vec![("sub/.GIT/HEAD", Regular, "")],
            vec![("a", Regular, ""), ("a", Regular, "")],
            vec![("a", Regular, ""), ("a/b", Regular, "")],
            vec![("dir", Symlink, "."), ("dir/escape", Regular, "")],
            vec![("l", Symlink, "/etc/passwd")],
            vec![("a/l", Symlink, "../../out")],
            vec![("a", Regular, ""), ("b", Link, "a")],
            vec![("dev", Char, "")],
            vec![("dir/", Directory, "")],
        ];
        for case in cases {
            let dirs = Dirs::new("hostile");
            let mut tar = Vec::new();
            // A good file first, so a refusal has something to clean up.
            raw(&mut tar, "README.md", Regular, 0o644, b"hello\n", "");
            for (name, kind, link) in &case {
                raw(&mut tar, name, *kind, 0o644, b"x", link);
            }
            let outcome = dirs.seed(&gzip(tar));
            assert!(
                matches!(outcome, SeedOutcome::Refused { .. }),
                "{case:?}: {outcome:?}"
            );
            assert!(dirs.names().is_empty(), "{case:?}: {:?}", dirs.names());
            assert!(!dirs.root.join("escape").exists());
        }
    }

    #[test]
    fn link_targets_must_stay_in_the_tree() {
        assert!(link_stays("a/b", "c"));
        assert!(link_stays("a/b", "../c"));
        assert!(!link_stays("a/b", "../../c"));
        assert!(!link_stays("a", "/c"));
        assert!(!link_stays("a", ""));
    }
}
