//! Reading and searching files inside the sandbox workspace.
//!
//! Like an edit, a read is a command: the host runs `hoot-guestd fs` as the
//! workload account with one [`FsRequest`] in its arguments, and the helper
//! prints one [`FsOutcome`] as JSON. A read therefore gets the same operation
//! IDs, replays and ordering as any other command, and nothing reads a path
//! on the host.
//!
//! - `read` returns numbered lines of one file, from a 1-based line up to an
//!   inclusive end line, and says where to continue when it stops early.
//! - `glob` returns workspace-relative paths of regular files that match a
//!   pattern, sorted, with a path to continue after.
//! - `grep` returns matching lines, with their numbers and a few lines of
//!   context, sorted by path and then line, with a cursor to continue from.
//!
//! Paths are sorted component by component (`a/b` before `a.txt`), which is
//! also the order the helper walks directories in, so a continuation never
//! skips or repeats a path. Every result is bounded by the limits below, as
//! JSON bytes, and marks truncation. The helper never follows a symbolic
//! link, never opens anything but a directory or a regular file, and skips
//! `.git` directories when it walks.
//!
//! The answer is untrusted on the host: [`FsOutcome::check`] refuses one that
//! does not fit the request that was sent.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::edit::check_path;

/// The argument that selects the read helper of `hoot-guestd`.
pub const FS_COMMAND: &str = "fs";

/// `hoot-guestd export` emits a complete file without line numbering.
/// An image response is big-endian u32 width and height, followed by one
/// zlib stream of exactly width × height RGBA8 pixels in row-major order.
/// The host never parses an image container sent by the guest.
pub const EXPORT_COMMAND: &str = "export";
pub const MAX_EXPORT_BYTES: u32 = 1 << 20;
pub const MAX_IMAGE_SIDE: u32 = 1600;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ExportRequest {
    Image { path: String },
    Text { path: String, max_bytes: u32 },
}

impl ExportRequest {
    /// The relative path, input file limit and maximum command output.
    pub fn bounds(&self) -> Option<(&str, u64, u32)> {
        let bounds = match self {
            Self::Image { path } => (path.as_str(), MAX_READ_FILE_BYTES, MAX_EXPORT_BYTES),
            Self::Text { path, max_bytes } if (1..=MAX_EXPORT_BYTES).contains(max_bytes) => {
                (path.as_str(), u64::from(*max_bytes), *max_bytes)
            }
            _ => return None,
        };
        check_path(bounds.0).ok()?;
        Some(bounds)
    }
}

/// The most lines one `read` returns.
pub const MAX_READ_LINES: u64 = 2000;
/// The most bytes one shown line keeps. Longer lines are cut.
pub const MAX_READ_LINE_BYTES: usize = 2000;
/// The most bytes of numbered text one `read` returns, as JSON.
pub const MAX_READ_TEXT_BYTES: usize = 48 * 1024;
/// The largest file `read` opens.
pub const MAX_READ_FILE_BYTES: u64 = 8 * 1024 * 1024;

/// The most paths one `glob` returns.
pub const MAX_GLOB_RESULTS: usize = 500;
/// The most bytes of paths one `glob` returns, as JSON.
pub const MAX_GLOB_TEXT_BYTES: usize = 48 * 1024;

/// The most matches one `grep` returns.
pub const MAX_GREP_MATCHES: usize = 100;
/// The most context lines before and after each match.
pub const MAX_GREP_CONTEXT: u32 = 5;
/// The most bytes a matched or context line keeps. Longer lines are cut.
pub const MAX_GREP_LINE_BYTES: usize = 400;
/// The most bytes of matches one `grep` returns, as JSON.
pub const MAX_GREP_TEXT_BYTES: usize = 48 * 1024;
/// Files larger than this are skipped by `grep`.
pub const MAX_GREP_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// The most file bytes one `grep` reads before it stops with a cursor.
pub const MAX_GREP_SCAN_BYTES: u64 = 32 * 1024 * 1024;

/// The most directory entries one `glob` or `grep` looks at before it stops
/// with a continuation.
pub const MAX_WALK_ENTRIES: usize = 20_000;
/// The longest glob or search pattern.
pub const MAX_PATTERN_BYTES: usize = 1024;
/// The largest request, as JSON.
pub const MAX_FS_REQUEST_BYTES: usize = 4 * 1024;
/// The most the helper prints. Every result stays below it.
pub const MAX_FS_OUTPUT_BYTES: u32 = 64 * 1024;
/// The longest reason the helper gives for a failure or a refusal.
pub const MAX_FS_REASON_CHARS: usize = 300;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum FsRequest {
    /// Numbered lines `start_line..=end_line` of one file.
    Read {
        path: String,
        start_line: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        end_line: Option<u64>,
    },
    /// Regular files under `path` (or the workspace) whose path relative to
    /// it matches `pattern`, sorted, after `after` if given.
    Glob {
        pattern: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
    },
    /// Lines that match `pattern` in the file or directory `path` (or the
    /// workspace), in files whose name matches `glob`, after `after`.
    Grep {
        pattern: String,
        regex: bool,
        case_insensitive: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        glob: Option<String>,
        context: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<GrepCursor>,
    },
}

/// Where a `grep` continues: matches at or before `line` of `path`, and in
/// paths before it, are skipped. Line 0 means all of `path` is still to come.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrepCursor {
    pub path: String,
    pub line: u64,
}

impl GrepCursor {
    /// The cursor as the model sees it: `LINE:PATH`.
    pub fn encode(&self) -> String {
        format!("{}:{}", self.line, self.path)
    }

    pub fn decode(text: &str) -> Result<Self, String> {
        let bad = || "the cursor is not one that workspace_grep returned".to_owned();
        let (line, path) = text.split_once(':').ok_or_else(bad)?;
        let line = line.parse().map_err(|_| bad())?;
        check_path(path).map_err(|_| bad())?;
        Ok(Self {
            path: path.to_owned(),
            line,
        })
    }
}

fn check_pattern(what: &str, pattern: &str) -> Result<(), String> {
    if pattern.is_empty() {
        return Err(format!("the {what} is empty"));
    }
    if pattern.len() > MAX_PATTERN_BYTES {
        return Err(format!(
            "the {what} is longer than {MAX_PATTERN_BYTES} bytes"
        ));
    }
    if pattern.contains('\0') {
        return Err(format!("the {what} contains a NUL byte"));
    }
    Ok(())
}

fn check_named(what: &str, path: &str) -> Result<(), String> {
    check_path(path)
        .map(|_| ())
        .map_err(|why| format!("{what}: {why}"))
}

impl FsRequest {
    /// Checks the request's shape and paths. Nothing here touches a file
    /// system.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Read {
                path,
                start_line,
                end_line,
            } => {
                check_named("path", path)?;
                if *start_line == 0 {
                    return Err("start_line counts from 1".into());
                }
                if end_line.is_some_and(|end| end < *start_line) {
                    return Err("end_line is before start_line".into());
                }
            }
            Self::Glob {
                pattern,
                path,
                after,
            } => {
                check_pattern("pattern", pattern)?;
                if let Some(path) = path {
                    check_named("path", path)?;
                }
                if let Some(after) = after {
                    check_named("after_path", after)?;
                }
            }
            Self::Grep {
                pattern,
                path,
                glob,
                context,
                after,
                ..
            } => {
                check_pattern("pattern", pattern)?;
                if let Some(path) = path {
                    check_named("path", path)?;
                }
                if let Some(glob) = glob {
                    check_pattern("glob", glob)?;
                }
                if *context > MAX_GREP_CONTEXT {
                    return Err(format!("context is more than {MAX_GREP_CONTEXT} lines"));
                }
                if let Some(after) = after {
                    check_named("cursor", &after.path)?;
                }
            }
        }
        let size = serde_json::to_vec(self)
            .map(|v| v.len())
            .unwrap_or(usize::MAX);
        if size > MAX_FS_REQUEST_BYTES {
            return Err(format!(
                "the request is larger than {MAX_FS_REQUEST_BYTES} bytes"
            ));
        }
        Ok(())
    }
}

/// Compares workspace-relative paths component by component, the order the
/// helper walks and returns them in.
pub fn cmp_paths(a: &str, b: &str) -> Ordering {
    a.split('/').cmp(b.split('/'))
}

/// Whether `path` is `base` or lies below it. An empty base is the
/// workspace.
pub fn is_under(path: &str, base: &str) -> bool {
    base.is_empty()
        || path == base
        || (path.len() > base.len()
            && path.starts_with(base)
            && path.as_bytes()[base.len()] == b'/')
}

/// What the helper prints. Untrusted on the host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum FsOutcome {
    Read(ReadResult),
    Glob(GlobResult),
    Grep(GrepResult),
    /// The request could not be answered, such as a missing file, a file
    /// too large or a pattern that does not compile.
    Failed {
        reason: String,
    },
    /// The request was refused, such as a path through a symbolic link or
    /// to a device.
    Refused {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadResult {
    pub path: String,
    /// The first line shown, as asked.
    pub start_line: u64,
    /// The last line shown; `start_line - 1` when nothing is shown.
    pub end_line: u64,
    /// Lines in the whole file.
    pub total_lines: u64,
    /// Each line as `NUMBER<TAB>TEXT`, one per line.
    pub text: String,
    /// Lines longer than [`MAX_READ_LINE_BYTES`] that were cut.
    pub cut_lines: u64,
    /// The read stopped before the end it was asked for, at a limit.
    pub truncated: bool,
    /// The next line of the file, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_line: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GlobResult {
    /// Workspace-relative paths of regular files, sorted.
    pub paths: Vec<String>,
    /// More paths may follow: ask again with `after` set to `next_after`.
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_after: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrepResult {
    /// Matches sorted by path and then line.
    pub matches: Vec<GrepMatch>,
    /// Files whose lines were searched.
    pub files_searched: u64,
    /// Files skipped as binary, too large, not UTF-8 named or unreadable.
    pub files_skipped: u64,
    /// More matches may follow: ask again with `after` set to
    /// `next_cursor`.
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<GrepCursor>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrepMatch {
    pub path: String,
    pub line: u64,
    pub text: String,
    /// The lines just before the match, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before: Vec<String>,
    /// The lines just after the match.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
}

fn sorted_after(paths: impl Iterator<Item = (String, u64)>, after: Option<(&str, u64)>) -> bool {
    let mut last = after.map(|(p, l)| (p.to_owned(), l));
    for (path, line) in paths {
        if let Some((lp, ll)) = &last {
            let order = cmp_paths(lp, &path).then(ll.cmp(&line));
            if order != Ordering::Less {
                return false;
            }
        }
        last = Some((path, line));
    }
    true
}

impl FsOutcome {
    /// Checks that an answer fits the request it answers. Says why not.
    pub fn check(&self, request: &FsRequest) -> Result<(), String> {
        match (self, request) {
            (Self::Failed { .. } | Self::Refused { .. }, _) => Ok(()),
            (
                Self::Read(read),
                FsRequest::Read {
                    path,
                    start_line,
                    end_line,
                },
            ) => {
                if read.path != *path || read.start_line != *start_line {
                    return Err("it names another file or line".into());
                }
                if read.end_line.saturating_add(1) < read.start_line {
                    return Err("its lines do not add up".into());
                }
                let shown = read.end_line.saturating_add(1) - read.start_line;
                if read.end_line > read.total_lines
                    || end_line.is_some_and(|end| read.end_line > end)
                    || shown > MAX_READ_LINES
                    || read.text.lines().count() as u64 != shown
                    || read.text.len() > MAX_READ_TEXT_BYTES
                {
                    return Err("its lines do not add up".into());
                }
                if read
                    .next_line
                    .is_some_and(|n| n != read.end_line.saturating_add(1))
                    || read.next_line.is_some() != (read.end_line < read.total_lines)
                {
                    return Err("its next line does not add up".into());
                }
                Ok(())
            }
            (
                Self::Glob(glob),
                FsRequest::Glob {
                    path: base, after, ..
                },
            ) => {
                let base = base.as_deref().unwrap_or("");
                if glob.paths.len() > MAX_GLOB_RESULTS {
                    return Err("too many paths".into());
                }
                for path in &glob.paths {
                    check_path(path).map_err(|_| "a path is not workspace-relative")?;
                    if !is_under(path, base) {
                        return Err("a path is outside the directory asked for".into());
                    }
                }
                let pairs = glob.paths.iter().map(|p| (p.clone(), 0));
                if !sorted_after(pairs, after.as_deref().map(|a| (a, 0))) {
                    return Err("the paths are not sorted after the continuation".into());
                }
                if glob.truncated != glob.next_after.is_some() {
                    return Err("its continuation does not add up".into());
                }
                if let Some(next) = &glob.next_after {
                    check_path(next).map_err(|_| "the continuation is not a path")?;
                    if glob
                        .paths
                        .last()
                        .is_some_and(|last| cmp_paths(next, last) == Ordering::Less)
                    {
                        return Err("its continuation goes back".into());
                    }
                }
                Ok(())
            }
            (
                Self::Grep(grep),
                FsRequest::Grep {
                    path: base,
                    context,
                    after,
                    ..
                },
            ) => {
                let base = base.as_deref().unwrap_or("");
                if grep.matches.len() > MAX_GREP_MATCHES {
                    return Err("too many matches".into());
                }
                for m in &grep.matches {
                    check_path(&m.path).map_err(|_| "a path is not workspace-relative")?;
                    if !is_under(&m.path, base) {
                        return Err("a match is outside the path asked for".into());
                    }
                    if m.line == 0
                        || m.before.len() > *context as usize
                        || m.after.len() > *context as usize
                        || m.before.len() as u64 >= m.line
                    {
                        return Err("a match's lines do not add up".into());
                    }
                }
                let pairs = grep.matches.iter().map(|m| (m.path.clone(), m.line));
                if !sorted_after(pairs, after.as_ref().map(|c| (c.path.as_str(), c.line))) {
                    return Err("the matches are not sorted after the cursor".into());
                }
                if grep.truncated != grep.next_cursor.is_some() {
                    return Err("its cursor does not add up".into());
                }
                if let Some(next) = &grep.next_cursor {
                    check_path(&next.path).map_err(|_| "the cursor is not a path")?;
                    if let Some(last) = grep.matches.last()
                        && cmp_paths(&next.path, &last.path)
                            .then(next.line.cmp(&last.line))
                            .is_lt()
                    {
                        return Err("its cursor goes back".into());
                    }
                }
                Ok(())
            }
            _ => Err("it answers another kind of request".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(path: &str, start: u64, end: Option<u64>) -> FsRequest {
        FsRequest::Read {
            path: path.into(),
            start_line: start,
            end_line: end,
        }
    }

    #[test]
    fn requests_are_checked_before_they_are_sent() {
        assert!(read("src/a.rs", 1, None).validate().is_ok());
        assert!(read("src/a.rs", 3, Some(3)).validate().is_ok());
        assert!(read("src/a.rs", 0, None).validate().is_err());
        assert!(read("src/a.rs", 4, Some(3)).validate().is_err());
        for bad in ["../a", "/etc/passwd", "a/../../b", ""] {
            assert!(read(bad, 1, None).validate().is_err(), "{bad}");
        }
        let glob = |pattern: &str, path: Option<&str>| FsRequest::Glob {
            pattern: pattern.into(),
            path: path.map(Into::into),
            after: None,
        };
        assert!(glob("**/*.rs", Some("src")).validate().is_ok());
        assert!(glob("", None).validate().is_err());
        assert!(glob("*", Some("../x")).validate().is_err());
        assert!(
            glob(&"x".repeat(MAX_PATTERN_BYTES + 1), None)
                .validate()
                .is_err()
        );
        let grep = FsRequest::Grep {
            pattern: "fn".into(),
            regex: false,
            case_insensitive: false,
            path: None,
            glob: None,
            context: MAX_GREP_CONTEXT + 1,
            after: None,
        };
        assert!(grep.validate().is_err());
    }

    #[test]
    fn cursors_round_trip() {
        let cursor = GrepCursor {
            path: "dir/a:b.txt".into(),
            line: 12,
        };
        assert_eq!(GrepCursor::decode(&cursor.encode()).unwrap(), cursor);
        for bad in ["", "12", "x:a", "3:../a", "3:/etc"] {
            assert!(GrepCursor::decode(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn paths_sort_by_component() {
        let mut paths = vec!["a.txt", "a/b", "a", "b", "a/a/z", "A"];
        paths.sort_by(|a, b| cmp_paths(a, b));
        assert_eq!(paths, ["A", "a", "a/a/z", "a/b", "a.txt", "b"]);
        assert!(is_under("src/a.rs", "src"));
        assert!(is_under("src", "src"));
        assert!(!is_under("srcx/a.rs", "src"));
        assert!(is_under("x", ""));
    }

    #[test]
    fn outcomes_refuse_unknown_fields_and_answers_that_do_not_fit() {
        let text = r#"{"result":"glob","paths":["a","b/c"],"truncated":false}"#;
        let outcome: FsOutcome = serde_json::from_str(text).unwrap();
        let request = FsRequest::Glob {
            pattern: "*".into(),
            path: None,
            after: None,
        };
        assert!(outcome.check(&request).is_ok());
        let text = r#"{"result":"glob","paths":[],"truncated":false,"extra":1}"#;
        assert!(serde_json::from_str::<FsOutcome>(text).is_err());

        let unsorted = FsOutcome::Glob(GlobResult {
            paths: vec!["b".into(), "a".into()],
            truncated: false,
            next_after: None,
        });
        assert!(unsorted.check(&request).is_err());
        let escaped = FsOutcome::Glob(GlobResult {
            paths: vec!["../etc/passwd".into()],
            truncated: false,
            next_after: None,
        });
        assert!(escaped.check(&request).is_err());
        assert!(escaped.check(&read("a", 1, None)).is_err());

        let shown = FsOutcome::Read(ReadResult {
            path: "a".into(),
            start_line: 2,
            end_line: 3,
            total_lines: 5,
            text: "     2\tb\n     3\tc\n".into(),
            cut_lines: 0,
            truncated: false,
            next_line: Some(4),
        });
        assert!(shown.check(&read("a", 2, Some(3))).is_ok());
        assert!(shown.check(&read("a", 2, Some(2))).is_err());
        assert!(shown.check(&read("b", 2, None)).is_err());
        let empty = FsOutcome::Read(ReadResult {
            path: "a".into(),
            start_line: 1,
            end_line: 0,
            total_lines: 0,
            text: String::new(),
            cut_lines: 0,
            truncated: false,
            next_line: None,
        });
        assert!(empty.check(&read("a", 1, None)).is_ok());
    }
}
