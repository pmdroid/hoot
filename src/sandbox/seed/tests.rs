use super::tree::{self, Node, Tree};
use super::*;
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

const TOKEN: &str = "ghs_fixtureSecretToken1234567890";
const ARCHIVE_URL: &str =
    "https://archives.example/download?token=ghs_fixtureSecretToken1234567890";

fn commit() -> String {
    "c0ffee".repeat(6) + "c0ff"
}

/// One raw tar entry, written without the tar crate's own path checks so
/// tests can build hostile archives.
struct Raw<'a> {
    name: &'a [u8],
    kind: tar::EntryType,
    mode: u32,
    data: &'a [u8],
    link: &'a [u8],
}

fn file<'a>(name: &'a str, data: &'a [u8]) -> Raw<'a> {
    Raw {
        name: name.as_bytes(),
        kind: tar::EntryType::Regular,
        mode: 0o644,
        data,
        link: b"",
    }
}

fn entry<'a>(name: &'a str, kind: tar::EntryType, link: &'a str) -> Raw<'a> {
    Raw {
        name: name.as_bytes(),
        kind,
        mode: 0o755,
        data: b"",
        link: link.as_bytes(),
    }
}

fn pax_comment(commit: &str) -> Vec<u8> {
    let body = format!(" comment={commit}\n");
    let mut length = body.len() + 2;
    while length.to_string().len() + body.len() != length {
        length = length.to_string().len() + body.len();
    }
    format!("{length}{body}").into_bytes()
}

fn tar_bytes(entries: &[Raw<'_>]) -> Vec<u8> {
    let mut out = Vec::new();
    for raw in entries {
        let mut header = tar::Header::new_gnu();
        {
            let gnu = header.as_gnu_mut().unwrap();
            gnu.name[..raw.name.len()].copy_from_slice(raw.name);
            gnu.linkname[..raw.link.len()].copy_from_slice(raw.link);
        }
        header.set_entry_type(raw.kind);
        header.set_mode(raw.mode);
        header.set_size(raw.data.len() as u64);
        header.set_mtime(1_700_000_000);
        header.set_cksum();
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(raw.data);
        out.resize(out.len().div_ceil(512) * 512, 0);
    }
    out.extend_from_slice(&[0; 1024]);
    out
}

fn gzip(data: &[u8]) -> Vec<u8> {
    use std::io::Write as _;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

fn archive(entries: &[Raw<'_>]) -> Vec<u8> {
    gzip(&tar_bytes(entries))
}

/// A GitHub-style archive with a pax comment naming `commit`, one root
/// directory, an executable, a link, a binary, a large file and a tracked
/// file that `.gitignore` ignores.
fn repository(commit: &str) -> Vec<u8> {
    let comment = pax_comment(commit);
    let large = vec![b'x'; 200 * 1024];
    let mut script = file("owner-sample-c0ffee/bin/run.sh", b"#!/bin/sh\necho ok\n");
    script.mode = 0o775;
    archive(&[
        Raw {
            name: b"pax_global_header",
            kind: tar::EntryType::XGlobalHeader,
            mode: 0o666,
            data: &comment,
            link: b"",
        },
        entry("owner-sample-c0ffee/", tar::EntryType::Directory, ""),
        file("owner-sample-c0ffee/.gitignore", b"*.log\n"),
        file(
            "owner-sample-c0ffee/build/keep.log",
            b"tracked though ignored\n",
        ),
        script,
        entry("owner-sample-c0ffee/src/", tar::EntryType::Directory, ""),
        file("owner-sample-c0ffee/src/lib.rs", b"pub fn add() {}\n"),
        entry(
            "owner-sample-c0ffee/src/alias.rs",
            tar::EntryType::Symlink,
            "lib.rs",
        ),
        file("owner-sample-c0ffee/assets/logo.bin", b"\x89PNG\0\x01\x02"),
        file("owner-sample-c0ffee/data/large.txt", &large),
    ])
}

struct Fake {
    archive: Mutex<Vec<u8>>,
    head: String,
    checks: AtomicUsize,
    heads: AtomicUsize,
    downloads: AtomicUsize,
    /// Fail the check with this number, counted from 1.
    revoke_at: Option<usize>,
    selected: bool,
}

impl Fake {
    fn new(archive: Vec<u8>) -> Self {
        Self {
            archive: Mutex::new(archive),
            head: commit(),
            checks: AtomicUsize::new(0),
            heads: AtomicUsize::new(0),
            downloads: AtomicUsize::new(0),
            revoke_at: None,
            selected: true,
        }
    }

    fn calls(&self) -> usize {
        self.checks.load(Ordering::SeqCst)
            + self.heads.load(Ordering::SeqCst)
            + self.downloads.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl Provider for Fake {
    async fn target(&self, repository: &str, provider: Option<&str>) -> Result<Target, Refusal> {
        if !self.selected || repository != "owner/sample" {
            return Err(Refusal::NotSelected);
        }
        if provider.is_some_and(|id| id != "forge_fixture") {
            return Err(Refusal::NoProvider);
        }
        Ok(Target {
            repository: repository.into(),
            provider: "forge_fixture".into(),
            connection: "shared".into(),
            connection_revision: 3,
            connection_digest: "d".repeat(64),
            policy_revision: 7,
        })
    }

    async fn check(&self, _: &Target) -> Result<(), Refusal> {
        let n = self.checks.fetch_add(1, Ordering::SeqCst) + 1;
        if self.revoke_at == Some(n) {
            return Err(Refusal::AccessChanged);
        }
        Ok(())
    }

    async fn head(&self, _: &Target) -> Result<String, Refusal> {
        self.heads.fetch_add(1, Ordering::SeqCst);
        Ok(self.head.clone())
    }

    async fn archive(&self, _: &Target, commit: &str) -> Result<Vec<u8>, Refusal> {
        self.downloads.fetch_add(1, Ordering::SeqCst);
        // What a real provider call carries; none of it may reach the guest.
        let _ = (TOKEN, ARCHIVE_URL, commit);
        Ok(self.archive.lock().unwrap().clone())
    }
}

fn request(disk: DiskId) -> Request<'static> {
    Request {
        job: Uuid::from_u128(1),
        kind: JobKind::Interactive,
        repository: Some("owner/sample"),
        revision: None,
        provider: None,
        disk,
    }
}

fn disk(n: u128) -> DiskId {
    DiskId(Uuid::from_u128(n))
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

#[tokio::test]
async fn seeds_a_pinned_revision_with_a_faithful_manifest_and_no_credentials() {
    let fake = Fake::new(repository(&commit()));
    let disks = ClaimedDisks::default();
    let seeded = seed(&fake, &disks, request(disk(1))).await.unwrap();
    let binding = &seeded.binding;
    assert_eq!(binding.commit, commit());
    assert_eq!(binding.target.policy_revision, 7);
    assert_eq!(binding.job, Uuid::from_u128(1));
    assert_eq!(fake.heads.load(Ordering::SeqCst), 1);
    assert_eq!(fake.downloads.load(Ordering::SeqCst), 1);
    // Checked before and after the head, after the download and at the end.
    assert_eq!(fake.checks.load(Ordering::SeqCst), 4);

    let manifest = &binding.manifest;
    let paths: Vec<_> = manifest.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            ".gitignore",
            "assets/logo.bin",
            "bin/run.sh",
            "build/keep.log",
            "data/large.txt",
            "src/alias.rs",
            "src/lib.rs"
        ]
    );
    assert_eq!(
        manifest.get("bin/run.sh").unwrap().mode,
        tree::MODE_EXECUTABLE
    );
    assert_eq!(manifest.get("src/lib.rs").unwrap().mode, tree::MODE_FILE);
    let link = manifest.get("src/alias.rs").unwrap();
    assert_eq!(link.mode, tree::MODE_LINK);
    assert_eq!(link.link.as_deref(), Some("lib.rs"));
    assert!(manifest.get("assets/logo.bin").unwrap().binary);
    let large = manifest.get("data/large.txt").unwrap();
    assert!(large.large && !large.binary);
    assert_eq!(large.size, 200 * 1024);
    assert_eq!(large.sha256, tree::sha256(&vec![b'x'; 200 * 1024]));
    assert_eq!(binding.manifest_digest, manifest.digest());
    assert_eq!(binding.archive_sha256, tree::sha256(&repository(&commit())));

    // The guest's tar is the same tree, normalized, and carries nothing from
    // the provider call.
    let guest = Tree::from_tar(&seeded.guest_tar).unwrap();
    assert_eq!(guest, seeded.tree);
    assert!(manifest.matches(&guest));
    for secret in [
        TOKEN,
        ARCHIVE_URL,
        "archives.example",
        "Authorization",
        "owner-sample-c0ffee",
    ] {
        assert!(
            !contains(&seeded.guest_tar, secret),
            "{secret} reached the guest tar"
        );
    }
    let mut normalized = tar::Archive::new(seeded.guest_tar.as_slice());
    for item in normalized.entries().unwrap() {
        let header = item.unwrap().header().clone();
        assert_eq!(header.mtime().unwrap(), 0);
        assert_eq!(header.uid().unwrap(), 0);
        assert!(matches!(header.mode().unwrap(), 0o644 | 0o755 | 0o777));
        assert!(!header.entry_type().is_pax_local_extensions());
    }

    // An extracted clean tree matches the manifest, modes and links included.
    let dir = std::env::temp_dir().join(format!("hoot-seed-{}", Uuid::new_v4()));
    seeded.tree.extract_into(&dir).unwrap();
    let read = Tree::read_dir(&dir).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(manifest.matches(&read));
    assert!(seeded.tree.extract_into(&std::env::temp_dir()).is_err());
}

#[tokio::test]
async fn an_explicit_revision_is_pinned_without_asking_for_the_head() {
    let pinned = "ab".repeat(20);
    let fake = Fake::new(repository(&pinned));
    let disks = ClaimedDisks::default();
    let mut ask = request(disk(1));
    let upper = pinned.to_ascii_uppercase();
    ask.revision = Some(&upper);
    let seeded = seed(&fake, &disks, ask).await.unwrap();
    assert_eq!(seeded.binding.commit, pinned);
    assert_eq!(fake.heads.load(Ordering::SeqCst), 0);

    // The archive's own comment names another commit: refused.
    let fake = Fake::new(repository(&commit()));
    let mut ask = request(disk(2));
    ask.revision = Some(&pinned);
    assert_eq!(
        seed(&fake, &disks, ask).await.err(),
        Some(Refusal::RevisionMismatch)
    );

    let mut ask = request(disk(3));
    ask.revision = Some("main");
    assert_eq!(
        seed(&fake, &disks, ask).await.err(),
        Some(Refusal::InvalidRevision)
    );
}

#[tokio::test]
async fn a_scratch_job_never_reaches_a_provider() {
    let fake = Fake::new(repository(&commit()));
    let disks = ClaimedDisks::default();
    for repository in [None, Some(""), Some("   ")] {
        let mut ask = request(disk(1));
        ask.repository = repository;
        assert_eq!(
            seed(&fake, &disks, ask).await.err(),
            Some(Refusal::RepositoryRequired)
        );
    }
    let mut ask = request(disk(1));
    ask.repository = Some("owner/..");
    assert_eq!(
        seed(&fake, &disks, ask).await.err(),
        Some(Refusal::InvalidRepository)
    );
    assert_eq!(fake.calls(), 0);
    // No disk was used up either.
    assert!(disks.claim(disk(1)));
}

#[tokio::test]
async fn an_unselected_repository_or_unknown_provider_is_refused_before_any_call() {
    let mut fake = Fake::new(repository(&commit()));
    fake.selected = false;
    let disks = ClaimedDisks::default();
    assert_eq!(
        seed(&fake, &disks, request(disk(1))).await.err(),
        Some(Refusal::NotSelected)
    );
    let fake = Fake::new(repository(&commit()));
    let mut ask = request(disk(2));
    ask.provider = Some("other");
    assert_eq!(
        seed(&fake, &disks, ask).await.err(),
        Some(Refusal::NoProvider)
    );
    assert_eq!(fake.calls(), 0);
}

#[tokio::test]
async fn access_changes_at_any_step_stop_the_seed() {
    for revoke_at in 1..=4 {
        let mut fake = Fake::new(repository(&commit()));
        fake.revoke_at = Some(revoke_at);
        let disks = ClaimedDisks::default();
        let result = seed(&fake, &disks, request(disk(1))).await;
        assert_eq!(
            result.err(),
            Some(Refusal::AccessChanged),
            "check {revoke_at}"
        );
        let downloaded = fake.downloads.load(Ordering::SeqCst);
        assert_eq!(downloaded, usize::from(revoke_at >= 3), "check {revoke_at}");
    }
}

#[tokio::test]
async fn a_disk_is_seeded_once_even_when_the_seed_fails() {
    let fake = Fake::new(gzip(b"truncated"));
    let disks = ClaimedDisks::default();
    assert_eq!(
        seed(&fake, &disks, request(disk(1))).await.err(),
        Some(Refusal::Unreadable)
    );
    *fake.archive.lock().unwrap() = repository(&commit());
    assert_eq!(
        seed(&fake, &disks, request(disk(1))).await.err(),
        Some(Refusal::DiskNotFresh)
    );
    assert!(seed(&fake, &disks, request(disk(2))).await.is_ok());
}

#[tokio::test]
async fn background_jobs_use_the_same_seed_and_cannot_be_retargeted() {
    let fake = Fake::new(repository(&commit()));
    let disks = ClaimedDisks::default();
    let parent = Uuid::from_u128(9);
    let mut ask = request(disk(1));
    ask.job = Uuid::from_u128(10);
    ask.kind = JobKind::Background { parent };
    let seeded = seed(&fake, &disks, ask).await.unwrap();
    let binding = seeded.binding;
    assert_eq!(binding.kind, JobKind::Background { parent });
    assert_eq!(binding.job, Uuid::from_u128(10));

    let commit = commit();
    assert!(binding.follow_up(None, None, None).is_ok());
    assert!(
        binding
            .follow_up(Some("Owner/Sample"), Some("forge_fixture"), Some(&commit))
            .is_ok()
    );
    for (repository, provider, revision) in [
        (Some("owner/other"), None, None),
        (None, Some("other_forge"), None),
        (None, None, Some("ab".repeat(20))),
    ] {
        assert_eq!(
            binding.follow_up(repository, provider, revision.as_deref()),
            Err(Refusal::TargetLocked)
        );
    }
}

fn refused(entries: &[Raw<'_>]) -> Refusal {
    Tree::from_archive(&archive(entries), &commit()).unwrap_err()
}

#[test]
fn hostile_or_unfaithful_archives_are_refused() {
    let ok = file("root/README.md", b"hello\n");
    let cases: Vec<(Vec<Raw<'_>>, Refusal)> = vec![
        (
            vec![file("root/a", b"1"), file("root/a", b"2")],
            Refusal::DuplicatePath,
        ),
        (
            vec![file("root/A", b"1"), file("root/A/b", b"2")],
            Refusal::DuplicatePath,
        ),
        (vec![file("root/../etc/passwd", b"x")], Refusal::Traversal),
        (vec![file("root/a/../../x", b"x")], Refusal::Traversal),
        (
            vec![ok, file("other/README.md", b"x")],
            Refusal::InvalidPath,
        ),
        (vec![file("/abs/file", b"x")], Refusal::InvalidPath),
        (vec![file("root/a//b", b"x")], Refusal::InvalidPath),
        (vec![file("root/a\\b", b"x")], Refusal::InvalidPath),
        (vec![file("root/.git/config", b"x")], Refusal::InvalidPath),
        (vec![file("root/sub/.GIT/HEAD", b"x")], Refusal::InvalidPath),
        (
            vec![entry("root/l", tar::EntryType::Symlink, "/etc/passwd")],
            Refusal::UnsafeLink,
        ),
        (
            vec![entry("root/a/l", tar::EntryType::Symlink, "../../outside")],
            Refusal::UnsafeLink,
        ),
        (
            vec![
                entry("root/dir", tar::EntryType::Symlink, "."),
                file("root/dir/escape", b"x"),
            ],
            Refusal::UnsafeLink,
        ),
        (
            vec![
                file("root/a", b"x"),
                entry("root/b", tar::EntryType::Link, "root/a"),
            ],
            Refusal::UnsupportedEntry,
        ),
        (
            vec![entry("root/dev", tar::EntryType::Char, "")],
            Refusal::UnsupportedEntry,
        ),
        (
            vec![entry("root/fifo", tar::EntryType::Fifo, "")],
            Refusal::UnsupportedEntry,
        ),
        (
            vec![file("root/.gitmodules", b"[submodule \"x\"]\n"), ok_file()],
            Refusal::Submodules,
        ),
        (
            vec![
                ok_file(),
                entry("root/vendor/lib/", tar::EntryType::Directory, ""),
            ],
            Refusal::Submodules,
        ),
        (
            vec![file(
                "root/model.bin",
                b"version https://git-lfs.github.com/spec/v1\noid sha256:abc\nsize 12\n",
            )],
            Refusal::LargeFilePointers,
        ),
        (
            vec![
                file("root/.gitattributes", b"docs/ export-ignore\n"),
                ok_file(),
            ],
            Refusal::ArchiveExclusions,
        ),
        (
            vec![
                file("root/src/.gitattributes", b"version.txt export-subst\n"),
                ok_file(),
            ],
            Refusal::ArchiveExclusions,
        ),
        (
            vec![entry("root/", tar::EntryType::Directory, "")],
            Refusal::Empty,
        ),
    ];
    for (entries, reason) in cases {
        let names: Vec<_> = entries
            .iter()
            .map(|raw| String::from_utf8_lossy(raw.name).into_owned())
            .collect();
        assert_eq!(refused(&entries), reason, "{names:?}");
    }

    // Plain text attributes and comments are fine.
    let tree = Tree::from_archive(
        &archive(&[
            file(
                "root/.gitattributes",
                b"# export-ignore is not used\n*.rs text\n",
            ),
            ok_file(),
        ]),
        &commit(),
    )
    .unwrap();
    assert_eq!(tree.nodes.len(), 2);
}

fn ok_file() -> Raw<'static> {
    file("root/README.md", b"hello\n")
}

#[test]
fn limits_and_damaged_downloads_are_refused() {
    let long = format!("root/{}", "a".repeat(tree::PATH_BYTES + 1));
    let mut builder = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(1);
    header.set_mode(0o644);
    builder
        .append_data(&mut header, &long, b"x".as_slice())
        .unwrap();
    let long = gzip(&builder.into_inner().unwrap());
    assert_eq!(
        Tree::from_archive(&long, &commit()).unwrap_err(),
        Refusal::PathTooLong
    );

    let whole = archive(&[ok_file()]);
    for damaged in [
        whole[..whole.len() / 2].to_vec(),
        [whole.as_slice(), b"trailing"].concat(),
        b"not gzip at all".to_vec(),
    ] {
        assert_eq!(
            Tree::from_archive(&damaged, &commit()).unwrap_err(),
            Refusal::Unreadable
        );
    }

    let too_big = vec![0u8; tree::ARCHIVE_BYTES + 1];
    assert_eq!(
        Tree::from_archive(&too_big, &commit()).unwrap_err(),
        Refusal::ArchiveTooLarge
    );

    let names: Vec<String> = (0..=tree::ENTRIES).map(|n| format!("root/f{n}")).collect();
    let entries: Vec<_> = names.iter().map(|name| file(name, b"")).collect();
    assert_eq!(refused(&entries), Refusal::TooManyEntries);

    let big = vec![0u8; tree::FILE_BYTES as usize + 1];
    assert_eq!(refused(&[file("root/big", &big)]), Refusal::FileTooLarge);

    let chunk = vec![0u8; tree::FILE_BYTES as usize];
    let names: Vec<String> = (0..13).map(|n| format!("root/chunk{n}")).collect();
    let entries: Vec<_> = names.iter().map(|name| file(name, &chunk)).collect();
    assert_eq!(refused(&entries), Refusal::ExpandedTooLarge);
}

#[test]
fn an_incomplete_extraction_leaves_no_workspace_behind() {
    let tree = Tree {
        nodes: [
            (
                "a".to_owned(),
                Node::File {
                    executable: false,
                    content: b"x".to_vec(),
                },
            ),
            (
                "a/b".to_owned(),
                Node::File {
                    executable: false,
                    content: b"y".to_vec(),
                },
            ),
        ]
        .into(),
    };
    let dir = std::env::temp_dir().join(format!("hoot-seed-{}", Uuid::new_v4()));
    assert!(tree.extract_into(&dir).is_err());
    assert!(!dir.exists());
}

#[test]
fn manifests_differ_on_any_mode_link_or_content_change() {
    let base = Tree::from_archive(&repository(&commit()), &commit()).unwrap();
    let digest = base.manifest().digest();
    let mut changed = base.clone();
    if let Some(Node::File { executable, .. }) = changed.nodes.get_mut("src/lib.rs") {
        *executable = true;
    }
    assert_ne!(changed.manifest().digest(), digest);
    let mut changed = base.clone();
    changed.nodes.insert(
        "src/alias.rs".into(),
        Node::Link {
            target: "../.gitignore".into(),
        },
    );
    assert_ne!(changed.manifest().digest(), digest);
    let mut changed = base.clone();
    changed.nodes.remove("build/keep.log");
    assert_ne!(changed.manifest().digest(), digest);
    assert!(!changed.manifest().matches(&base));
}
