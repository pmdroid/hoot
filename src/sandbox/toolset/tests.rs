use std::{fs, os::unix::fs::PermissionsExt, process::Command};

use base64::Engine;
use serde_json::json;

use super::*;
use crate::sandbox::cache::{
    Limits,
    fake::{Policy, Source},
};
use crate::sandbox::testing::Dir;

const NODE_URL: &str = "https://nodejs.org/dist/v24.12.0/node-v24.12.0-linux-x64.tar.gz";

fn have(program: &str) -> bool {
    Command::new(program)
        .arg("-V")
        .output()
        .is_ok_and(|o| o.status.success() || !o.stderr.is_empty())
}

enum Item<'a> {
    Dir(&'a str),
    File(&'a str, &'a str, u32),
    Link(&'a str, &'a str),
    Hard(&'a str, &'a str),
}

fn archive(items: &[Item<'_>]) -> Vec<u8> {
    let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default(),
    ));
    for item in items {
        let mut header = tar::Header::new_gnu();
        header.set_mtime(0);
        match item {
            Item::Dir(path) => {
                header.set_entry_type(tar::EntryType::Directory);
                header.set_mode(0o755);
                header.set_size(0);
                header.set_cksum();
                builder.append_data(&mut header, path, &[][..]).unwrap();
            }
            Item::File(path, body, mode) => {
                header.set_entry_type(tar::EntryType::Regular);
                header.set_mode(*mode);
                header.set_size(body.len() as u64);
                header.set_cksum();
                builder
                    .append_data(&mut header, path, body.as_bytes())
                    .unwrap();
            }
            Item::Link(path, target) | Item::Hard(path, target) => {
                header.set_entry_type(if matches!(item, Item::Link(..)) {
                    tar::EntryType::Symlink
                } else {
                    tar::EntryType::Link
                });
                header.set_mode(0o777);
                header.set_size(0);
                builder.append_link(&mut header, path, target).unwrap();
            }
        }
    }
    builder.into_inner().unwrap().finish().unwrap()
}

fn node_archive() -> Vec<u8> {
    archive(&[
        Item::Dir("node-v24.12.0-linux-x64/"),
        Item::Dir("node-v24.12.0-linux-x64/bin/"),
        Item::File(
            "node-v24.12.0-linux-x64/bin/node",
            "#!/bin/sh\necho v24.12.0\n",
            0o755,
        ),
        Item::File(
            "node-v24.12.0-linux-x64/lib/node_modules/npm/bin/npm-cli.js",
            "// npm\n",
            0o644,
        ),
        Item::Link(
            "node-v24.12.0-linux-x64/bin/npm",
            "../lib/node_modules/npm/bin/npm-cli.js",
        ),
    ])
}

fn node(bytes: &[u8]) -> Runtime {
    Runtime {
        artifact: Artifact {
            scope: "channel:C1".into(),
            kind: Kind::Runtime,
            name: "node".into(),
            version: "24.12.0".into(),
            platform: "linux-x64".into(),
            digest: Digest::of(Algorithm::Sha256, bytes),
            url: Some(NODE_URL.parse().unwrap()),
            max_bytes: 64 << 20,
        },
        format: Format::TarGz,
        layout: Layout::Strip(1),
        bin: vec!["bin".into()],
    }
}

fn selection(runtimes: Vec<Runtime>, lockfile: Option<Lockfile>) -> Selection {
    Selection {
        scope: "channel:C1".into(),
        platform: "linux-x64".into(),
        runtimes,
        missing: vec![Missing {
            tool: "rust".into(),
            version: Some("stable".into()),
            reason: "channel_not_approved",
        }],
        lockfile,
    }
}

fn package(source: &Source) -> Lockfile {
    let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default(),
    ));
    let body = br#"{"name":"left","version":"1.0.0"}"#;
    let mut header = tar::Header::new_gnu();
    header.set_size(body.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    builder
        .append_data(&mut header, "package/package.json", &body[..])
        .unwrap();
    let tgz = builder.into_inner().unwrap().finish().unwrap();
    let url = "https://registry.npmjs.org/left/-/left-1.0.0.tgz";
    source.serve(url, tgz.clone());
    let sri = format!(
        "sha512-{}",
        base64::engine::general_purpose::STANDARD.encode(Digest::of(Algorithm::Sha512, &tgz).bytes)
    );
    let bytes = serde_json::to_vec(&json!({
        "lockfileVersion": 3,
        "packages": {
            "": {"name": "app"},
            "node_modules/left": {"version": "1.0.0", "resolved": url, "integrity": sri},
            "node_modules/from-git": {"version": "1.0.0", "resolved": "git+https://github.com/a/b.git#1"},
        }
    }))
    .unwrap();
    Lockfile {
        sha256: Digest::of(Algorithm::Sha256, &bytes),
        bytes,
        registries: npm::Registries::default(),
    }
}

/// A file inside an ext4 image, read with `debugfs`.
fn read_image(image: &Path, path: &str) -> Option<String> {
    let out = Command::new("debugfs")
        .arg("-R")
        .arg(format!("cat {path}"))
        .arg(image)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn ready() -> bool {
    let ok = have("mke2fs") && have("debugfs");
    if !ok {
        eprintln!("mke2fs or debugfs is not installed; skipping the runtime disk build");
    }
    ok
}

#[tokio::test]
async fn a_cold_start_builds_the_disk_and_a_warm_start_reuses_it() {
    if !ready() {
        return;
    }
    let dir = Dir::new("toolset-warm");
    let cache = Cache::open(dir.0.join("cache"), Limits::default()).unwrap();
    let source = Source::default();
    let policy = Policy::open();
    let bytes = node_archive();
    source.serve(NODE_URL, bytes.clone());
    let lockfile = package(&source);

    let (toolset, inventory) = prepare(
        &cache,
        &Tools::default(),
        selection(vec![node(&bytes)], Some(lockfile)),
        policy.as_ref(),
        &source,
        Downloads::Allowed,
    )
    .await
    .unwrap();
    let toolset = toolset.expect("a disk");
    assert_eq!(
        inventory.runtimes,
        [Provided {
            tool: "node".into(),
            version: "24.12.0".into(),
            platform: "linux-x64".into(),
        }]
    );
    assert_eq!(inventory.missing[0].tool, "rust");
    let npm = inventory.npm.as_ref().unwrap();
    assert_eq!(npm.packages, 1);
    assert_eq!(npm.missing[0].path, "node_modules/from-git");
    assert_eq!(npm.missing[0].reason, npm::Reason::GitDependency);
    assert_eq!(source.fetches(), 2);

    let image = toolset.image();
    assert_eq!(
        read_image(image, "/installs/node/24.12.0/bin/node").unwrap(),
        "#!/bin/sh\necho v24.12.0\n"
    );
    assert!(
        read_image(image, "/mise/config.toml")
            .unwrap()
            .contains("node = \"24.12.0\"")
    );
    let listed = Command::new("debugfs")
        .args(["-R", "ls -p /npm/_cacache/content-v2/sha512"])
        .arg(image)
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&listed.stdout).lines().count() >= 3);
    let link = Command::new("debugfs")
        .args(["-R", "stat /installs/node/24.12.0/bin/npm"])
        .arg(image)
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&link.stdout).contains("../lib/node_modules/npm/bin/npm-cli.js")
    );

    let env: std::collections::HashMap<_, _> = toolset.env().into_iter().collect();
    assert_eq!(
        env["PATH"],
        format!("{GUEST_ROOT}/installs/node/24.12.0/bin:{BASE_PATH}")
    );
    assert_eq!(env["MISE_AUTO_INSTALL"], "0");
    assert_eq!(env["npm_config_cache"], format!("{GUEST_ROOT}/npm"));
    assert_eq!(env["npm_config_offline"], "true");
    let digest = toolset.digest().clone();
    drop(toolset);

    // A warm start with downloads off fetches and builds nothing.
    let lockfile = package(&source);
    let (warm, again) = prepare(
        &cache,
        &Tools::default(),
        selection(vec![node(&bytes)], Some(lockfile)),
        policy.as_ref(),
        &source,
        Downloads::Disabled,
    )
    .await
    .unwrap();
    assert_eq!(warm.unwrap().digest(), &digest);
    assert_eq!(again, inventory);
    assert_eq!(source.fetches(), 2);

    // The warm path reads only the disk: the archive itself is not needed.
    let archive = dir
        .0
        .join("cache/blobs/sha256")
        .join(Digest::of(Algorithm::Sha256, &bytes).hex());
    fs::set_permissions(&archive, fs::Permissions::from_mode(0o600)).unwrap();
    fs::remove_file(&archive).unwrap();
    let (warm, _) = prepare(
        &cache,
        &Tools::default(),
        selection(vec![node(&bytes)], Some(package(&source))),
        policy.as_ref(),
        &source,
        Downloads::Disabled,
    )
    .await
    .unwrap();
    assert_eq!(warm.unwrap().digest(), &digest);

    // A package whose approval was withdrawn is not served from the old
    // disk: the start falls back to a disk without it.
    policy.deny_names.lock().unwrap().push("left".into());
    let (narrower, inventory) = prepare(
        &cache,
        &Tools::default(),
        selection(vec![node(&bytes)], Some(package(&source))),
        policy.as_ref(),
        &source,
        Downloads::Allowed,
    )
    .await
    .unwrap();
    let narrower = narrower.unwrap();
    assert_ne!(narrower.digest(), &digest);
    let npm = inventory.npm.unwrap();
    assert_eq!(npm.packages, 0);
    assert!(
        npm.missing
            .iter()
            .any(|m| m.path == "node_modules/left" && m.detail == Some("not_authorized"))
    );
    assert!(!narrower.env().iter().any(|(k, _)| k == "npm_config_cache"));
}

#[tokio::test]
async fn a_tampered_disk_is_rebuilt_from_verified_archives() {
    if !ready() {
        return;
    }
    let dir = Dir::new("toolset-tamper");
    let cache = Cache::open(dir.0.join("cache"), Limits::default()).unwrap();
    let source = Source::default();
    let policy = Policy::open();
    let bytes = node_archive();
    source.serve(NODE_URL, bytes.clone());
    let (first, _) = prepare(
        &cache,
        &Tools::default(),
        selection(vec![node(&bytes)], None),
        policy.as_ref(),
        &source,
        Downloads::Allowed,
    )
    .await
    .unwrap();
    let path = first.unwrap().image().to_owned();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let mut data = fs::read(&path).unwrap();
    let at = data.len() / 2;
    data[at] ^= 0xff;
    fs::write(&path, data).unwrap();

    let (second, _) = prepare(
        &cache,
        &Tools::default(),
        selection(vec![node(&bytes)], None),
        policy.as_ref(),
        &source,
        Downloads::Disabled,
    )
    .await
    .unwrap();
    let second = second.unwrap();
    assert_eq!(
        Digest::of_file(Algorithm::Sha256, second.image()).unwrap(),
        *second.digest()
    );
    assert_eq!(source.fetches(), 1, "rebuilt from the cached archive");
}

#[tokio::test]
async fn missing_denied_and_revoked_runtimes_are_reported_and_left_out() {
    let dir = Dir::new("toolset-missing");
    let cache = Cache::open(dir.0.join("cache"), Limits::default()).unwrap();
    let source = Source::default();
    let policy = Policy::open();
    let bytes = node_archive();

    // Nothing selected: no disk, and the inventory says why.
    let (none, inventory) = prepare(
        &cache,
        &Tools::default(),
        selection(vec![node(&bytes)], None),
        policy.as_ref(),
        &source,
        Downloads::Disabled,
    )
    .await
    .unwrap();
    assert!(none.is_none());
    let reasons: Vec<_> = inventory
        .missing
        .iter()
        .map(|m| (m.tool.as_str(), m.reason))
        .collect();
    assert_eq!(
        reasons,
        [
            ("node", "downloads_disabled"),
            ("rust", "channel_not_approved")
        ]
    );

    // The source has no such version.
    let (none, inventory) = prepare(
        &cache,
        &Tools::default(),
        selection(vec![node(&bytes)], None),
        policy.as_ref(),
        &source,
        Downloads::Allowed,
    )
    .await
    .unwrap();
    assert!(none.is_none());
    assert_eq!(inventory.missing[0].reason, "version_unavailable");

    // The network rules refuse it.
    source.serve(NODE_URL, bytes.clone());
    source.deny(NODE_URL);
    let (_, inventory) = prepare(
        &cache,
        &Tools::default(),
        selection(vec![node(&bytes)], None),
        policy.as_ref(),
        &source,
        Downloads::Allowed,
    )
    .await
    .unwrap();
    assert_eq!(inventory.missing[0].reason, "download_denied");

    // Revoked: refused before the cache or the network is touched.
    policy.revoke();
    let (_, inventory) = prepare(
        &cache,
        &Tools::default(),
        selection(vec![node(&bytes)], None),
        policy.as_ref(),
        &source,
        Downloads::Allowed,
    )
    .await
    .unwrap();
    assert_eq!(inventory.missing[0].reason, "not_authorized");
}

#[tokio::test]
async fn a_selection_from_another_scope_or_platform_is_refused() {
    let dir = Dir::new("toolset-scope");
    let cache = Cache::open(dir.0.join("cache"), Limits::default()).unwrap();
    let source = Source::default();
    let bytes = node_archive();
    source.serve(NODE_URL, bytes.clone());
    let mut wrong_scope = node(&bytes);
    wrong_scope.artifact.scope = "channel:C2".into();
    let mut wrong_platform = node(&bytes);
    wrong_platform.artifact.name = "bun".into();
    wrong_platform.artifact.platform = "darwin-arm64".into();
    let mut bad_bin = node(&bytes);
    bad_bin.artifact.name = "deno".into();
    bad_bin.bin = vec!["../../etc".into()];
    let (none, inventory) = prepare(
        &cache,
        &Tools::default(),
        selection(vec![wrong_scope, wrong_platform, bad_bin], None),
        Policy::open().as_ref(),
        &source,
        Downloads::Allowed,
    )
    .await
    .unwrap();
    assert!(none.is_none());
    assert!(
        inventory
            .missing
            .iter()
            .filter(|m| m.tool != "rust")
            .all(|m| m.reason == "invalid_selection")
    );
    assert_eq!(source.fetches(), 0);
}

#[test]
fn an_xz_archive_unpacks_through_the_host_xz() {
    if !have("xz") {
        eprintln!("xz is not installed; skipping");
        return;
    }
    let dir = Dir::new("toolset-xz");
    let gz = node_archive();
    let mut plain = Vec::new();
    std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&gz[..]), &mut plain).unwrap();
    let archive = dir.0.join("node.tar");
    fs::write(&archive, &plain).unwrap();
    assert!(
        Command::new("xz")
            .arg("-z")
            .arg(&archive)
            .status()
            .unwrap()
            .success()
    );
    let root = dir.0.join("root");
    fs::create_dir(&root).unwrap();
    unpack_xz(
        Path::new("xz"),
        &dir.0.join("node.tar.xz"),
        &root,
        Layout::Strip(1),
    )
    .unwrap();
    assert!(root.join("bin/node").exists());
    assert_eq!(
        fs::read_link(root.join("bin/npm")).unwrap(),
        PathBuf::from("../lib/node_modules/npm/bin/npm-cli.js")
    );
    // A corrupt stream is refused.
    let bad = dir.0.join("bad.tar.xz");
    fs::write(&bad, b"not xz").unwrap();
    let other = dir.0.join("other");
    fs::create_dir(&other).unwrap();
    assert!(unpack_xz(Path::new("xz"), &bad, &other, Layout::Strip(1)).is_err());
}

#[test]
fn unpacking_refuses_anything_that_leaves_the_root() {
    let dir = Dir::new("toolset-unpack");
    let cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "link out",
            archive(&[Item::Link("a/escape", "../../outside")]),
        ),
        (
            "absolute link",
            archive(&[Item::Link("a/abs", "/etc/passwd")]),
        ),
        (
            "hard link",
            archive(&[Item::File("a/x", "x", 0o644), Item::Hard("a/y", "a/x")]),
        ),
        (
            "write through a link",
            archive(&[Item::Link("a/dir", "."), Item::File("a/dir/x", "x", 0o644)]),
        ),
    ];
    for (name, bytes) in cases {
        let root = dir.0.join(name.replace(' ', "-"));
        fs::create_dir(&root).unwrap();
        let reader = flate2::read::GzDecoder::new(&bytes[..]);
        assert!(
            unpack(reader, &root, Layout::Strip(1)).is_err(),
            "{name} was accepted"
        );
    }
    // A traversal path is refused by the path check.
    let strip = Layout::Strip(1);
    assert!(strip.map(Path::new("a/../../x")).is_err());
    assert!(Layout::Strip(0).map(Path::new("/abs")).is_err());
    assert_eq!(strip.map(Path::new("top")).unwrap(), None);
    assert_eq!(
        strip.map(Path::new("./top/bin/node")).unwrap(),
        Some(PathBuf::from("bin/node"))
    );
    // A Rust distribution merges its components and leaves out the docs.
    let rust = |path: &str| {
        Layout::RustDist
            .map(Path::new(&format!(
                "rust-1.92.0-x86_64-unknown-linux-gnu/{path}"
            )))
            .unwrap()
    };
    assert_eq!(rust("install.sh"), None);
    assert_eq!(rust("rustc/manifest.in"), None);
    assert_eq!(rust("rustc/bin/rustc"), Some(PathBuf::from("bin/rustc")));
    assert_eq!(
        rust("rust-std-x86_64-unknown-linux-gnu/lib/rustlib/x/lib/libstd.rlib"),
        Some(PathBuf::from("lib/rustlib/x/lib/libstd.rlib"))
    );
    assert_eq!(rust("rust-docs/share/doc/x.html"), None);
    assert!(link_stays_inside(
        Path::new("bin/npm"),
        Path::new("../lib/npm.js")
    ));
    assert!(!link_stays_inside(
        Path::new("bin/npm"),
        Path::new("../../x")
    ));
}

#[test]
fn a_resolved_plan_becomes_a_selection() {
    use crate::sandbox::runtimes::{
        Origin, Reason as Why, Rejected, Request, Tool, Unreadable,
        resolve::{Digest as Published, Plan, Resolved},
    };
    let resolved = |tool, version: &str, url: &str, digest| Resolved {
        tool,
        request: Request::Latest,
        origin: Origin::Repository,
        version: version.into(),
        platform: "linux-x64",
        url: url.into(),
        digest,
    };
    let plan = Plan {
        runtimes: vec![
            resolved(
                Tool::Node,
                "24.12.0",
                "https://nodejs.org/dist/v24.12.0/node-v24.12.0-linux-x64.tar.xz",
                Published::Sha256("ab".repeat(32)),
            ),
            resolved(
                Tool::Bun,
                "1.3.14",
                "https://registry.npmjs.org/@oven/bun-linux-x64/-/bun-linux-x64-1.3.14.tgz",
                Published::Sha512("cd".repeat(64)),
            ),
            resolved(
                Tool::Rust,
                "1.92.0",
                "https://static.rust-lang.org/dist/rust-1.92.0-x86_64-unknown-linux-gnu.tar.xz",
                Published::Sha256("short".into()),
            ),
        ],
        rejected: vec![Rejected {
            tool: "python".into(),
            origin: Origin::Repository,
            reason: Why::NotApproved,
        }],
        excluded: vec![],
        unreadable: Some(Unreadable::Malformed),
    };
    let selection = Selection::from_plan("channel:C1", &plan);
    assert_eq!(selection.platform, "linux-x64");
    let shape: Vec<_> = selection
        .runtimes
        .iter()
        .map(|r| {
            (
                r.artifact.name.as_str(),
                r.format,
                r.layout,
                r.artifact.digest.algorithm,
            )
        })
        .collect();
    assert_eq!(
        shape,
        [
            ("node", Format::TarXz, Layout::Strip(1), Algorithm::Sha256),
            ("bun", Format::TarGz, Layout::Strip(1), Algorithm::Sha512),
        ]
    );
    assert!(
        selection
            .runtimes
            .iter()
            .all(|r| r.artifact.scope == "channel:C1")
    );
    let missing: Vec<_> = selection
        .missing
        .iter()
        .map(|m| (m.tool.as_str(), m.reason))
        .collect();
    assert_eq!(
        missing,
        [
            ("rust", "invalid_selection"),
            ("python", "not_approved"),
            ("mise.toml", "mise_toml_malformed"),
        ]
    );
}
