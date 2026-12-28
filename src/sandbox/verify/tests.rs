use super::*;
use crate::sandbox::seed::{ClaimedDisks, DiskId, JobKind, Request, Target};
use std::{
    collections::VecDeque,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

fn commit() -> String {
    "c0ffee".repeat(6) + "c0ff"
}

fn text(content: &str) -> Node {
    Node::File {
        executable: false,
        content: content.as_bytes().to_vec(),
    }
}

fn link(target: &str) -> Node {
    Node::Link {
        target: target.into(),
    }
}

/// The repository at the pinned commit: text, an executable, a link, a
/// binary and a tracked file that `.gitignore` ignores.
fn base() -> Tree {
    Tree {
        nodes: [
            (".gitignore", text("*.log\n/target\n")),
            ("README.md", text("hello\n")),
            (
                "assets/logo.bin",
                Node::File {
                    executable: false,
                    content: b"\x89PNG\0\x01\x02".to_vec(),
                },
            ),
            (
                "bin/run.sh",
                Node::File {
                    executable: true,
                    content: b"#!/bin/sh\necho ok\n".to_vec(),
                },
            ),
            ("build/keep.log", text("tracked though ignored\n")),
            ("docs/guide.md", text("# Guide\nsome words\n")),
            ("src/alias.rs", link("lib.rs")),
            ("src/lib.rs", text("pub fn add() {}\n")),
        ]
        .into_iter()
        .map(|(path, node)| (path.to_owned(), node))
        .collect(),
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

/// A GitHub-style gzip tar archive of `tree` naming `commit`.
fn archive(tree: &Tree, commit: &str) -> Vec<u8> {
    use std::io::Write as _;
    let mut builder = tar::Builder::new(Vec::new());
    let comment = pax_comment(commit);
    let mut header = tar::Header::new_ustar();
    header.set_entry_type(tar::EntryType::XGlobalHeader);
    header.set_mode(0o666);
    header.set_size(comment.len() as u64);
    builder
        .append_data(&mut header, "pax_global_header", comment.as_slice())
        .unwrap();
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Directory);
    header.set_mode(0o755);
    header.set_size(0);
    builder
        .append_data(&mut header, "owner-sample-c0ffee/", &[][..])
        .unwrap();
    for (path, node) in &tree.nodes {
        let path = format!("owner-sample-c0ffee/{path}");
        let mut header = tar::Header::new_gnu();
        match node {
            Node::File {
                executable,
                content,
            } => {
                header.set_mode(if *executable { 0o775 } else { 0o664 });
                header.set_size(content.len() as u64);
                builder
                    .append_data(&mut header, &path, content.as_slice())
                    .unwrap();
            }
            Node::Link { target } => {
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_mode(0o777);
                header.set_size(0);
                builder.append_link(&mut header, &path, target).unwrap();
            }
        }
    }
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(&builder.into_inner().unwrap()).unwrap();
    encoder.finish().unwrap()
}

struct Fake {
    archive: Mutex<Vec<u8>>,
    downloads: AtomicUsize,
    checks: AtomicUsize,
    revoked: AtomicBool,
}

impl Fake {
    fn new(archive: Vec<u8>) -> Self {
        Self {
            archive: Mutex::new(archive),
            downloads: AtomicUsize::new(0),
            checks: AtomicUsize::new(0),
            revoked: AtomicBool::new(false),
        }
    }

    fn of(tree: &Tree) -> Self {
        Self::new(archive(tree, &commit()))
    }
}

#[async_trait::async_trait]
impl Provider for Fake {
    async fn target(&self, repository: &str, _: Option<&str>) -> Result<Target, seed::Refusal> {
        Ok(Target {
            repository: repository.into(),
            provider: "forge_fixture".into(),
            connection: "shared".into(),
            connection_revision: 3,
            connection_digest: "d".repeat(64),
            policy_revision: 7,
        })
    }

    async fn check(&self, _: &Target) -> Result<(), seed::Refusal> {
        self.checks.fetch_add(1, Ordering::SeqCst);
        if self.revoked.load(Ordering::SeqCst) {
            Err(seed::Refusal::AccessChanged)
        } else {
            Ok(())
        }
    }

    async fn head(&self, _: &Target) -> Result<String, seed::Refusal> {
        Ok(commit())
    }

    async fn archive(&self, _: &Target, _: &str) -> Result<Vec<u8>, seed::Refusal> {
        self.downloads.fetch_add(1, Ordering::SeqCst);
        Ok(self.archive.lock().unwrap().clone())
    }
}

/// A provider that must never be reached.
struct Panics;

#[async_trait::async_trait]
impl Provider for Panics {
    async fn target(&self, _: &str, _: Option<&str>) -> Result<Target, seed::Refusal> {
        panic!("target called")
    }
    async fn check(&self, _: &Target) -> Result<(), seed::Refusal> {
        panic!("check called")
    }
    async fn head(&self, _: &Target) -> Result<String, seed::Refusal> {
        panic!("head called")
    }
    async fn archive(&self, _: &Target, _: &str) -> Result<Vec<u8>, seed::Refusal> {
        panic!("archive called")
    }
}

/// Answers the delivery rechecks in order, then allows.
#[derive(Default)]
struct Live {
    answers: Mutex<VecDeque<bool>>,
    calls: AtomicUsize,
}

impl Live {
    fn answering(answers: &[bool]) -> Self {
        Self {
            answers: Mutex::new(answers.iter().copied().collect()),
            calls: AtomicUsize::new(0),
        }
    }
}

#[async_trait::async_trait]
impl Authorization for Live {
    async fn allowed(&self, _: &Sealed) -> bool {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.answers.lock().unwrap().pop_front().unwrap_or(true)
    }
}

/// Seeds the base repository and returns the host's binding and tree.
async fn seeded() -> (Binding, Tree) {
    let fake = Fake::of(&base());
    let pinned = commit();
    let seeded = seed::seed(
        &fake,
        &ClaimedDisks::default(),
        Request {
            job: Uuid::from_u128(1),
            kind: JobKind::Interactive,
            repository: Some("owner/sample"),
            revision: Some(&pinned),
            provider: None,
            disk: DiskId(Uuid::from_u128(1)),
        },
    )
    .await
    .unwrap();
    (seeded.binding, seeded.tree)
}

fn edited(base: &Tree, edits: &[(&str, Option<Reported>)]) -> Collected {
    let mut collected = Collected::from(base);
    for (path, entry) in edits {
        match entry {
            Some(entry) => collected.entries.insert((*path).to_owned(), entry.clone()),
            None => collected.entries.remove(*path),
        };
    }
    collected
}

fn file(content: &[u8], executable: bool) -> Option<Reported> {
    Some(Reported::File {
        executable,
        content: content.to_vec(),
    })
}

fn linked(target: &str) -> Option<Reported> {
    Some(Reported::Link {
        target: target.into(),
    })
}

fn kinds(set: &ChangeSet) -> Vec<(&str, &str)> {
    set.ops.iter().map(|op| (op.path(), op.kind())).collect()
}

fn scope(root: &str) -> Scope {
    Scope {
        team: "T1".into(),
        channel: "C1".into(),
        root: root.into(),
    }
}

#[tokio::test]
async fn edits_additions_removals_renames_modes_links_and_binaries_are_found() {
    let (binding, tree) = seeded().await;
    let collected = edited(
        &tree,
        &[
            ("README.md", None),
            ("assets/logo.bin", file(b"\x89PNG\0\x09", false)),
            ("bin/run.sh", file(b"#!/bin/sh\necho ok\n", false)),
            ("build/keep.log", file(b"tracked, edited\n", false)),
            ("docs/guide.md", None),
            ("docs/manual.md", file(b"# Guide\nsome words\n", false)),
            ("src/alias.rs", linked("new.rs")),
            ("src/lib.rs", file(b"pub fn add() -> u8 { 1 }\n", false)),
            ("src/new.rs", file(b"pub fn new() {}\n", false)),
        ],
    );
    let set = changes(&binding, &collected);
    assert!(set.unsupported.is_empty() && set.excluded.is_empty());
    assert_eq!(set.base.commit, commit());
    assert_eq!(set.base.manifest_digest, binding.manifest_digest);
    assert_eq!(
        kinds(&set),
        [
            ("README.md", "removed"),
            ("assets/logo.bin", "modified"),
            ("bin/run.sh", "modified"),
            ("build/keep.log", "modified"),
            ("docs/manual.md", "renamed"),
            ("src/alias.rs", "modified"),
            ("src/lib.rs", "modified"),
            ("src/new.rs", "added"),
        ]
    );
    let op = |path: &str| set.ops.iter().find(|op| op.path() == path).unwrap();
    assert!(op("assets/logo.bin").binary());
    assert!(!op("src/lib.rs").binary());
    assert_eq!(
        op("bin/run.sh").mode_change(),
        Some((tree::MODE_EXECUTABLE, tree::MODE_FILE))
    );
    assert_eq!(op("src/lib.rs").mode_change(), None);
    let Op::Rename { from, .. } = op("docs/manual.md") else {
        panic!("not a rename")
    };
    assert_eq!(from, "docs/guide.md");
    let Op::Modify {
        new: Content::Link { target },
        ..
    } = op("src/alias.rs")
    else {
        panic!("not a link change")
    };
    assert_eq!(target, "new.rs");
    let Op::Remove { old_sha256, .. } = op("README.md") else {
        panic!("not a removal")
    };
    assert_eq!(*old_sha256, tree::sha256(b"hello\n"));

    // Eight paths are over the limit: refused whole, nothing dropped.
    assert_eq!(set.patch(), Err(Refusal::PatchTooLarge));
    assert_eq!(set.ops.len(), 8);
}

#[tokio::test]
async fn a_patch_verifies_against_an_independent_baseline() {
    let (binding, tree) = seeded().await;
    let collected = edited(
        &tree,
        &[
            ("assets/logo.bin", file(b"\xff\xfe\0new", false)),
            ("bin/run.sh", file(b"#!/bin/sh\necho ok\n", false)),
            ("docs/guide.md", None),
            ("docs/manual.md", file(b"# Guide\nsome words\n", true)),
            ("src/alias.rs", linked("../README.md")),
            ("src/new.rs", file(b"pub fn new() {}\n", false)),
        ],
    );
    let set = changes(&binding, &collected);
    assert_eq!(set.ops.len(), 5);
    let patch = set.patch().unwrap();
    let rename = patch.ops.iter().find(|op| op.kind() == "renamed").unwrap();
    assert_eq!(
        rename.mode_change(),
        Some((tree::MODE_FILE, tree::MODE_EXECUTABLE))
    );

    // Stored and read back unchanged.
    let json = patch.to_json().unwrap();
    assert_eq!(Patch::from_json(&json).unwrap(), patch);
    assert!(String::from_utf8_lossy(&json).contains("\"base64\""));

    // A second provider instance downloads the pinned commit again.
    let second = Fake::of(&base());
    let independent = baseline(Mode::Repository, Some(&binding), &second)
        .await
        .unwrap();
    assert_eq!(second.downloads.load(Ordering::SeqCst), 1);
    let verified = verify(&patch, &independent, &binding, &collected).unwrap();
    assert_eq!(verified.patch_digest, tree::sha256(&json));
    assert_eq!(verified.manifest_digest, set.tree_digest);
    assert_eq!(
        verified.manifest_digest,
        tree_digest(&binding, &collected).unwrap()
    );
    assert_eq!(
        verified.changed,
        [
            "assets/logo.bin",
            "bin/run.sh",
            "docs/guide.md",
            "docs/manual.md",
            "src/alias.rs",
            "src/new.rs"
        ]
    );
}

#[tokio::test]
async fn files_and_links_swap_and_tracked_ignored_files_are_covered() {
    let (binding, tree) = seeded().await;
    let collected = edited(
        &tree,
        &[
            ("README.md", linked("docs/guide.md")),
            ("build/keep.log", None),
            ("src/alias.rs", file(b"pub use crate::lib;\n", false)),
        ],
    );
    let set = changes(&binding, &collected);
    assert_eq!(
        kinds(&set),
        [
            ("README.md", "modified"),
            ("build/keep.log", "removed"),
            ("src/alias.rs", "modified")
        ]
    );
    assert_eq!(
        set.ops[0].mode_change(),
        Some((tree::MODE_FILE, tree::MODE_LINK))
    );
    assert_eq!(
        set.ops[2].mode_change(),
        Some((tree::MODE_LINK, tree::MODE_FILE))
    );
    let patch = set.patch().unwrap();
    assert!(verify(&patch, &tree, &binding, &collected).is_ok());
}

#[tokio::test]
async fn generated_output_is_left_out_unless_tracked() {
    let (binding, tree) = seeded().await;
    let generated_output = [
        ("build/out.o", file(b"\x7fELF\0", false)),
        ("dist/app.js", file(b"bundle\n", false)),
        ("node_modules/.bin/x", linked("../x/index.js")),
        ("node_modules/x/index.js", file(b"module\n", false)),
        ("src/pkg/__pycache__/m.pyc", file(b"\0pyc", false)),
        ("target/debug/.fingerprint/sock", Some(Reported::Other)),
        ("target/debug/hoot", file(b"\0bin", true)),
    ];
    let mut edits = vec![("build/keep.log", file(b"tracked, edited\n", false))];
    edits.extend(generated_output.iter().cloned());
    let collected = edited(&tree, &edits);
    let set = changes(&binding, &collected);
    assert_eq!(kinds(&set), [("build/keep.log", "modified")]);
    assert!(set.unsupported.is_empty());
    let excluded: Vec<_> = generated_output.iter().map(|(path, _)| *path).collect();
    assert_eq!(set.excluded, excluded);
    // Untracked output under the tracked `build/` directory is left out; the
    // tracked file in it is not.
    let patch = set.patch().unwrap();
    let verified = verify(&patch, &tree, &binding, &collected).unwrap();
    assert_eq!(verified.changed, ["build/keep.log"]);
    // Rebuilding generated output does not change the tree a check ran on.
    let only_edit = edited(
        &tree,
        &[("build/keep.log", file(b"tracked, edited\n", false))],
    );
    assert_eq!(
        tree_digest(&binding, &collected),
        tree_digest(&binding, &only_edit)
    );
    // A top-level file merely named like a generated directory is kept.
    let set = changes(&binding, &edited(&tree, &[("dist", file(b"x\n", false))]));
    assert_eq!(kinds(&set), [("dist", "added")]);
}

#[tokio::test]
async fn unsupported_content_is_reported_not_dropped() {
    let (binding, tree) = seeded().await;
    let cases = [
        ("sub/.git/HEAD", file(b"ref: x\n", false), "git_directory"),
        (".GIT/config", file(b"x", false), "git_directory"),
        ("a//b", file(b"x", false), "invalid_path"),
        ("../outside", file(b"x", false), "invalid_path"),
        ("target/../src/lib.rs", file(b"x", false), "invalid_path"),
        ("src/escape", linked("../../etc"), "unsafe_link"),
        ("src/abs", linked("/etc/passwd"), "unsafe_link"),
        ("lnk", linked("src"), ""),
        ("lnk/inner.rs", file(b"x", false), "path_below_link"),
        ("README.md/child", file(b"x", false), "path_below_file"),
        ("fifo", Some(Reported::Other), "special_entry"),
        (
            "huge.bin",
            Some(Reported::File {
                executable: false,
                content: vec![0; tree::FILE_BYTES as usize + 1],
            }),
            "file_too_large",
        ),
    ];
    let edits: Vec<_> = cases
        .iter()
        .map(|(path, entry, _)| (*path, entry.clone()))
        .collect();
    let collected = edited(&tree, &edits);
    let set = changes(&binding, &collected);
    let mut expected: Vec<_> = cases
        .iter()
        .filter(|(_, _, why)| !why.is_empty())
        .map(|(path, _, why)| (path.to_string(), *why))
        .collect();
    expected.sort();
    let got: Vec<_> = set
        .unsupported
        .iter()
        .map(|u| (u.path.clone(), u.why.reason()))
        .collect();
    assert_eq!(got, expected);
    assert_eq!(set.patch(), Err(Refusal::Unsupported));
    assert_eq!(tree_digest(&binding, &collected), Err(Refusal::Unsupported));
    // A clean patch cannot be verified against such a workspace either.
    let fine = edited(&tree, &[("src/new.rs", file(b"x\n", false))]);
    let patch = changes(&binding, &fine).patch().unwrap();
    let mut intended = fine.clone();
    intended.entries.insert("fifo".into(), Reported::Other);
    assert_eq!(
        verify(&patch, &tree, &binding, &intended),
        Err(Refusal::Unsupported)
    );
}

#[tokio::test]
async fn oversize_patches_are_refused_whole() {
    let (binding, tree) = seeded().await;
    let names: Vec<String> = (0..=MAX_FILES).map(|n| format!("new/{n}.txt")).collect();
    let edits: Vec<_> = names
        .iter()
        .map(|name| (name.as_str(), file(b"x\n", false)))
        .collect();
    let set = changes(&binding, &edited(&tree, &edits));
    assert_eq!(set.patch(), Err(Refusal::PatchTooLarge));
    assert_eq!(set.ops.len(), MAX_FILES + 1);

    let big = vec![b'a'; MAX_BYTES + 1];
    let set = changes(&binding, &edited(&tree, &[("big.txt", file(&big, false))]));
    assert_eq!(set.patch(), Err(Refusal::PatchTooLarge));
    let Op::Add {
        new: Content::Text { text, .. },
        ..
    } = &set.ops[0]
    else {
        panic!("not an added text file")
    };
    assert_eq!(text.len(), MAX_BYTES + 1);

    // Exactly the limit, across files, passes; binary content counts by its
    // decoded size, not its base64.
    let half = vec![0u8; MAX_BYTES / 2];
    let collected = edited(
        &tree,
        &[("a.bin", file(&half, false)), ("b.bin", file(&half, false))],
    );
    let set = changes(&binding, &collected);
    let patch = set.patch().unwrap();
    assert!(verify(&patch, &tree, &binding, &collected).is_ok());

    let stored = vec![b' '; JSON_BYTES + 1];
    assert_eq!(Patch::from_json(&stored), Err(Refusal::PatchTooLarge));
}

#[tokio::test]
async fn a_wrong_or_guest_claimed_base_is_refused() {
    let (binding, tree) = seeded().await;
    // The guest writes a file claiming another base: it is only content.
    let other = "ab".repeat(20);
    let collected = edited(
        &tree,
        &[
            ("BASE", file(other.as_bytes(), false)),
            ("src/lib.rs", file(b"pub fn add() -> u8 { 2 }\n", false)),
        ],
    );
    let set = changes(&binding, &collected);
    assert_eq!(set.base.commit, binding.commit);
    let patch = set.patch().unwrap();
    assert!(verify(&patch, &tree, &binding, &collected).is_ok());
    // A Git tag in the workspace is unsupported, never a base.
    let claimed = edited(
        &tree,
        &[("sub/.git/refs/tags/base", file(other.as_bytes(), false))],
    );
    assert_eq!(
        changes(&binding, &claimed).patch(),
        Err(Refusal::Unsupported)
    );

    let mut wrong = patch.clone();
    wrong.base.commit = other.clone();
    assert_eq!(
        verify(&wrong, &tree, &binding, &collected),
        Err(Refusal::WrongBase)
    );
    let mut wrong = patch.clone();
    wrong.base.manifest_digest = "0".repeat(64);
    assert_eq!(
        verify(&wrong, &tree, &binding, &collected),
        Err(Refusal::WrongBase)
    );
    // A stored patch claiming its own base is refused as well.
    let mut json: serde_json::Value = serde_json::from_slice(&patch.to_json().unwrap()).unwrap();
    json["base"]["commit"] = other.clone().into();
    let guest = Patch::from_json(&serde_json::to_vec(&json).unwrap()).unwrap();
    assert_eq!(
        verify(&guest, &tree, &binding, &collected),
        Err(Refusal::WrongBase)
    );
    // A binding whose manifest no longer matches its digest is no base.
    let mut tampered = binding.clone();
    tampered.manifest.entries.pop();
    assert_eq!(
        verify(&patch, &tree, &tampered, &collected),
        Err(Refusal::WrongBase)
    );
}

#[tokio::test]
async fn an_incomplete_or_mismatched_independent_baseline_is_refused() {
    let (binding, tree) = seeded().await;
    let mut missing = base();
    missing.nodes.remove("build/keep.log");
    let mut extra = base();
    extra.nodes.insert("extra.txt".into(), text("x\n"));
    let mut changed = base();
    changed
        .nodes
        .insert("src/lib.rs".into(), text("pub fn sub() {}\n"));
    let mut mode = base();
    mode.nodes.insert(
        "src/lib.rs".into(),
        Node::File {
            executable: true,
            content: b"pub fn add() {}\n".to_vec(),
        },
    );
    let whole = archive(&base(), &commit());
    let cases = [
        (
            archive(&missing, &commit()),
            "independent_baseline_incomplete",
        ),
        (
            archive(&extra, &commit()),
            "independent_baseline_unexpected_paths",
        ),
        (
            archive(&changed, &commit()),
            "independent_baseline_mismatch",
        ),
        (archive(&mode, &commit()), "independent_baseline_mismatch"),
        (
            archive(&base(), &"ab".repeat(20)),
            "archive_revision_mismatch",
        ),
        (whole[..whole.len() / 2].to_vec(), "archive_unreadable"),
    ];
    for (download, reason) in cases {
        let fake = Fake::new(download);
        let refused = baseline(Mode::Repository, Some(&binding), &fake)
            .await
            .unwrap_err();
        assert_eq!(refused.reason(), reason);
    }
    let fake = Fake::of(&base());
    fake.revoked.store(true, Ordering::SeqCst);
    assert_eq!(
        baseline(Mode::Repository, Some(&binding), &fake).await,
        Err(Refusal::Baseline(seed::Refusal::AccessChanged))
    );
    assert_eq!(fake.downloads.load(Ordering::SeqCst), 0);

    // verify itself refuses a baseline that is not the trusted one.
    let collected = edited(&tree, &[("src/new.rs", file(b"x\n", false))]);
    let patch = changes(&binding, &collected).patch().unwrap();
    for (independent, refusal) in [
        (missing, Refusal::BaselineIncomplete),
        (extra, Refusal::BaselineUnexpected),
        (changed, Refusal::BaselineMismatch),
    ] {
        assert_eq!(
            verify(&patch, &independent, &binding, &collected),
            Err(refusal)
        );
    }
}

#[tokio::test]
async fn malformed_patches_and_failed_preconditions_are_refused() {
    let (binding, tree) = seeded().await;
    let clean = Collected::from(&tree);
    let base = Base {
        commit: binding.commit.clone(),
        manifest_digest: binding.manifest_digest.clone(),
    };
    let patch = |ops: Vec<Op>| Patch {
        format: FORMAT,
        base: base.clone(),
        ops,
    };
    let new = |s: &str| Content::Text {
        executable: false,
        text: s.into(),
    };
    let add = |path: &str, content: Content| Op::Add {
        path: path.into(),
        new: content,
    };
    let guide = tree::sha256(b"# Guide\nsome words\n");
    let rename = |path: &str, mode: u32| Op::Rename {
        from: "docs/guide.md".into(),
        path: path.into(),
        old_mode: tree::MODE_FILE,
        sha256: guide.clone(),
        mode,
    };

    let edit = edited(&tree, &[("src/lib.rs", file(b"changed\n", false))]);
    let good = changes(&binding, &edit).patch().unwrap();
    let mut stale = good.clone();
    if let Op::Modify { old_sha256, .. } = &mut stale.ops[0] {
        *old_sha256 = "0".repeat(64);
    }
    let mut format = good.clone();
    format.format = 2;
    let cases: Vec<(Patch, Refusal)> = vec![
        (stale, Refusal::PreconditionFailed),
        (
            patch(vec![add("README.md", new("again\n"))]),
            Refusal::PreconditionFailed,
        ),
        (
            patch(vec![Op::Remove {
                path: "nope.txt".into(),
                old_mode: tree::MODE_FILE,
                old_sha256: guide.clone(),
            }]),
            Refusal::PreconditionFailed,
        ),
        (
            patch(vec![Op::Modify {
                path: "docs/guide.md".into(),
                old_mode: tree::MODE_EXECUTABLE,
                old_sha256: guide.clone(),
                new: new("x\n"),
            }]),
            Refusal::PreconditionFailed,
        ),
        (
            patch(vec![rename("src/lib.rs", tree::MODE_FILE)]),
            Refusal::PreconditionFailed,
        ),
        (
            patch(vec![rename("docs/z.md", tree::MODE_LINK)]),
            Refusal::InvalidPatch,
        ),
        (
            patch(vec![add("b.txt", new("b\n")), add("a.txt", new("a\n"))]),
            Refusal::InvalidPatch,
        ),
        (
            patch(vec![
                add("docs/guide.md", new("again\n")),
                rename("docs/z.md", tree::MODE_FILE),
            ]),
            Refusal::InvalidPatch,
        ),
        (patch(vec![add("../x", new("x\n"))]), Refusal::InvalidPatch),
        (
            patch(vec![add(".git/config", new("x\n"))]),
            Refusal::InvalidPatch,
        ),
        (
            patch(vec![add(
                "a.bin",
                Content::Binary {
                    executable: false,
                    base64: STANDARD.encode("plain text"),
                },
            )]),
            Refusal::InvalidPatch,
        ),
        (
            patch(vec![add(
                "a.bin",
                Content::Binary {
                    executable: false,
                    base64: "@@@".into(),
                },
            )]),
            Refusal::InvalidPatch,
        ),
        (
            patch(vec![add("README.md/x", new("x\n"))]),
            Refusal::InvalidPatch,
        ),
        (
            patch(vec![add(
                "src/up",
                Content::Link {
                    target: "../../x".into(),
                },
            )]),
            Refusal::InvalidPatch,
        ),
        (
            patch(vec![Op::Modify {
                path: "README.md".into(),
                old_mode: tree::MODE_FILE,
                old_sha256: tree::sha256(b"hello\n"),
                new: new("hello\n"),
            }]),
            Refusal::InvalidPatch,
        ),
        (format, Refusal::InvalidPatch),
        (patch(vec![]), Refusal::NoChanges),
    ];
    for (patch, refusal) in cases {
        assert_eq!(
            verify(&patch, &tree, &binding, &clean),
            Err(refusal),
            "{patch:?}"
        );
    }

    // Unknown fields anywhere are refused when a stored patch is read.
    let json: serde_json::Value = serde_json::from_slice(&good.to_json().unwrap()).unwrap();
    for pointer in ["", "/base", "/ops/0", "/ops/0/new"] {
        let mut extra = json.clone();
        extra
            .pointer_mut(pointer)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert("extra".into(), 1.into());
        assert_eq!(
            Patch::from_json(&serde_json::to_vec(&extra).unwrap()),
            Err(Refusal::InvalidPatch),
            "{pointer}"
        );
    }
    assert_eq!(
        Patch::from_json(b"diff --git a/x b/x"),
        Err(Refusal::InvalidPatch)
    );
}

#[tokio::test]
async fn a_result_that_is_not_the_intended_tree_is_refused() {
    let (binding, tree) = seeded().await;
    let first = edited(&tree, &[("src/lib.rs", file(b"first\n", false))]);
    let patch = changes(&binding, &first).patch().unwrap();
    let later = edited(&tree, &[("src/lib.rs", file(b"later\n", false))]);
    assert_eq!(
        verify(&patch, &tree, &binding, &later),
        Err(Refusal::ResultMismatch)
    );
    // A patch that writes untracked generated output never matches.
    let generated = Patch {
        format: FORMAT,
        base: patch.base.clone(),
        ops: vec![Op::Add {
            path: "target/out".into(),
            new: Content::Text {
                executable: false,
                text: "x\n".into(),
            },
        }],
    };
    let with_output = edited(&tree, &[("target/out", file(b"x\n", false))]);
    assert_eq!(
        verify(&generated, &tree, &binding, &with_output),
        Err(Refusal::ResultMismatch)
    );
}

#[tokio::test]
async fn checks_on_an_earlier_tree_are_unverified_on_the_final_one() {
    let (binding, tree) = seeded().await;
    let draft = edited(&tree, &[("src/lib.rs", file(b"draft\n", false))]);
    let last = edited(&tree, &[("src/lib.rs", file(b"final\n", false))]);
    let earlier = tree_digest(&binding, &draft).unwrap();
    let current = tree_digest(&binding, &last).unwrap();
    let observed = |command: &str, outcome, digest: &str| Observed {
        command: command.into(),
        outcome,
        tree_digest: digest.into(),
    };
    let observed = [
        observed("cargo test", Outcome::Passed, &earlier),
        observed("cargo build", Outcome::Passed, &current),
        observed("cargo clippy", Outcome::Failed, &current),
        observed("npm test", Outcome::MissingDependency, &current),
        observed("pytest", Outcome::Skipped, &current),
    ];
    let patch = changes(&binding, &last).patch().unwrap();
    let verified = verify(&patch, &tree, &binding, &last).unwrap();
    let now = Utc::now();
    let sealed = Sealed::new(
        verified,
        &binding,
        "U1",
        scope("1.0"),
        &observed,
        now,
        TimeDelta::hours(1),
    )
    .unwrap();
    let statuses: Vec<_> = sealed
        .checks
        .iter()
        .map(|check| (check.command.as_str(), check.status.reason()))
        .collect();
    assert_eq!(
        statuses,
        [
            ("cargo test", "unverified_on_final_tree"),
            ("cargo build", "passed"),
            ("cargo clippy", "failed"),
            ("npm test", "missing_offline_dependency"),
            ("pytest", "skipped"),
        ]
    );
    assert_eq!(sealed.checks_with(Status::Passed).count(), 1);
    assert_eq!(sealed.checks[0].observed, Outcome::Passed);
    assert_eq!(sealed.base, commit());
    assert_eq!(sealed.job, binding.job);
    assert_eq!(sealed.changed, ["src/lib.rs"]);
    assert_eq!(sealed.expires - sealed.created, TimeDelta::hours(1));
}

async fn sealed_for(binding: &Binding, tree: &Tree, root: &str, now: DateTime<Utc>) -> Sealed {
    let collected = edited(tree, &[("src/lib.rs", file(root.as_bytes(), false))]);
    let patch = changes(binding, &collected).patch().unwrap();
    let independent = baseline(Mode::Repository, Some(binding), &Fake::of(&base()))
        .await
        .unwrap();
    let verified = verify(&patch, &independent, binding, &collected).unwrap();
    Sealed::new(
        verified,
        binding,
        "U1",
        scope(root),
        &[],
        now,
        TimeDelta::hours(1),
    )
    .unwrap()
}

#[tokio::test]
async fn delivery_works_from_host_data_alone() {
    let (binding, tree) = seeded().await;
    let now = Utc::now();
    let ledger = Ledger::default();
    // The guest's workspace and the first provider go away with the VM.
    let id = ledger.seal(sealed_for(&binding, &tree, "1.0", now).await);
    drop(tree);
    let provider = Fake::of(&base());
    let live = Live::default();
    let delivered = ledger
        .deliver(id, now, "U1", &scope("1.0"), &live, &provider)
        .await
        .unwrap();
    assert_eq!(provider.downloads.load(Ordering::SeqCst), 1);
    assert_eq!(provider.checks.load(Ordering::SeqCst), 2);
    assert_eq!(live.calls.load(Ordering::SeqCst), 2);
    assert_eq!(delivered.id, id);
    assert_eq!(delivered.changed, ["src/lib.rs"]);
    assert_eq!(delivered.patch_digest, delivered.patch.digest().unwrap());

    // A sealed patch changed after verification no longer matches.
    let mut tampered = delivered.clone();
    if let Op::Modify { new, .. } = &mut tampered.patch.ops[0] {
        *new = Content::Text {
            executable: false,
            text: "other\n".into(),
        };
    }
    tampered.id = Uuid::new_v4();
    let ledger = Ledger::default();
    let id = ledger.seal(tampered);
    assert_eq!(
        ledger
            .deliver(id, now, "U1", &scope("1.0"), &live, &provider)
            .await
            .err(),
        Some(Refusal::ResultMismatch)
    );
}

#[tokio::test]
async fn delivery_refuses_misaddressed_expired_superseded_or_revoked_results() {
    let (binding, tree) = seeded().await;
    let now = Utc::now();
    let provider = Fake::of(&base());
    let allow = Live::default();
    let ledger = Ledger::default();
    let deliver = async |id, at, requester: &str, root: &str, live: &Live| {
        ledger
            .deliver(id, at, requester, &scope(root), live, &provider)
            .await
            .err()
    };
    let job = |n: u128| {
        let mut other = binding.clone();
        other.job = Uuid::from_u128(n);
        other
    };

    let id = ledger.seal(sealed_for(&binding, &tree, "1.0", now).await);
    assert_eq!(
        deliver(id, now, "U2", "1.0", &allow).await,
        Some(Refusal::WrongRequester)
    );
    assert_eq!(
        deliver(id, now, "U1", "2.0", &allow).await,
        Some(Refusal::WrongScope)
    );
    assert_eq!(
        deliver(Uuid::new_v4(), now, "U1", "1.0", &allow).await,
        Some(Refusal::NotFound)
    );
    assert_eq!(provider.downloads.load(Ordering::SeqCst), 0);
    assert_eq!(deliver(id, now, "U1", "1.0", &allow).await, None);

    // Expired results are refused and discarded.
    let later = now + TimeDelta::hours(1);
    assert_eq!(
        deliver(id, later, "U1", "1.0", &allow).await,
        Some(Refusal::Expired)
    );
    assert_eq!(
        deliver(id, now, "U1", "1.0", &allow).await,
        Some(Refusal::NotFound)
    );

    // A newer result for the same job, or for the same thread, supersedes.
    let old = ledger.seal(sealed_for(&job(2), &tree, "3.0", now).await);
    let new = ledger.seal(sealed_for(&job(2), &tree, "4.0", now).await);
    assert_eq!(
        deliver(old, now, "U1", "3.0", &allow).await,
        Some(Refusal::Superseded)
    );
    assert_eq!(deliver(new, now, "U1", "4.0", &allow).await, None);
    let old = ledger.seal(sealed_for(&job(3), &tree, "5.0", now).await);
    ledger.seal(sealed_for(&job(4), &tree, "5.0", now).await);
    assert_eq!(
        deliver(old, now, "U1", "5.0", &allow).await,
        Some(Refusal::Superseded)
    );

    // Revoked before verification: nothing is downloaded or returned, and the
    // result is gone even once access comes back.
    let id = ledger.seal(sealed_for(&job(5), &tree, "6.0", now).await);
    let before = provider.downloads.load(Ordering::SeqCst);
    assert_eq!(
        deliver(id, now, "U1", "6.0", &Live::answering(&[false])).await,
        Some(Refusal::Revoked)
    );
    assert_eq!(provider.downloads.load(Ordering::SeqCst), before);
    assert_eq!(
        deliver(id, now, "U1", "6.0", &allow).await,
        Some(Refusal::NotFound)
    );

    // Revoked while the patch was verified again.
    let id = ledger.seal(sealed_for(&job(6), &tree, "7.0", now).await);
    assert_eq!(
        deliver(id, now, "U1", "7.0", &Live::answering(&[true, false])).await,
        Some(Refusal::Revoked)
    );
    assert_eq!(
        deliver(id, now, "U1", "7.0", &allow).await,
        Some(Refusal::NotFound)
    );

    // The provider revokes the repository grant at delivery.
    let id = ledger.seal(sealed_for(&job(7), &tree, "8.0", now).await);
    provider.revoked.store(true, Ordering::SeqCst);
    assert_eq!(
        deliver(id, now, "U1", "8.0", &allow).await,
        Some(Refusal::Baseline(seed::Refusal::AccessChanged))
    );
}

#[tokio::test]
async fn a_scratch_session_never_reaches_a_provider() {
    let (binding, _) = seeded().await;
    assert_eq!(
        baseline(Mode::Scratch, Some(&binding), &Panics).await,
        Err(Refusal::Scratch)
    );
    assert_eq!(
        baseline(Mode::Scratch, None, &Panics).await,
        Err(Refusal::Scratch)
    );
    assert_eq!(
        baseline(Mode::Repository, None, &Panics).await,
        Err(Refusal::BindingRequired)
    );
    assert_eq!(diff_allowed(Mode::Scratch, None), Err(Refusal::Scratch));
    assert!(diff_allowed(Mode::Repository, Some(&binding)).is_ok());
}

#[test]
fn generated_paths_follow_the_fixed_rule() {
    for path in [
        "target/debug/hoot",
        "node_modules/x/y.js",
        "dist/a.js",
        "build/out.o",
        ".pytest_cache/v/x",
        "src/pkg/__pycache__/m.pyc",
    ] {
        assert!(generated(path), "{path}");
    }
    for path in [
        "target",
        "src/target/x",
        "src/build/x",
        "Target/x",
        "__pycache__",
        "README.md",
    ] {
        assert!(!generated(path), "{path}");
    }
}

/// The production collector, using a real daemon connected over a duplex
/// stream. The guest's Git directory and ignore rules are never consulted.
#[tokio::test]
async fn repository_collection_verifies_guest_edits_and_refuses_links_outside() {
    use crate::sandbox::{
        ops::{Gate, Session},
        policy::{Action, Decision},
        repository::collect,
        testing::Dir,
    };
    use hoot_guestd::{Daemon, DaemonConfig};
    use hoot_sandbox_protocol::{
        JobId,
        client::{ClientConfig, GuestClient},
    };
    use std::fs;

    struct Allow;
    #[async_trait::async_trait]
    impl Gate for Allow {
        async fn allow(&self, action: Action) -> Decision {
            assert_eq!(action, Action::Read);
            Decision {
                allowed: true,
                reason: "repository",
            }
        }
    }

    let (binding, tree) = seeded().await;
    let independent = baseline(Mode::Repository, Some(&binding), &Fake::of(&tree))
        .await
        .unwrap();
    let tmp = Dir::new("collect");
    let dir = tmp.0.join("workspace");
    tree.extract_into(&dir).unwrap();
    let daemon = Daemon::new(DaemonConfig {
        workspace: dir.clone(),
        ..Default::default()
    });
    let (host, end) = tokio::io::duplex(64 * 1024);
    tokio::spawn(async move { daemon.serve(end).await });
    let client = GuestClient::connect(host, JobId::new("repo").unwrap(), ClientConfig::default())
        .await
        .unwrap();
    let session = Session::new(client);

    fs::create_dir(dir.join(".git")).unwrap();
    fs::write(dir.join(".git/index"), "ignore this fake baseline").unwrap();
    fs::create_dir(dir.join("target")).unwrap();
    fs::write(dir.join("target/build"), b"build output").unwrap();
    assert_eq!(
        collect(&session, &Allow, &binding, &independent).await,
        Err(Refusal::NoChanges)
    );
    fs::write(dir.join("assets/logo.bin"), [0, 0xff, 1]).unwrap();
    fs::write(dir.join("build/keep.log"), "tracked output changed").unwrap();
    fs::write(dir.join("src/new.rs"), "fn answer() {}").unwrap();
    fs::remove_file(dir.join("README.md")).unwrap();
    let verified = collect(&session, &Allow, &binding, &independent)
        .await
        .unwrap();
    assert_eq!(
        verified.changed,
        [
            "README.md",
            "assets/logo.bin",
            "build/keep.log",
            "src/new.rs"
        ]
    );
    std::os::unix::fs::symlink("../outside", dir.join("link")).unwrap();
    assert_eq!(
        collect(&session, &Allow, &binding, &independent).await,
        Err(Refusal::Unsupported)
    );
}

#[test]
fn a_change_may_hold_a_thousand_files_and_a_hundred_megabytes() {
    assert_eq!(MAX_FILES, 1000);
    assert_eq!(MAX_BYTES, 100 * 1024 * 1024);
}

#[test]
fn installed_packages_are_left_out_at_any_depth() {
    assert!(generated("packages/a/node_modules/b/index.js"));
    assert!(!generated("packages/a/src/index.js"));
}
