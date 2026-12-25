use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

use base64::Engine;
use serde_json::json;

use super::*;
use crate::sandbox::cache::{
    Algorithm, Cache, Downloads, Limits,
    fake::{Policy, Source},
};
use crate::sandbox::testing::Dir;

/// A gzipped npm tarball with one `package/package.json` (and an index).
fn tarball(name: &str, version: &str) -> Vec<u8> {
    let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default(),
    ));
    for (path, body) in [
        (
            "package/package.json",
            json!({"name": name, "version": version, "main": "index.js"}).to_string(),
        ),
        (
            "package/index.js",
            format!("module.exports = {:?};\n", format!("{name}@{version}")),
        ),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(0);
        header.set_cksum();
        builder
            .append_data(&mut header, path, body.as_bytes())
            .unwrap();
    }
    builder.into_inner().unwrap().finish().unwrap()
}

fn sri(bytes: &[u8]) -> String {
    let digest = Digest::of(Algorithm::Sha512, bytes);
    format!(
        "sha512-{}",
        base64::engine::general_purpose::STANDARD.encode(digest.bytes)
    )
}

fn url(name: &str, version: &str) -> String {
    let base = name.rsplit('/').next().unwrap();
    format!("https://registry.npmjs.org/{name}/-/{base}-{version}.tgz")
}

struct Project {
    lock: Vec<u8>,
    sha256: Digest,
    source: Source,
}

/// A lockfile for `left`, `@hoot/right` and a nested copy of `left`, each
/// served by the fake registry.
fn project(extra: serde_json::Map<String, Value>) -> Project {
    let source = Source::default();
    let mut packages = serde_json::Map::new();
    packages.insert(
        String::new(),
        json!({"name": "app", "version": "1.0.0",
               "dependencies": {"left": "1.0.0", "@hoot/right": "2.0.0"}}),
    );
    for (path, name, version) in [
        ("node_modules/left", "left", "1.0.0"),
        ("node_modules/@hoot/right", "@hoot/right", "2.0.0"),
        (
            "node_modules/@hoot/right/node_modules/left",
            "left",
            "0.9.0",
        ),
    ] {
        let bytes = tarball(name, version);
        packages.insert(
            path.into(),
            json!({"version": version, "resolved": url(name, version), "integrity": sri(&bytes)}),
        );
        source.serve(&url(name, version), bytes);
    }
    packages.insert(
        "node_modules/@hoot/right".into(),
        json!({"version": "2.0.0", "resolved": url("@hoot/right", "2.0.0"),
               "integrity": sri(&tarball("@hoot/right", "2.0.0")),
               "dependencies": {"left": "0.9.0"}}),
    );
    packages.extend(extra);
    let lock = serde_json::to_vec_pretty(&json!({
        "name": "app", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
        "packages": packages,
    }))
    .unwrap();
    let sha256 = Digest::of(Algorithm::Sha256, &lock);
    Project {
        lock,
        sha256,
        source,
    }
}

fn plan(project: &Project) -> Result<Plan, Refusal> {
    verify(
        Approved {
            bytes: &project.lock,
            sha256: &project.sha256,
        },
        &Registries::default(),
    )
}

fn reasons(plan: &Plan) -> Vec<(&str, Reason)> {
    plan.rejected
        .iter()
        .map(|r| (r.path.as_str(), r.reason))
        .collect()
}

#[test]
fn a_clean_lockfile_accepts_every_registry_package() {
    let project = project(Default::default());
    let plan = plan(&project).unwrap();
    assert!(plan.rejected.is_empty(), "{:?}", plan.rejected);
    let names: Vec<_> = plan
        .packages
        .iter()
        .map(|p| (p.name.as_str(), p.version.as_str()))
        .collect();
    assert_eq!(
        names,
        [
            ("@hoot/right", "2.0.0"),
            ("left", "0.9.0"),
            ("left", "1.0.0")
        ]
    );
}

#[test]
fn a_lockfile_that_differs_from_its_pin_is_refused_whole() {
    let mut project = project(Default::default());
    project.lock.extend_from_slice(b"\n");
    assert_eq!(plan(&project).unwrap_err(), Refusal::LockfileChanged);

    let old = br#"{"lockfileVersion":1,"dependencies":{}}"#;
    let refused = verify(
        Approved {
            bytes: old,
            sha256: &Digest::of(Algorithm::Sha256, old),
        },
        &Registries::default(),
    );
    assert_eq!(refused.unwrap_err(), Refusal::LockfileVersionUnsupported);
}

#[test]
fn unsafe_entries_are_left_out_with_their_reason() {
    let good = sri(b"x");
    let mut extra = serde_json::Map::new();
    for (path, entry) in [
        (
            "node_modules/no-integrity",
            json!({"version": "1.0.0", "resolved": url("no-integrity", "1.0.0")}),
        ),
        (
            "node_modules/weak",
            json!({"version": "1.0.0", "resolved": url("weak", "1.0.0"), "integrity": "sha1-abcdefghijklmnopqrstuvwxyzA="}),
        ),
        (
            "node_modules/from-git",
            json!({"version": "git+ssh://git@github.com/a/b.git#0123", "resolved": "git+ssh://git@github.com/a/b.git#0123"}),
        ),
        (
            "node_modules/from-github",
            json!({"version": "1.0.0", "resolved": "https://codeload.github.com/a/b/tar.gz/0123", "integrity": good}),
        ),
        (
            "node_modules/local",
            json!({"version": "1.0.0", "resolved": "file:../vendor/local.tgz", "integrity": good}),
        ),
        (
            "node_modules/other-registry",
            json!({"version": "1.0.0", "resolved": "https://registry.example.com/other-registry/-/other-registry-1.0.0.tgz", "integrity": good}),
        ),
        (
            "node_modules/plain-http",
            json!({"version": "1.0.0", "resolved": "http://registry.npmjs.org/plain-http/-/plain-http-1.0.0.tgz", "integrity": good}),
        ),
        (
            "node_modules/renamed",
            json!({"version": "1.0.0", "resolved": url("evil", "1.0.0"), "integrity": good}),
        ),
        (
            "node_modules/version-swap",
            json!({"version": "1.0.0", "resolved": url("version-swap", "6.6.6"), "integrity": good}),
        ),
        (
            "node_modules/query",
            json!({"version": "1.0.0", "resolved": format!("{}?x=1", url("query", "1.0.0")), "integrity": good}),
        ),
        (
            "node_modules/creds",
            json!({"version": "1.0.0", "resolved": "https://u:p@registry.npmjs.org/creds/-/creds-1.0.0.tgz", "integrity": good}),
        ),
        (
            "node_modules/range",
            json!({"version": "^1.0.0", "resolved": url("range", "^1.0.0"), "integrity": good}),
        ),
        (
            "node_modules/Upper",
            json!({"version": "1.0.0", "resolved": url("Upper", "1.0.0"), "integrity": good}),
        ),
        (
            "node_modules/link-out",
            json!({"link": true, "resolved": "../outside"}),
        ),
    ] {
        extra.insert(path.into(), entry);
    }
    // Allowed without a fetch: a workspace link inside the project, a
    // bundled package and the workspace package itself.
    extra.insert(
        "node_modules/ws".into(),
        json!({"link": true, "resolved": "packages/ws"}),
    );
    extra.insert(
        "packages/ws".into(),
        json!({"name": "ws", "version": "0.0.0"}),
    );
    extra.insert(
        "node_modules/@hoot/right/node_modules/bundled".into(),
        json!({"version": "1.0.0", "inBundle": true}),
    );
    // An alias installs the real package under another name.
    let real = tarball("real", "3.0.0");
    extra.insert(
        "node_modules/alias".into(),
        json!({"name": "real", "version": "3.0.0", "resolved": url("real", "3.0.0"), "integrity": sri(&real)}),
    );
    let project = project(extra);
    let plan = plan(&project).unwrap();
    assert_eq!(
        reasons(&plan),
        [
            ("node_modules/Upper", Reason::InvalidEntry),
            ("node_modules/creds", Reason::AlteredUrl),
            ("node_modules/from-git", Reason::GitDependency),
            ("node_modules/from-github", Reason::GitDependency),
            ("node_modules/link-out", Reason::LocalDependency),
            ("node_modules/local", Reason::LocalDependency),
            ("node_modules/no-integrity", Reason::MissingIntegrity),
            ("node_modules/other-registry", Reason::UnapprovedRegistry),
            ("node_modules/plain-http", Reason::UnapprovedRegistry),
            ("node_modules/query", Reason::AlteredUrl),
            ("node_modules/range", Reason::InvalidEntry),
            ("node_modules/renamed", Reason::AlteredUrl),
            ("node_modules/version-swap", Reason::AlteredUrl),
            ("node_modules/weak", Reason::UnsupportedIntegrity),
        ]
    );
    assert!(
        plan.packages
            .iter()
            .any(|p| p.path == "node_modules/alias" && p.name == "real")
    );
    assert_eq!(plan.packages.len(), 4);
}

#[test]
fn another_approved_registry_must_serve_its_own_tarball_path() {
    let registries =
        Registries::new(["https://npm.example.com/repo/npm".parse().unwrap()]).unwrap();
    let ok: Url = "https://npm.example.com/repo/npm/@a/b/-/b-1.0.0.tgz"
        .parse()
        .unwrap();
    assert_eq!(registries.check(&ok, "@a/b", "1.0.0"), Ok(()));
    let outside: Url = "https://npm.example.com/other/@a/b/-/b-1.0.0.tgz"
        .parse()
        .unwrap();
    assert_eq!(
        registries.check(&outside, "@a/b", "1.0.0"),
        Err(Reason::UnapprovedRegistry)
    );
    let npmjs: Url = url("@a/b", "1.0.0").parse().unwrap();
    assert_eq!(
        registries.check(&npmjs, "@a/b", "1.0.0"),
        Err(Reason::UnapprovedRegistry)
    );
    assert!(Registries::new(["http://npm.example.com/".parse().unwrap()]).is_none());
    assert!(Registries::new(["https://u:p@npm.example.com/".parse().unwrap()]).is_none());
}

#[tokio::test]
async fn provisioning_checks_each_tarball_and_reports_what_is_missing() {
    let dir = Dir::new("npm-provision");
    let cache = Cache::open(dir.0.join("cache"), Limits::default()).unwrap();
    let project = project(Default::default());
    // One tarball changed upstream since the lockfile was approved.
    project
        .source
        .serve(&url("left", "0.9.0"), tarball("left", "0.9.1"));
    let policy = Policy::open();
    let plan = plan(&project).unwrap();
    let got = provision(
        &cache,
        "channel:C1",
        plan.clone(),
        policy.as_ref(),
        &project.source,
        Downloads::Allowed,
    )
    .await;
    assert_eq!(got.entries.len(), 2);
    assert_eq!(
        got.rejected,
        [Rejected {
            path: "node_modules/@hoot/right/node_modules/left".into(),
            reason: Reason::Unavailable,
            detail: Some("digest_mismatch"),
        }]
    );

    // Warm, with downloads off: the two verified tarballs come from the
    // cache, the third is still missing, and nothing is fetched.
    let before = project.source.fetches();
    let warm = provision(
        &cache,
        "channel:C1",
        plan,
        policy.as_ref(),
        &project.source,
        Downloads::Disabled,
    )
    .await;
    assert_eq!(warm.entries.len(), 2);
    assert_eq!(warm.rejected[0].detail, Some("downloads_disabled"));
    assert_eq!(project.source.fetches(), before);
}

fn npm() -> Option<&'static str> {
    Command::new("npm")
        .arg("--version")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|_| "npm")
}

fn npm_ci(project: &Path, cache: &Path) -> std::process::Output {
    // What the guest runs, here with scripts off: the host never runs a
    // package's scripts, and this test stands in for the guest.
    Command::new("npm")
        .args([
            "ci",
            "--offline",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ])
        .arg("--cache")
        .arg(cache)
        .arg("--logs-dir")
        .arg(project.join(".npm-logs"))
        .env("npm_config_update_notifier", "false")
        .env("npm_config_registry", "https://registry.npmjs.org/")
        .current_dir(project)
        .output()
        .unwrap()
}

fn lock_read_only(dir: &Path) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        if entry.file_type().unwrap().is_dir() {
            lock_read_only(&entry.path());
        }
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).unwrap();
}

fn unlock(dir: &Path) {
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            unlock(&entry.path());
        }
    }
}

#[tokio::test]
async fn offline_npm_ci_installs_only_verified_packages() {
    if npm().is_none() {
        eprintln!("npm is not installed; skipping the offline npm ci check");
        return;
    }
    let dir = Dir::new("npm-ci");
    let cache = Cache::open(dir.0.join("cache"), Limits::default()).unwrap();
    let project = project(Default::default());
    let plan = plan(&project).unwrap();
    let got = provision(
        &cache,
        "channel:C1",
        plan,
        Policy::open().as_ref(),
        &project.source,
        Downloads::Allowed,
    )
    .await;
    assert!(got.rejected.is_empty());
    let offline = dir.0.join("npm-cache");
    write_cache(&offline, &got.entries).unwrap();
    lock_read_only(&offline);

    let app = dir.0.join("app");
    fs::create_dir(&app).unwrap();
    fs::write(
        app.join("package.json"),
        json!({"name": "app", "version": "1.0.0",
               "dependencies": {"left": "1.0.0", "@hoot/right": "2.0.0"}})
        .to_string(),
    )
    .unwrap();
    fs::write(app.join("package-lock.json"), &project.lock).unwrap();
    let out = npm_ci(&app, &offline);
    assert!(
        out.status.success(),
        "npm ci failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let nested = app.join("node_modules/@hoot/right/node_modules/left/package.json");
    assert!(fs::read_to_string(nested).unwrap().contains("0.9.0"));
    assert!(app.join("node_modules/left/index.js").exists());

    // Without one verified tarball, npm ci fails offline and installs
    // nothing from elsewhere.
    let partial = dir.0.join("npm-cache-partial");
    let some: Vec<_> = got
        .entries
        .into_iter()
        .filter(|(p, _)| p.version != "0.9.0")
        .collect();
    write_cache(&partial, &some).unwrap();
    fs::remove_dir_all(app.join("node_modules")).unwrap();
    let out = npm_ci(&app, &partial);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("ENOTCACHED") || stderr.contains("offline"),
        "{stderr}"
    );
    unlock(&offline);
}
