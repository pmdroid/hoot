use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    sync::Arc,
    time::Duration,
};

use super::fake::{Policy, Source};
use super::*;
use crate::sandbox::testing::Dir;

fn node(scope: &str, bytes: &[u8]) -> Artifact {
    Artifact {
        scope: scope.into(),
        kind: Kind::Runtime,
        name: "node".into(),
        version: "24.12.0".into(),
        platform: "linux-x64".into(),
        digest: Digest::of(Algorithm::Sha256, bytes),
        url: Some(
            "https://nodejs.org/dist/v24.12.0/node-v24.12.0-linux-x64.tar.gz"
                .parse()
                .unwrap(),
        ),
        max_bytes: 1 << 20,
    }
}

fn cache(dir: &Dir, limits: Limits) -> Cache {
    Cache::open(dir.0.join("cache"), limits).unwrap()
}

fn serve(source: &Source, artifact: &Artifact, bytes: &[u8]) {
    source.serve(artifact.url.as_ref().unwrap().as_str(), bytes.to_vec());
}

#[tokio::test]
async fn cold_then_warm_start_downloads_once() {
    let dir = Dir::new("cache-warm");
    let cache = cache(&dir, Limits::default());
    let source = Source::default();
    let policy = Policy::open();
    let artifact = node("channel:C1", b"node archive");
    serve(&source, &artifact, b"node archive");

    let cold = cache
        .get(&artifact, policy.as_ref(), &source, Downloads::Allowed)
        .await
        .unwrap();
    assert_eq!(fs::read(cold.path()).unwrap(), b"node archive");
    assert_eq!(source.fetches(), 1);
    let mode = fs::metadata(cold.path()).unwrap().mode() & 0o777;
    assert_eq!(mode, 0o400, "a stored file is read-only");
    assert_eq!(
        fs::metadata(dir.0.join("cache")).unwrap().mode() & 0o777,
        0o700
    );

    // A warm start, even with downloads disabled, is served from the disk.
    let warm = cache
        .get(&artifact, policy.as_ref(), &source, Downloads::Disabled)
        .await
        .unwrap();
    assert_eq!(warm.digest(), cold.digest());
    assert_eq!(source.fetches(), 1);

    // A new process finds the same entry.
    drop((cold, warm));
    let reopened = Cache::open(dir.0.join("cache"), Limits::default()).unwrap();
    reopened
        .get(&artifact, policy.as_ref(), &source, Downloads::Disabled)
        .await
        .unwrap();
    assert_eq!(source.fetches(), 1);
}

#[tokio::test]
async fn downloads_disabled_miss_is_refused_without_a_fetch() {
    let dir = Dir::new("cache-offline");
    let cache = cache(&dir, Limits::default());
    let source = Source::default();
    let artifact = node("channel:C1", b"node archive");
    serve(&source, &artifact, b"node archive");
    let miss = cache
        .get(
            &artifact,
            Policy::open().as_ref(),
            &source,
            Downloads::Disabled,
        )
        .await
        .unwrap_err();
    assert_eq!(miss, Miss::DownloadsDisabled);
    assert_eq!(source.fetches(), 0);
}

#[tokio::test]
async fn an_unauthorized_or_revoked_artifact_is_never_served() {
    let dir = Dir::new("cache-revoke");
    let cache = cache(&dir, Limits::default());
    let source = Source::default();
    let policy = Policy::open();
    let artifact = node("channel:C1", b"node archive");
    serve(&source, &artifact, b"node archive");
    cache
        .get(&artifact, policy.as_ref(), &source, Downloads::Allowed)
        .await
        .unwrap();

    policy.revoke();
    for downloads in [Downloads::Allowed, Downloads::Disabled] {
        let miss = cache
            .get(&artifact, policy.as_ref(), &source, downloads)
            .await
            .unwrap_err();
        assert_eq!(miss, Miss::NotAuthorized);
    }
    assert_eq!(source.fetches(), 1);
}

#[tokio::test]
async fn another_scope_never_uses_an_entry_it_did_not_approve() {
    let dir = Dir::new("cache-scope");
    let cache = cache(&dir, Limits::default());
    let source = Source::default();
    let policy = Policy::open();
    let one = node("channel:C1", b"node archive");
    serve(&source, &one, b"node archive");
    cache
        .get(&one, policy.as_ref(), &source, Downloads::Allowed)
        .await
        .unwrap();
    let other = node("channel:C2", b"node archive");
    assert_ne!(one.key(), other.key());
    let miss = cache
        .get(&other, policy.as_ref(), &source, Downloads::Disabled)
        .await
        .unwrap_err();
    assert_eq!(
        miss,
        Miss::DownloadsDisabled,
        "no entry for the other scope"
    );

    // Approved there too, the same bytes are reused without a second fetch.
    cache
        .get(&other, policy.as_ref(), &source, Downloads::Allowed)
        .await
        .unwrap();
    assert_eq!(source.fetches(), 1);
}

#[tokio::test]
async fn a_changed_file_at_rest_is_detected_on_the_next_use() {
    let dir = Dir::new("cache-tamper");
    let cache = cache(&dir, Limits::default());
    let source = Source::default();
    let policy = Policy::open();
    let artifact = node("channel:C1", b"node archive");
    serve(&source, &artifact, b"node archive");
    let entry = cache
        .get(&artifact, policy.as_ref(), &source, Downloads::Allowed)
        .await
        .unwrap();
    let path = entry.path().to_owned();
    drop(entry);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&path, b"node archive, changed").unwrap();

    let miss = cache
        .get(&artifact, policy.as_ref(), &source, Downloads::Disabled)
        .await
        .unwrap_err();
    assert_eq!(miss, Miss::DownloadsDisabled, "the changed file is gone");
    assert!(!path.exists());

    let fresh = cache
        .get(&artifact, policy.as_ref(), &source, Downloads::Allowed)
        .await
        .unwrap();
    assert_eq!(fs::read(fresh.path()).unwrap(), b"node archive");
    assert_eq!(source.fetches(), 2);
}

#[tokio::test]
async fn a_download_that_does_not_match_its_digest_is_discarded() {
    let dir = Dir::new("cache-mismatch");
    let cache = cache(&dir, Limits::default());
    let source = Source::default();
    let artifact = node("channel:C1", b"node archive");
    serve(&source, &artifact, b"something else");
    let miss = cache
        .get(
            &artifact,
            Policy::open().as_ref(),
            &source,
            Downloads::Allowed,
        )
        .await
        .unwrap_err();
    assert_eq!(miss, Miss::DigestMismatch);
    assert_eq!(fs::read_dir(dir.0.join("cache/tmp")).unwrap().count(), 0);
    assert_eq!(
        fs::read_dir(dir.0.join("cache/entries")).unwrap().count(),
        0
    );
}

#[tokio::test]
async fn a_missing_version_or_a_denied_download_is_reported() {
    let dir = Dir::new("cache-missing");
    let cache = cache(&dir, Limits::default());
    let source = Source::default();
    let policy = Policy::open();
    let missing = node("channel:C1", b"never published");
    let miss = cache
        .get(&missing, policy.as_ref(), &source, Downloads::Allowed)
        .await
        .unwrap_err();
    assert_eq!(miss, Miss::Unavailable);
    assert_eq!(miss.reason(), "version_unavailable");

    let denied = node("channel:C1", b"node archive");
    serve(&source, &denied, b"node archive");
    source.deny(denied.url.as_ref().unwrap().as_str());
    let miss = cache
        .get(&denied, policy.as_ref(), &source, Downloads::Allowed)
        .await
        .unwrap_err();
    assert_eq!(miss, Miss::DownloadDenied);
}

#[tokio::test]
async fn an_oversized_download_stops_at_its_limit() {
    let dir = Dir::new("cache-large");
    let cache = cache(&dir, Limits::default());
    let source = Source::default();
    let big = vec![7u8; 64 * 1024];
    let mut artifact = node("channel:C1", &big);
    artifact.max_bytes = 16 * 1024;
    serve(&source, &artifact, &big);
    let miss = cache
        .get(
            &artifact,
            Policy::open().as_ref(),
            &source,
            Downloads::Allowed,
        )
        .await
        .unwrap_err();
    assert_eq!(miss, Miss::TooLarge);
    assert_eq!(fs::read_dir(dir.0.join("cache/tmp")).unwrap().count(), 0);
}

#[tokio::test]
async fn invalid_fields_are_refused() {
    let dir = Dir::new("cache-invalid");
    let cache = cache(&dir, Limits::default());
    let source = Source::default();
    for change in [
        |a: &mut Artifact| a.version = "^24".into(),
        |a: &mut Artifact| a.name = "../node".into(),
        |a: &mut Artifact| a.platform = String::new(),
        |a: &mut Artifact| a.scope = "a b".into(),
    ] {
        let mut artifact = node("channel:C1", b"x");
        change(&mut artifact);
        let miss = cache
            .get(
                &artifact,
                Policy::open().as_ref(),
                &source,
                Downloads::Allowed,
            )
            .await
            .unwrap_err();
        assert_eq!(miss, Miss::Invalid, "{artifact:?}");
    }
    assert_eq!(source.fetches(), 0);
}

#[tokio::test]
async fn downloads_are_bounded_and_one_digest_is_fetched_once() {
    let dir = Dir::new("cache-flight");
    let limits = Limits {
        max_downloads: 2,
        ..Limits::default()
    };
    let cache = Arc::new(cache(&dir, limits));
    let source = Arc::new(Source::default());
    *source.delay.lock().unwrap() = Duration::from_millis(50);
    let policy = Policy::open();
    let mut artifacts = Vec::new();
    for i in 0..6 {
        let bytes = format!("archive {i}").into_bytes();
        let mut artifact = node("channel:C1", &bytes);
        artifact.version = format!("24.{i}.0");
        artifact.url = Some(
            format!("https://nodejs.org/dist/{i}.tar.gz")
                .parse()
                .unwrap(),
        );
        serve(&source, &artifact, &bytes);
        artifacts.push(artifact);
    }
    // The same artifact twice more, at the same time.
    artifacts.push(artifacts[0].clone());
    artifacts.push(artifacts[0].clone());
    let mut tasks = Vec::new();
    for artifact in artifacts {
        let (cache, source, policy) = (cache.clone(), source.clone(), policy.clone());
        tasks.push(tokio::spawn(async move {
            cache
                .get(
                    &artifact,
                    policy.as_ref(),
                    source.as_ref(),
                    Downloads::Allowed,
                )
                .await
                .map(|_| ())
        }));
    }
    for task in tasks {
        task.await.unwrap().unwrap();
    }
    assert_eq!(source.fetches(), 6);
    assert!(source.peak.load(std::sync::atomic::Ordering::SeqCst) <= 2);
}

#[tokio::test]
async fn unused_entries_expire_and_the_least_recently_used_make_room() {
    let dir = Dir::new("cache-evict");
    let limits = Limits {
        max_bytes: 40 * 1024,
        max_entry_bytes: 16 * 1024,
        max_downloads: 2,
        retention: Duration::from_secs(3600),
    };
    let cache = cache(&dir, limits);
    let source = Source::default();
    let policy = Policy::open();
    let make = |i: u8| {
        let bytes = vec![i; 15 * 1024];
        let mut artifact = node("channel:C1", &bytes);
        artifact.version = format!("24.{i}.0");
        artifact.url = Some(
            format!("https://nodejs.org/dist/{i}.tar.gz")
                .parse()
                .unwrap(),
        );
        serve(&source, &artifact, &bytes);
        artifact
    };
    let (a, b, c) = (make(1), make(2), make(3));
    for artifact in [&a, &b] {
        cache
            .get(artifact, policy.as_ref(), &source, Downloads::Allowed)
            .await
            .unwrap();
    }
    // `a` was used last, so `b` makes room for `c`.
    cache.age(&b, 60);
    cache
        .get(&a, policy.as_ref(), &source, Downloads::Disabled)
        .await
        .unwrap();
    cache
        .get(&c, policy.as_ref(), &source, Downloads::Allowed)
        .await
        .unwrap();
    assert!(cache.usage() <= limits.max_bytes);
    assert_eq!(
        cache
            .get(&b, policy.as_ref(), &source, Downloads::Disabled)
            .await
            .unwrap_err(),
        Miss::DownloadsDisabled
    );
    cache
        .get(&a, policy.as_ref(), &source, Downloads::Disabled)
        .await
        .unwrap();

    // Past the retention period, an entry nobody holds is removed.
    cache.age(&c, 7200);
    cache.prune();
    assert_eq!(
        cache
            .get(&c, policy.as_ref(), &source, Downloads::Disabled)
            .await
            .unwrap_err(),
        Miss::DownloadsDisabled
    );
}

#[tokio::test]
async fn a_held_entry_is_not_evicted_and_a_too_large_one_is_refused() {
    let dir = Dir::new("cache-held");
    let limits = Limits {
        max_bytes: 20 * 1024,
        max_entry_bytes: 16 * 1024,
        max_downloads: 2,
        retention: Duration::from_secs(3600),
    };
    let cache = cache(&dir, limits);
    let source = Source::default();
    let policy = Policy::open();
    let one = vec![1u8; 15 * 1024];
    let mut a = node("channel:C1", &one);
    a.url = Some("https://nodejs.org/dist/a.tar.gz".parse().unwrap());
    serve(&source, &a, &one);
    let two = vec![2u8; 15 * 1024];
    let mut b = node("channel:C1", &two);
    b.version = "24.13.0".into();
    b.url = Some("https://nodejs.org/dist/b.tar.gz".parse().unwrap());
    serve(&source, &b, &two);

    let held = cache
        .get(&a, policy.as_ref(), &source, Downloads::Allowed)
        .await
        .unwrap();
    let miss = cache
        .get(&b, policy.as_ref(), &source, Downloads::Allowed)
        .await
        .unwrap_err();
    assert_eq!(miss, Miss::CacheFull);
    assert!(held.path().exists());
    drop(held);
    cache
        .get(&b, policy.as_ref(), &source, Downloads::Allowed)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_cache_directory_others_can_enter_is_refused() {
    let dir = Dir::new("cache-perms");
    let root = dir.0.join("open");
    fs::create_dir(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(Cache::open(&root, Limits::default()).is_err());
    assert!(Cache::open("relative/cache", Limits::default()).is_err());
}

#[test]
fn digests_parse_strictly() {
    assert!(Digest::sha256_hex(&"ab".repeat(32)).is_some());
    assert!(Digest::sha256_hex(&"ab".repeat(31)).is_none());
    assert!(Digest::sha256_hex(&"zz".repeat(32)).is_none());
    let sri = "sha512-41Cifkg6e8TylSpdtTpeLVMqvSBEVzTttHvERD741+pnZ8ANv0004MRL43QKPDlK9cGvNp6NZWZUBlbGXYxxng==";
    assert_eq!(Digest::from_sri(sri).unwrap().algorithm, Algorithm::Sha512);
    assert!(Digest::from_sri("sha1-abc=").is_none());
    assert!(Digest::from_sri(&format!("{sri} {sri}")).is_none());
}

#[test]
fn limits_come_from_the_environment_within_bounds() {
    let env = |name: &str| match name {
        "HOOT_SANDBOX_CACHE_GIB" => Some("4".into()),
        "HOOT_SANDBOX_CACHE_DOWNLOADS" => Some("99".into()),
        "HOOT_SANDBOX_CACHE_RETENTION_DAYS" => Some("3".into()),
        _ => None,
    };
    let limits = Limits::from_env(env);
    assert_eq!(limits.max_bytes, 4 << 30);
    assert_eq!(limits.max_entry_bytes, 2 << 30);
    assert_eq!(limits.max_downloads, 2, "out of range keeps the default");
    assert_eq!(limits.retention, Duration::from_secs(3 * 24 * 3600));
}
