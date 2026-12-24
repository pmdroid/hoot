use super::*;
use crate::tools::{RepoFile, RepoFindFiles, RepoSearch};
use std::sync::atomic::{AtomicUsize, Ordering};

fn file() -> Read {
    Read::File(RepoFile {
        repository: "owner/private".into(),
        path: "src/example.rs".into(),
        start_line: 1,
        end_line: None,
    })
}

fn snapshot(commit: String) -> Snapshot {
    let text = format!("first\nlet version = \"{commit}\";\n");
    Snapshot {
        commit,
        files: BTreeMap::from([("src/example.rs".into(), text)]),
    }
}

#[tokio::test]
async fn workers_share_a_refresh_and_each_check_access() {
    let repo = "owner/private";
    let registry = Cache::default();
    let cache = registry.entry(repo).unwrap();
    assert!(Arc::ptr_eq(&cache, &registry.entry(repo).unwrap()));
    let checks = AtomicUsize::new(0);
    let loads = AtomicUsize::new(0);
    let until = tokio::time::Instant::now() + Duration::from_secs(2);
    let call = || {
        cache.query(
            repo,
            file(),
            until,
            async || {
                checks.fetch_add(1, Ordering::Relaxed);
                Ok("a".repeat(40))
            },
            async |commit| {
                loads.fetch_add(1, Ordering::Relaxed);
                tokio::task::yield_now().await;
                Ok(snapshot(commit))
            },
            async || Ok(()),
        )
    };
    let (first, second) = tokio::join!(call(), call());
    let first = first.unwrap();
    let second = second.unwrap();
    assert_eq!(checks.load(Ordering::Relaxed), 2);
    assert_eq!(loads.load(Ordering::Relaxed), 1);
    assert_eq!(first["refreshed"], true);
    assert_eq!(second["refreshed"], false);
    assert_eq!(first["lines"], second["lines"]);

    let newer = cache
        .query(
            repo,
            file(),
            until,
            async || Ok("b".repeat(40)),
            async |commit| Ok(snapshot(commit)),
            async || Ok(()),
        )
        .await
        .unwrap();
    assert_eq!(newer["commit"], "b".repeat(40));
    assert_ne!(newer["lines"], first["lines"]);

    let denied = cache
        .query(
            repo,
            file(),
            until,
            async || Err(Unavailable::Repository),
            async |_| panic!("download attempted after GitHub denied access"),
            async || panic!("cached result sent after GitHub denied access"),
        )
        .await
        .unwrap_err()
        .result();
    assert_eq!(denied["reason"], "repository_missing_or_access_revoked");
    assert_eq!(denied["status"], "unavailable");
    assert!(denied.get("lines").is_none());
    assert!(cache.snapshot.lock().await.is_none());
}

#[tokio::test]
async fn authorization_loss_during_refresh_hides_the_snapshot() {
    let repo = "owner/private";
    let cache = Entry::default();
    let result = cache
        .query(
            repo,
            file(),
            tokio::time::Instant::now() + Duration::from_secs(2),
            async || Ok("a".repeat(40)),
            async |commit| Ok(snapshot(commit)),
            async || Err(Unavailable::Network),
        )
        .await;
    assert!(matches!(result, Err(Unavailable::Network)));
    assert!(cache.snapshot.lock().await.is_none());
}

#[test]
fn archive_reads_text_and_never_follows_entries() {
    let mut archive = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::fast(),
    ));
    for (path, bytes) in [
        (
            "repo-a/src/example.rs",
            b"hello\nfn example() {}\n".as_slice(),
        ),
        ("repo-a/binary", b"\0ignored"),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        archive.append_data(&mut header, path, bytes).unwrap();
    }
    let mut link = tar::Header::new_gnu();
    link.set_entry_type(tar::EntryType::Symlink);
    link.set_size(0);
    archive
        .append_link(&mut link, "repo-a/link", "/etc/passwd")
        .unwrap();
    let compressed = archive.into_inner().unwrap().finish().unwrap();
    let files = read_archive(&compressed).unwrap();
    assert_eq!(files.keys().collect::<Vec<_>>(), ["src/example.rs"]);
    let snapshot = Snapshot {
        commit: "a".repeat(40),
        files,
    };
    let result = snapshot.query(
        "owner/repo",
        Read::Search(RepoSearch {
            repository: "owner/repo".into(),
            query: "example".into(),
            regex: false,
            glob: None,
            path_prefix: Some("src/".into()),
        }),
    );
    assert_eq!(result["matches"][0]["path"], "src/example.rs");
    assert_eq!(result["matches"][0]["line"], 2);
    assert_eq!(result["matches"][0]["column"], 4);
    assert!(read_archive(&compressed[..compressed.len() - 4]).is_err());
}

#[test]
fn credentials_are_sensitive_and_redirects_stay_on_the_archive_origin() {
    let token = Credential::parse("github_pat_fixture").unwrap();
    let request = token
        .request(
            &egress::Client::new().unwrap(),
            "owner/repo",
            "commits/HEAD",
        )
        .build()
        .unwrap();
    assert_eq!(
        request.url().as_str(),
        "https://api.github.com/repos/owner/repo/commits/HEAD"
    );
    assert!(request.headers()[header::AUTHORIZATION].is_sensitive());
    assert!(!valid_repository("owner/.."));
    assert!(Credential::parse("token\nother").is_err());
    for (url, allowed) in [
        ("https://codeload.github.com/owner/repo/tar.gz/sha", true),
        (
            "https://codeload.github.com/owner/repo/tar.gz/sha?token=fixture",
            true,
        ),
        (
            "https://codeload.github.com:8443/owner/repo/tar.gz/sha",
            false,
        ),
        ("https://user:pass@codeload.github.com/archive", false),
        ("https://codeload.github.com.example.org/archive", false),
        ("http://codeload.github.com/archive", false),
    ] {
        let mut headers = header::HeaderMap::new();
        headers.insert(header::LOCATION, header::HeaderValue::from_static(url));
        assert_eq!(archive_url(&headers).is_some(), allowed, "{url}");
    }
}

#[test]
fn grep_supports_regex_globs_and_literal_queries() {
    let snapshot = Snapshot {
        commit: "a".repeat(40),
        files: BTreeMap::from([
            (
                "app/api/users.rs".into(),
                "first\nfn add_user() {}\n".into(),
            ),
            ("app/api/guide.txt".into(), "fn remove_user() {}\n".into()),
            ("app/api/notes.rs".into(), "literal: add|remove\n".into()),
        ]),
    };
    let mut args = RepoSearch {
        repository: "owner/repo".into(),
        query: "fn (add|remove)_user".into(),
        regex: true,
        path_prefix: Some("app/".into()),
        glob: Some("*.rs".into()),
    };
    let result = snapshot.query("owner/repo", Read::Search(args.clone()));
    assert_eq!(result["matches"].as_array().unwrap().len(), 1);
    assert_eq!(result["matches"][0]["path"], "app/api/users.rs");
    assert_eq!(result["matches"][0]["line"], 2);

    args.query = "[".into();
    let result = snapshot.query("owner/repo", Read::Search(args.clone()));
    assert_eq!(result["reason"], "invalid_regex");
    args.regex = false;
    args.query = "add|remove".into();
    let result = snapshot.query("owner/repo", Read::Search(args));
    assert_eq!(result["matches"][0]["path"], "app/api/notes.rs");
}

#[test]
fn file_discovery_uses_globs_and_paginates_without_repeating_paths() {
    let snapshot = Snapshot {
        commit: "b".repeat(40),
        files: (0..22)
            .map(|n| (format!("src/path{n:02}.rs"), String::new()))
            .collect(),
    };
    let mut args = RepoFindFiles {
        repository: "owner/repo".into(),
        path_prefix: Some("src/".into()),
        glob: Some("**/*.rs".into()),
        after_path: None,
    };
    let first = snapshot.query("owner/repo", Read::FindFiles(args.clone()));
    assert_eq!(first["paths"].as_array().unwrap().len(), 20);
    assert_eq!(first["next_after_path"], "src/path19.rs");
    args.after_path = first["next_after_path"].as_str().map(str::to_owned);
    let second = snapshot.query("owner/repo", Read::FindFiles(args));
    assert_eq!(second["paths"], json!(["src/path20.rs", "src/path21.rs"]));
    assert!(second["next_after_path"].is_null());
}

#[test]
fn file_read_respects_inclusive_bounds_and_continues_after_budget_limits() {
    let text = (1..=130).map(|n| format!("line {n}\n")).collect();
    let mut snapshot = Snapshot {
        commit: "a".repeat(40),
        files: BTreeMap::from([("src/example.rs".into(), text)]),
    };
    let mut args = RepoFile {
        repository: "owner/repo".into(),
        path: "src/example.rs".into(),
        start_line: 3,
        end_line: Some(5),
    };
    let exact = snapshot.query("owner/repo", Read::File(args.clone()));
    assert_eq!(exact["lines"], json!(["line 3", "line 4", "line 5"]));
    assert_eq!(exact["end_line"], 5);
    assert!(exact["next_line"].is_null());

    args.end_line = Some(85);
    let chunk = snapshot.query("owner/repo", Read::File(args.clone()));
    assert_eq!(chunk["end_line"], 82);
    assert_eq!(chunk["next_line"], 83);
    args.start_line = 83;
    assert_eq!(
        snapshot.query("owner/repo", Read::File(args.clone()))["lines"],
        json!(["line 83", "line 84", "line 85"])
    );

    let long = "à".repeat(1900);
    snapshot
        .files
        .insert(args.path.clone(), format!("{long}\n{long}\nshort\n"));
    args.start_line = 1;
    let chunk = snapshot.query("owner/repo", Read::File(args.clone()));
    assert_eq!(chunk["lines"], json!([long]));
    assert_eq!(chunk["next_line"], 2);
    args.start_line = 2;
    assert_eq!(
        snapshot.query("owner/repo", Read::File(args))["lines"],
        json!([long, "short"])
    );
}
