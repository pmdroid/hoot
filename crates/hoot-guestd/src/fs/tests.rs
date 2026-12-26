use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use hoot_sandbox_protocol::edit::{EditChange, EditOutcome, EditPatch, Hunk};
use hoot_sandbox_protocol::fs::MAX_GREP_CONTEXT;

use super::*;

fn workspace(name: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "hoot-fs-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(dir: &Path, path: &str, content: &str) {
    let path = dir.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// Runs a request the way the daemon would, and checks the answer the way
/// the host does.
fn ask(dir: &Path, request: FsRequest) -> FsOutcome {
    let outcome = run(dir, &serde_json::to_string(&request).unwrap());
    outcome.check(&request).unwrap();
    let printed = serde_json::to_vec(&outcome).unwrap();
    assert!(printed.len() <= MAX_FS_OUTPUT_BYTES as usize);
    outcome
}

fn read_req(path: &str, start: u64, end: Option<u64>) -> FsRequest {
    FsRequest::Read {
        path: path.into(),
        start_line: start,
        end_line: end,
    }
}

fn read_ok(dir: &Path, path: &str, start: u64, end: Option<u64>) -> ReadResult {
    match ask(dir, read_req(path, start, end)) {
        FsOutcome::Read(read) => read,
        other => panic!("{other:?}"),
    }
}

fn glob_req(pattern: &str, path: Option<&str>, after: Option<&str>) -> FsRequest {
    FsRequest::Glob {
        pattern: pattern.into(),
        path: path.map(Into::into),
        after: after.map(Into::into),
    }
}

fn glob_ok(dir: &Path, pattern: &str, path: Option<&str>, after: Option<&str>) -> GlobResult {
    match ask(dir, glob_req(pattern, path, after)) {
        FsOutcome::Glob(glob) => glob,
        other => panic!("{other:?}"),
    }
}

struct Grep<'a> {
    pattern: &'a str,
    regex: bool,
    case_insensitive: bool,
    path: Option<&'a str>,
    glob: Option<&'a str>,
    context: u32,
    after: Option<GrepCursor>,
}

fn grep_for(pattern: &str) -> Grep<'_> {
    Grep {
        pattern,
        regex: false,
        case_insensitive: false,
        path: None,
        glob: None,
        context: 0,
        after: None,
    }
}

impl Grep<'_> {
    fn request(&self) -> FsRequest {
        FsRequest::Grep {
            pattern: self.pattern.into(),
            regex: self.regex,
            case_insensitive: self.case_insensitive,
            path: self.path.map(Into::into),
            glob: self.glob.map(Into::into),
            context: self.context,
            after: self.after.clone(),
        }
    }

    fn run(&self, dir: &Path) -> GrepResult {
        match ask(dir, self.request()) {
            FsOutcome::Grep(grep) => grep,
            other => panic!("{other:?}"),
        }
    }
}

fn reason(outcome: FsOutcome) -> String {
    match outcome {
        FsOutcome::Failed { reason } | FsOutcome::Refused { reason } => reason,
        other => panic!("{other:?}"),
    }
}

fn refusal(outcome: FsOutcome) -> String {
    match outcome {
        FsOutcome::Refused { reason } => reason,
        other => panic!("{other:?}"),
    }
}

fn edit_patch(dir: &Path, change: EditChange) -> EditOutcome {
    let patch = EditPatch {
        changes: vec![change],
    };
    crate::edit::run(dir, &serde_json::to_string(&patch).unwrap())
}

#[test]
fn reads_numbered_line_ranges() {
    let dir = workspace("read");
    write(&dir, "a.txt", "one\ntwo\nthree\nfour\n");
    let read = read_ok(&dir, "a.txt", 2, Some(3));
    assert_eq!(read.text, "     2\ttwo\n     3\tthree\n");
    assert_eq!((read.end_line, read.total_lines), (3, 4));
    assert!(!read.truncated);
    assert_eq!(read.next_line, Some(4));
    let rest = read_ok(&dir, "a.txt", 4, None);
    assert_eq!(rest.text, "     4\tfour\n");
    assert_eq!(rest.next_line, None);
    // An end past the file is the end of the file.
    let all = read_ok(&dir, "a.txt", 1, Some(100));
    assert_eq!(all.end_line, 4);
    assert!(!all.truncated);

    write(&dir, "empty", "");
    let empty = read_ok(&dir, "empty", 1, None);
    assert_eq!((empty.end_line, empty.total_lines), (0, 0));
    assert_eq!(empty.text, "");
    write(&dir, "no-newline", "x\ny");
    assert_eq!(read_ok(&dir, "no-newline", 1, None).total_lines, 2);

    assert!(reason(ask(&dir, read_req("a.txt", 9, None))).contains("past the end"));
    assert!(reason(ask(&dir, read_req("missing", 1, None))).contains("does not exist"));
    fs::create_dir(dir.join("sub")).unwrap();
    assert!(reason(ask(&dir, read_req("sub", 1, None))).contains("directory"));
}

#[test]
fn long_reads_stop_at_a_limit_and_say_where_to_continue() {
    let dir = workspace("long");
    let text: String = (1..=3000).map(|n| format!("line {n}\n")).collect();
    write(&dir, "big.txt", &text);
    let first = read_ok(&dir, "big.txt", 1, None);
    assert_eq!(first.end_line, MAX_READ_LINES);
    assert!(first.truncated);
    assert_eq!(first.next_line, Some(MAX_READ_LINES + 1));
    let second = read_ok(&dir, "big.txt", first.next_line.unwrap(), None);
    assert_eq!(second.end_line, 3000);
    assert!(!second.truncated);
    assert!(second.text.ends_with("  3000\tline 3000\n"));

    // Wide lines stop the read at its byte limit instead.
    let wide: String = (1..=200)
        .map(|_| format!("{}\n", "w".repeat(1000)))
        .collect();
    write(&dir, "wide.txt", &wide);
    let read = read_ok(&dir, "wide.txt", 1, None);
    assert!(read.truncated);
    assert!(read.end_line < 60, "{}", read.end_line);
    assert!(read.text.len() <= MAX_READ_TEXT_BYTES);
    assert_eq!(read.next_line, Some(read.end_line + 1));

    // A very long line is cut and counted.
    write(&dir, "one-line.txt", &"z".repeat(10_000));
    let read = read_ok(&dir, "one-line.txt", 1, None);
    assert_eq!(read.cut_lines, 1);
    assert!(read.text.ends_with("[line cut]\n"));
    assert!(read.text.len() < MAX_READ_LINE_BYTES + 100);
}

#[test]
fn reads_stay_inside_the_workspace() {
    let outside = workspace("outside");
    write(&outside, "secret", "s\n");
    let dir = workspace("confined");
    write(&dir, "ok.txt", "ok\n");
    std::os::unix::fs::symlink(&outside, dir.join("out")).unwrap();
    std::os::unix::fs::symlink(outside.join("secret"), dir.join("link")).unwrap();
    std::os::unix::fs::symlink("/dev/null", dir.join("null")).unwrap();

    // Traversal and absolute paths never get past the request check.
    for bad in ["../outside/secret", "/etc/passwd", "a/../../x", "./ok.txt"] {
        let request = format!(r#"{{"op":"read","path":"{bad}","start_line":1}}"#);
        assert!(
            matches!(run(&dir, &request), FsOutcome::Refused { .. }),
            "{bad}"
        );
    }
    assert!(refusal(ask(&dir, read_req("out/secret", 1, None))).contains("symbolic link"));
    assert!(refusal(ask(&dir, read_req("link", 1, None))).contains("symbolic link"));
    assert!(refusal(ask(&dir, read_req("null", 1, None))).contains("symbolic link"));

    // A pipe is not a regular file, and reading one would block.
    let fifo = std::ffi::CString::new(dir.join("pipe").as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: a valid C string.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0);
    assert!(refusal(ask(&dir, read_req("pipe", 1, None))).contains("not a regular file"));

    // Too large and binary files are refused without being read whole.
    let big = fs::File::create(dir.join("huge.log")).unwrap();
    big.set_len(MAX_READ_FILE_BYTES + 1).unwrap();
    assert!(reason(ask(&dir, read_req("huge.log", 1, None))).contains("larger than"));
    fs::write(dir.join("blob.bin"), b"ab\0cd").unwrap();
    assert!(reason(ask(&dir, read_req("blob.bin", 1, None))).contains("binary"));
    assert!(matches!(
        run(&dir, &"x".repeat(MAX_FS_REQUEST_BYTES + 1)),
        FsOutcome::Refused { .. }
    ));
}

#[test]
fn globs_are_sorted_and_skip_links_and_git() {
    let dir = workspace("glob");
    for path in [
        "src/main.rs",
        "src/lib.rs",
        "src/a/deep.rs",
        "src/a.rs",
        "README.md",
        ".git/config.rs",
        "tests/t.rs",
    ] {
        write(&dir, path, "x\n");
    }
    let outside = workspace("glob-outside");
    write(&outside, "evil.rs", "x\n");
    std::os::unix::fs::symlink(&outside, dir.join("src/out")).unwrap();
    std::os::unix::fs::symlink(dir.join("src/lib.rs"), dir.join("src/alias.rs")).unwrap();

    let all = glob_ok(&dir, "**/*.rs", None, None);
    assert_eq!(
        all.paths,
        [
            "src/a/deep.rs",
            "src/a.rs",
            "src/lib.rs",
            "src/main.rs",
            "tests/t.rs"
        ]
    );
    assert!(!all.truncated);
    // `*` does not cross directories, and the pattern is relative to `path`.
    assert_eq!(glob_ok(&dir, "*.rs", Some("src"), None).paths.len(), 3);
    assert_eq!(glob_ok(&dir, "*", None, None).paths, ["README.md"]);
    // A continuation picks up after the path it names.
    let after = glob_ok(&dir, "**/*.rs", None, Some("src/a.rs"));
    assert_eq!(after.paths, ["src/lib.rs", "src/main.rs", "tests/t.rs"]);

    assert!(refusal(ask(&dir, glob_req("*", Some("src/out"), None))).contains("symbolic link"));
    assert!(reason(ask(&dir, glob_req("*", Some("nope"), None))).contains("does not exist"));
    assert!(reason(ask(&dir, glob_req("a[", None, None))).contains("does not compile"));
}

#[test]
fn many_matches_are_returned_in_pages() {
    let dir = workspace("pages");
    for n in 0..(MAX_GLOB_RESULTS + 40) {
        write(&dir, &format!("f/{n:04}.txt"), "");
    }
    let mut seen = Vec::new();
    let mut after = None;
    let mut pages = 0;
    loop {
        let page = glob_ok(&dir, "**/*.txt", None, after.as_deref());
        pages += 1;
        seen.extend(page.paths);
        match page.next_after {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    assert_eq!(pages, 2);
    assert_eq!(seen.len(), MAX_GLOB_RESULTS + 40);
    assert!(seen.windows(2).all(|w| cmp_paths(&w[0], &w[1]).is_lt()));
}

#[test]
fn a_walk_stops_at_its_limit_and_continues() {
    let dir = workspace("walk");
    // More entries than one walk looks at, with the only matches after them.
    fs::create_dir(dir.join("a")).unwrap();
    for n in 0..MAX_WALK_ENTRIES {
        fs::File::create(dir.join(format!("a/{n:05}"))).unwrap();
    }
    write(&dir, "b/hit.rs", "needle\n");
    write(&dir, "c/hit.rs", "needle\n");
    let first = glob_ok(&dir, "**/*.rs", None, None);
    assert!(first.paths.is_empty());
    assert!(first.truncated);
    let second = glob_ok(&dir, "**/*.rs", None, first.next_after.as_deref());
    assert_eq!(second.paths, ["b/hit.rs", "c/hit.rs"]);
    assert!(!second.truncated);

    let grep = grep_for("needle").run(&dir);
    assert!(grep.matches.is_empty());
    assert!(grep.truncated);
    let mut more = grep_for("needle");
    more.after = grep.next_cursor;
    let rest = more.run(&dir);
    let found: Vec<_> = rest.matches.iter().map(|m| m.path.as_str()).collect();
    assert_eq!(found, ["b/hit.rs", "c/hit.rs"]);
    assert!(!rest.truncated);
}

#[test]
fn grep_finds_sorted_lines_with_context() {
    let dir = workspace("grep");
    write(&dir, "src/b.rs", "fn b() {}\n// TODO later\nlet x = 1;\n");
    write(
        &dir,
        "src/a.rs",
        "use x;\nfn a() {\n    todo!()\n}\n// TODO: now\n",
    );
    write(&dir, "notes.md", "TODO list\n");
    fs::write(dir.join("src/blob.rs"), b"TODO\0binary").unwrap();
    write(&dir, ".git/HEAD", "TODO\n");
    let outside = workspace("grep-outside");
    write(&outside, "x.rs", "TODO outside\n");
    std::os::unix::fs::symlink(&outside, dir.join("src/out")).unwrap();
    std::os::unix::fs::symlink(outside.join("x.rs"), dir.join("src/x.rs")).unwrap();

    let plain = grep_for("TODO").run(&dir);
    let found: Vec<_> = plain
        .matches
        .iter()
        .map(|m| (m.path.as_str(), m.line))
        .collect();
    assert_eq!(found, [("notes.md", 1), ("src/a.rs", 5), ("src/b.rs", 2)]);
    assert_eq!(plain.files_skipped, 1, "the binary file");
    assert!(!plain.truncated);

    let mut insensitive = grep_for("todo");
    insensitive.case_insensitive = true;
    insensitive.glob = Some("*.rs");
    insensitive.context = 1;
    let rs = insensitive.run(&dir);
    let lines: Vec<_> = rs
        .matches
        .iter()
        .map(|m| (m.path.as_str(), m.line))
        .collect();
    assert_eq!(lines, [("src/a.rs", 3), ("src/a.rs", 5), ("src/b.rs", 2)]);
    assert_eq!(rs.matches[0].before, ["fn a() {"]);
    assert_eq!(rs.matches[0].after, ["}"]);
    assert!(rs.matches[1].after.is_empty());

    // A literal pattern is not a regex; a regex is.
    assert!(grep_for("a.rs").run(&dir).matches.is_empty());
    let mut regex = grep_for(r"fn \w+\(\)");
    regex.regex = true;
    regex.path = Some("src");
    assert_eq!(regex.run(&dir).matches.len(), 2);
    let mut by_path = grep_for("TODO");
    by_path.glob = Some("src/*.rs");
    assert_eq!(by_path.run(&dir).matches.len(), 2);
    let mut one_file = grep_for("TODO");
    one_file.path = Some("src/b.rs");
    let one = one_file.run(&dir);
    assert_eq!(one.matches.len(), 1);
    assert_eq!(one.files_searched, 1);

    let mut bad = grep_for("(");
    bad.regex = true;
    assert!(reason(ask(&dir, bad.request())).contains("does not compile"));
    let mut link = grep_for("TODO");
    link.path = Some("src/x.rs");
    assert!(refusal(ask(&dir, link.request())).contains("symbolic link"));
    let mut wide = grep_for("TODO");
    wide.context = MAX_GREP_CONTEXT + 1;
    assert!(matches!(
        run(&dir, &serde_json::to_string(&wide.request()).unwrap()),
        FsOutcome::Refused { .. }
    ));
}

#[test]
fn grep_pages_through_many_matches() {
    let dir = workspace("grep-pages");
    let text: String = (1..=150).map(|n| format!("hit {n}\n")).collect();
    write(&dir, "a.txt", &text);
    write(&dir, "b.txt", &text);
    let mut search = grep_for("hit");
    let mut all = Vec::new();
    let mut pages = 0;
    loop {
        let page = search.run(&dir);
        pages += 1;
        assert!(page.matches.len() <= MAX_GREP_MATCHES);
        all.extend(page.matches.into_iter().map(|m| (m.path, m.line)));
        match page.next_cursor {
            Some(cursor) => search.after = Some(cursor),
            None => break,
        }
    }
    assert_eq!(pages, 3);
    assert_eq!(all.len(), 300);
    assert_eq!(all[149], ("a.txt".to_owned(), 150));
    assert_eq!(all[150], ("b.txt".to_owned(), 1));
}

#[test]
fn a_fixture_is_found_read_and_fixed() {
    let dir = workspace("fixture");
    write(
        &dir,
        "tests/fixtures/expected.txt",
        "total = 4\naverage = 2\n",
    );
    write(
        &dir,
        "tests/test_sum.sh",
        "sh sum.sh | diff - fixtures/expected.txt\n",
    );

    // Find the fixture.
    let found = glob_ok(&dir, "**/fixtures/*", None, None);
    assert_eq!(found.paths, ["tests/fixtures/expected.txt"]);
    // Read it and see the wrong value.
    let read = read_ok(&dir, &found.paths[0], 1, None);
    assert!(read.text.contains("     1\ttotal = 4\n"), "{}", read.text);
    let hit = grep_for("total =").run(&dir);
    assert_eq!(hit.matches[0].line, 1);
    // Correct it with the edit helper.
    let outcome = edit_patch(
        &dir,
        EditChange::Update {
            path: found.paths[0].clone(),
            hunks: vec![Hunk {
                old: "total = 4\n".into(),
                new: "total = 3\n".into(),
            }],
            move_to: None,
        },
    );
    assert!(
        matches!(outcome, EditOutcome::Applied { .. }),
        "{outcome:?}"
    );
    // The change is on disk and reads back.
    assert_eq!(
        fs::read_to_string(dir.join("tests/fixtures/expected.txt")).unwrap(),
        "total = 3\naverage = 2\n"
    );
    assert!(
        read_ok(&dir, &found.paths[0], 1, Some(1))
            .text
            .contains("total = 3")
    );
    assert!(!dir.join(".git").exists());
}

#[test]
fn write_creates_or_overwrites_a_whole_file() {
    let dir = workspace("write");
    let write_change = |path: &str, content: &str| EditChange::Write {
        path: path.into(),
        content: content.into(),
    };
    assert!(matches!(
        edit_patch(&dir, write_change("new/file.txt", "one\n")),
        EditOutcome::Applied { .. }
    ));
    fs::set_permissions(
        dir.join("new/file.txt"),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    assert!(matches!(
        edit_patch(&dir, write_change("new/file.txt", "two\n")),
        EditOutcome::Applied { .. }
    ));
    let meta = fs::metadata(dir.join("new/file.txt")).unwrap();
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o777,
        0o755
    );
    assert_eq!(
        fs::read_to_string(dir.join("new/file.txt")).unwrap(),
        "two\n"
    );
    // Without overwrite, `write` sends an add, which refuses an existing file.
    assert!(matches!(
        edit_patch(
            &dir,
            EditChange::Add {
                path: "new/file.txt".into(),
                content: "three\n".into()
            }
        ),
        EditOutcome::Conflict { .. }
    ));
    let outside = workspace("write-outside");
    write(&outside, "secret", "s\n");
    std::os::unix::fs::symlink(outside.join("secret"), dir.join("link")).unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("out")).unwrap();
    for path in ["link", "out/secret"] {
        let outcome = edit_patch(&dir, write_change(path, "x"));
        assert!(
            matches!(outcome, EditOutcome::Refused { .. }),
            "{outcome:?}"
        );
    }
    assert!(matches!(
        edit_patch(&dir, write_change("new", "x")),
        EditOutcome::Conflict { .. }
    ));
    assert_eq!(fs::read_to_string(outside.join("secret")).unwrap(), "s\n");
}

#[test]
fn image_export_normalizes_jpeg_exif_and_downsizes_png() {
    use hoot_sandbox_protocol::fs::{ExportRequest, MAX_IMAGE_SIDE};
    use image::{DynamicImage, ImageEncoder, codecs::jpeg::JpegEncoder};

    let dir = workspace("pixels");
    let load = |path: &str| {
        let request = ExportRequest::Image { path: path.into() };
        export(&dir, &serde_json::to_string(&request).unwrap())
    };
    let mut jpeg = Vec::new();
    let mut encoder = JpegEncoder::new(&mut jpeg);
    // Little-endian TIFF, orientation tag 6 (90 degrees clockwise).
    encoder
        .set_exif_metadata(vec![
            73, 73, 42, 0, 8, 0, 0, 0, 1, 0, 18, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
        ])
        .unwrap();
    encoder
        .encode(&[42; 18], 3, 2, image::ExtendedColorType::Rgb8)
        .unwrap();
    fs::write(dir.join("photo.JPEG"), &jpeg).unwrap();
    assert_eq!(&load("photo.JPEG").unwrap()[..8], &[0, 0, 0, 2, 0, 0, 0, 3]);
    fs::write(dir.join("fake.png"), &jpeg).unwrap();
    assert!(load("fake.png").is_none());

    DynamicImage::new_rgb8(MAX_IMAGE_SIDE * 2, 80)
        .save(dir.join("screen.png"))
        .unwrap();
    let screen = load("screen.png").unwrap();
    assert_eq!(screen[..4], MAX_IMAGE_SIDE.to_be_bytes());
    assert_eq!(screen[4..8], 40u32.to_be_bytes());
    DynamicImage::new_rgb8(8193, 1)
        .save(dir.join("wide.png"))
        .unwrap();
    assert!(load("wide.png").is_none());
    assert!(load("missing.png").is_none());
    std::os::unix::fs::symlink("screen.png", dir.join("link.png")).unwrap();
    assert!(load("link.png").is_none());
    let oversized = fs::File::create(dir.join("too-large.png")).unwrap();
    oversized.set_len(MAX_READ_FILE_BYTES + 1).unwrap();
    assert!(load("too-large.png").is_none());
    fs::remove_dir_all(dir).unwrap();
}
