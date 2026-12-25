use super::*;
use crate::tools::{RepoFile, RepoFindFiles, RepoSearch};
use std::sync::atomic::{AtomicUsize, Ordering};

fn file() -> Read {
    Read::File(RepoFile {
        repository: "owner/private".into(),
        provider: None,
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
            provider: None,
            pattern: "example".into(),
            regex: false,
            glob: None,
            path_prefix: Some("src/".into()),
            cursor: None,
        }),
    );
    assert_eq!(result["matches"][0]["path"], "src/example.rs");
    assert_eq!(result["matches"][0]["line"], 2);
    assert_eq!(result["matches"][0]["column"], 4);
    assert!(read_archive(&compressed[..compressed.len() - 4]).is_err());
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
        provider: None,
        pattern: "fn (add|remove)_user".into(),
        regex: true,
        path_prefix: Some("app/".into()),
        glob: Some("*.rs".into()),
        cursor: None,
    };
    let result = snapshot.query("owner/repo", Read::Search(args.clone()));
    assert_eq!(result["matches"].as_array().unwrap().len(), 1);
    assert_eq!(result["matches"][0]["path"], "app/api/users.rs");
    assert_eq!(result["matches"][0]["line"], 2);

    args.pattern = "[".into();
    let result = snapshot.query("owner/repo", Read::Search(args.clone()));
    assert_eq!(result["reason"], "invalid_regex");
    args.regex = false;
    args.pattern = "add|remove".into();
    let result = snapshot.query("owner/repo", Read::Search(args));
    assert_eq!(result["matches"][0]["path"], "app/api/notes.rs");
}

fn search(pattern: &str) -> RepoSearch {
    RepoSearch {
        repository: "owner/repo".into(),
        provider: None,
        pattern: pattern.into(),
        regex: false,
        path_prefix: None,
        glob: None,
        cursor: None,
    }
}

fn hits(result: &Value) -> Vec<(String, u64)> {
    result["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| {
            (
                hit["path"].as_str().unwrap().into(),
                hit["line"].as_u64().unwrap(),
            )
        })
        .collect()
}

#[test]
fn grep_pages_continue_without_gaps_or_repeats() {
    let lines =
        |count: usize| -> String { (0..count).map(|n| format!("hit {n}\nmiss\n")).collect() };
    let snapshot = Snapshot {
        commit: "c".repeat(40),
        files: BTreeMap::from([
            ("a.rs".into(), lines(5)),
            ("b/long.rs".into(), lines(13)),
            ("b/z.rs".into(), lines(4)),
            ("c.rs".into(), lines(5)),
        ]),
    };
    let mut args = search("hit");
    let mut seen = Vec::new();
    let mut sizes = Vec::new();
    loop {
        let page = snapshot.query("owner/repo", Read::Search(args.clone()));
        sizes.push(hits(&page).len());
        seen.extend(hits(&page));
        assert_eq!(page["more"], !page["next_cursor"].is_null());
        match page["next_cursor"].as_str() {
            Some(cursor) => args.cursor = Some(cursor.into()),
            None => break,
        }
    }
    assert_eq!(sizes, [12, 12, 3]);
    let mut expected: Vec<(String, u64)> = Vec::new();
    for (path, count) in [("a.rs", 5), ("b/long.rs", 13), ("b/z.rs", 4), ("c.rs", 5)] {
        expected.extend((0..count).map(|n| (path.to_owned(), 2 * n + 1)));
    }
    assert_eq!(seen, expected);
}

#[test]
fn grep_cursors_reject_other_commits_and_malformed_values() {
    let snapshot = Snapshot {
        commit: "d".repeat(40),
        files: BTreeMap::from([("src/a.rs".into(), "hit\n".repeat(14))]),
    };
    let mut args = search("hit");
    let first = snapshot.query("owner/repo", Read::Search(args.clone()));
    let cursor = first["next_cursor"].as_str().unwrap().to_owned();
    assert_eq!(cursor, format!("12:{}:src/a.rs", "d".repeat(40)));
    let newer = Snapshot {
        commit: "e".repeat(40),
        files: snapshot.files.clone(),
    };
    args.cursor = Some(cursor);
    let stale = newer.query("owner/repo", Read::Search(args.clone()));
    assert_eq!(stale["status"], "invalid_cursor");
    assert_eq!(stale["reason"], "stale_cursor");
    assert!(stale["hint"].as_str().unwrap().contains("without cursor"));
    assert!(stale.get("matches").is_none());
    let commit = "d".repeat(40);
    for cursor in [
        "src/a.rs".to_owned(),
        "0:dd:src/a.rs".to_owned(),
        format!("x:{commit}:src/a.rs"),
        format!("3:{commit}:../a.rs"),
    ] {
        args.cursor = Some(cursor.clone());
        let invalid = snapshot.query("owner/repo", Read::Search(args.clone()));
        assert_eq!(invalid["reason"], "malformed_cursor", "{cursor}");
        assert_eq!(invalid["operation_failed"], true);
    }
}

#[test]
fn grep_prefixes_stop_at_directory_boundaries() {
    let long = format!("{}needle{}", "x".repeat(300), "y".repeat(300));
    let snapshot = Snapshot {
        commit: "f".repeat(40),
        files: BTreeMap::from([
            ("README.md".into(), "needle\n".into()),
            ("src/app.rs".into(), "needle\n".into()),
            (
                "src/app/main.rs".into(),
                format!("let café = \"needle\";\n{long}\n"),
            ),
            ("src/app/view.ts".into(), "needle\n".into()),
            ("src/apple/main.rs".into(), "needle\n".into()),
        ]),
    };
    let mut args = search("needle");
    let paths = |args: &RepoSearch| {
        let result = snapshot.query("owner/repo", Read::Search(args.clone()));
        let mut paths = hits(&result)
            .into_iter()
            .map(|(path, _)| path)
            .collect::<Vec<_>>();
        paths.dedup();
        paths
    };
    assert_eq!(paths(&args).len(), 5);
    for prefix in ["src/app", "src/app/"] {
        args.path_prefix = Some(prefix.into());
        assert_eq!(paths(&args), ["src/app/main.rs", "src/app/view.ts"]);
    }
    args.path_prefix = Some("src/app.rs".into());
    assert_eq!(paths(&args), ["src/app.rs"]);
    args.path_prefix = Some("src".into());
    args.glob = Some("*.rs".into());
    assert_eq!(
        paths(&args),
        ["src/app.rs", "src/app/main.rs", "src/apple/main.rs"]
    );

    args.path_prefix = Some("src/app".into());
    args.glob = None;
    let result = snapshot.query("owner/repo", Read::Search(args));
    assert_eq!(result["matches"][0]["column"], 13);
    assert!(result["matches"][0].get("clipped").is_none());
    let clipped = &result["matches"][1];
    assert_eq!(clipped["line"], 2);
    assert_eq!(clipped["column"], 301);
    assert_eq!(clipped["clipped"], true);
    assert!(clipped["text"].as_str().unwrap().contains("needle"));
    assert!(clipped["text"].as_str().unwrap().len() <= 240);
}

#[tokio::test]
async fn grep_pages_load_cold_snapshots_and_stop_after_revocation() {
    let repo = "owner/private";
    let cache = Entry::default();
    let until = tokio::time::Instant::now() + Duration::from_secs(2);
    let commit = "a".repeat(40);
    let first = cache
        .query(
            repo,
            Read::Search(search("hit")),
            until,
            async || Ok(commit.clone()),
            async |commit| {
                Ok(Snapshot {
                    commit,
                    files: BTreeMap::from([("src/a.rs".into(), "hit\n".repeat(20))]),
                })
            },
            async || Ok(()),
        )
        .await
        .unwrap();
    assert_eq!(first["refreshed"], true);
    assert_eq!(first["matches"].as_array().unwrap().len(), 12);
    let mut next = search("hit");
    next.cursor = first["next_cursor"].as_str().map(str::to_owned);
    let denied = cache
        .query(
            repo,
            Read::Search(next),
            until,
            async || Ok(commit.clone()),
            async |_| panic!("download attempted for a cached commit"),
            async || Err(Unavailable::Repository),
        )
        .await
        .unwrap_err()
        .result();
    assert_eq!(denied["status"], "unavailable");
    assert!(denied.get("matches").is_none());
    assert!(cache.snapshot.lock().await.is_none());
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
        provider: None,
        path: Some("src/".into()),
        glob: Some("**/*.rs".into()),
        after_path: None,
    };
    let first = snapshot.query("owner/repo", Read::FindFiles(args.clone()));
    assert_eq!(first["entries"].as_array().unwrap().len(), 20);
    assert_eq!(first["next_after_path"], "src/path19.rs");
    args.after_path = first["next_after_path"].as_str().map(str::to_owned);
    let second = snapshot.query("owner/repo", Read::FindFiles(args));
    assert_eq!(
        second["entries"],
        json!([{"path":"src/path20.rs","kind":"file"},{"path":"src/path21.rs","kind":"file"}])
    );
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
        provider: None,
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
