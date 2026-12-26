//! `hoot-guestd fs`: answers one [`FsRequest`] about the workspace.
//!
//! The daemon runs this helper like any other command, as the workload
//! account, so it can read nothing the workload could not read itself. Like
//! the edit helper it walks every path from the workspace one component at a
//! time without following symbolic links, and it opens only directories and
//! regular files: a symbolic link, a device, a socket or a pipe is refused or
//! skipped, never read. Directories are walked in sorted order, `.git`
//! directories are skipped, and every answer stays inside the bounds in
//! [`hoot_sandbox_protocol::fs`].

mod export;
pub use export::export;

use std::ffi::CStr;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;

use globset::{GlobBuilder, GlobMatcher};
use hoot_sandbox_protocol::edit::check_path;
use hoot_sandbox_protocol::fs::{
    FsOutcome, FsRequest, GlobResult, GrepCursor, GrepMatch, GrepResult, MAX_FS_OUTPUT_BYTES,
    MAX_FS_REASON_CHARS, MAX_FS_REQUEST_BYTES, MAX_GLOB_RESULTS, MAX_GLOB_TEXT_BYTES,
    MAX_GREP_FILE_BYTES, MAX_GREP_LINE_BYTES, MAX_GREP_MATCHES, MAX_GREP_SCAN_BYTES,
    MAX_GREP_TEXT_BYTES, MAX_READ_FILE_BYTES, MAX_READ_LINE_BYTES, MAX_READ_LINES,
    MAX_READ_TEXT_BYTES, MAX_WALK_ENTRIES, ReadResult, cmp_paths, is_under,
};
use regex::{Regex, RegexBuilder};

use crate::edit::{Kind, check, cstr, kind_at, open_dir, open_dir_at};

/// How much of a file is looked at to tell text from binary.
const BINARY_SNIFF_BYTES: usize = 8 * 1024;
/// The most memory a compiled search pattern may use.
const REGEX_SIZE_LIMIT: usize = 1 << 20;
/// What a cut line ends with.
const CUT_MARK: &str = " [line cut]";

/// Parses the request, answers it under `workspace` and returns what to
/// print.
pub fn run(workspace: &Path, request_json: &str) -> FsOutcome {
    if request_json.len() > MAX_FS_REQUEST_BYTES {
        return refused("the request is too large");
    }
    let request: FsRequest = match serde_json::from_str(request_json) {
        Ok(request) => request,
        Err(error) => return refused(format!("the request did not parse: {error}")),
    };
    if let Err(why) = request.validate() {
        return refused(why);
    }
    let root = match open_dir(workspace) {
        Ok(root) => root,
        Err(error) => return refused(format!("cannot open the workspace: {error}")),
    };
    let outcome = answer(&root, &request).unwrap_or_else(|outcome| outcome);
    let size = serde_json::to_vec(&outcome)
        .map(|v| v.len())
        .unwrap_or(usize::MAX);
    if size > MAX_FS_OUTPUT_BYTES as usize {
        return failed("the answer would be too large; narrow the request");
    }
    outcome
}

/// The exit code that goes with an outcome.
pub fn exit_code(outcome: &FsOutcome) -> u8 {
    match outcome {
        FsOutcome::Read(_) | FsOutcome::Glob(_) | FsOutcome::Grep(_) => 0,
        FsOutcome::Failed { .. } | FsOutcome::Refused { .. } => 1,
    }
}

fn answer(root: &OwnedFd, request: &FsRequest) -> Result<FsOutcome, FsOutcome> {
    match request {
        FsRequest::Read {
            path,
            start_line,
            end_line,
        } => read(root, path, *start_line, *end_line),
        FsRequest::Glob {
            pattern,
            path,
            after,
        } => glob(root, pattern, path.as_deref(), after.as_deref()),
        FsRequest::Grep {
            pattern,
            regex,
            case_insensitive,
            path,
            glob,
            context,
            after,
        } => {
            let search = Search {
                regex: compile(pattern, *regex, *case_insensitive)?,
                filter: glob.as_deref().map(Filter::new).transpose()?,
                context: *context as usize,
                skip: after.clone(),
                base: path.clone().unwrap_or_default(),
                matches: Vec::new(),
                used: 0,
                scanned: 0,
                files_searched: 0,
                files_skipped: 0,
                stopped_at: None,
            };
            grep(root, search)
        }
    }
}

fn clip(mut text: String) -> String {
    if text.len() > MAX_FS_REASON_CHARS {
        let mut end = MAX_FS_REASON_CHARS;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

fn refused(reason: impl Into<String>) -> FsOutcome {
    FsOutcome::Refused {
        reason: clip(reason.into()),
    }
}

fn failed(reason: impl Into<String>) -> FsOutcome {
    FsOutcome::Failed {
        reason: clip(reason.into()),
    }
}

/// The length of `text` as a JSON string, quotes left out.
fn json_len(text: &str) -> usize {
    serde_json::to_string(text).map_or(usize::MAX, |s| s.len() - 2)
}

/// Cuts `line` to at most `max` bytes on a character boundary.
fn cut(line: &str, max: usize) -> (&str, bool) {
    if line.len() <= max {
        return (line, false);
    }
    let mut end = max;
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    (&line[..end], true)
}

/// Splits text into lines without their newlines. A final newline does not
/// start another line, and an empty file has none.
fn lines(text: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    lines
}

fn looks_binary(data: &[u8]) -> bool {
    data[..data.len().min(BINARY_SNIFF_BYTES)].contains(&0)
}

/// A path's parent directory, the last component and what it is. Never
/// follows a symbolic link.
fn locate(root: &OwnedFd, path: &str) -> Result<(OwnedFd, String, Kind), FsOutcome> {
    let parts = check_path(path).map_err(|why| refused(format!("{path}: {why}")))?;
    let (name, dirs) = parts.split_last().expect("a checked path has a component");
    let mut dir = open_dir_at(root, ".").map_err(|e| failed(e.to_string()))?;
    for part in dirs {
        match kind_at(&dir, part).map_err(|e| failed(format!("{path}: {e}")))? {
            Kind::Directory => {
                dir = open_dir_at(&dir, part).map_err(|e| {
                    if e.raw_os_error() == Some(libc::ELOOP) {
                        refused(format!("{path}: goes through a symbolic link"))
                    } else {
                        failed(format!("{path}: {e}"))
                    }
                })?;
            }
            Kind::Link => return Err(refused(format!("{path}: goes through a symbolic link"))),
            Kind::Missing => return Err(failed(format!("{path}: does not exist"))),
            Kind::File { .. } | Kind::Other => {
                return Err(failed(format!("{path}: {part} is not a directory")));
            }
        }
    }
    let kind = kind_at(&dir, name).map_err(|e| failed(format!("{path}: {e}")))?;
    Ok((dir, name.to_string(), kind))
}

/// Refuses what is not a regular file, with the reason the tool gives.
fn not_a_file(path: &str, kind: Kind) -> FsOutcome {
    match kind {
        Kind::Missing => failed(format!("{path}: does not exist")),
        Kind::Link => refused(format!("{path}: is a symbolic link")),
        Kind::Directory => failed(format!("{path}: is a directory; list it with glob")),
        Kind::Other => refused(format!(
            "{path}: is not a regular file (a device, socket or pipe)"
        )),
        Kind::File { .. } => unreachable!("a regular file"),
    }
}

/// Reads a regular file below `dir` without following a link, refusing one
/// larger than `cap`.
fn read_file(dir: &OwnedFd, name: &str, cap: u64) -> io::Result<Vec<u8>> {
    let cname = cstr(name)?;
    // SAFETY: a valid descriptor and C string; the result is owned below.
    let fd = check(unsafe {
        libc::openat(
            dir.as_raw_fd(),
            cname.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        )
    })?;
    // SAFETY: openat returned a new descriptor.
    let file = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    let mut data = Vec::new();
    file.take(cap + 1).read_to_end(&mut data)?;
    if data.len() as u64 > cap {
        return Err(io::Error::other("the file is too large"));
    }
    Ok(data)
}

fn read(root: &OwnedFd, path: &str, start: u64, end: Option<u64>) -> Result<FsOutcome, FsOutcome> {
    let (dir, name, kind) = locate(root, path)?;
    match kind {
        Kind::File { size, .. } if size > MAX_READ_FILE_BYTES => {
            return Err(failed(format!(
                "{path}: is larger than {} MiB; search it with workspace_grep",
                MAX_READ_FILE_BYTES >> 20
            )));
        }
        Kind::File { .. } => {}
        other => return Err(not_a_file(path, other)),
    }
    let data = read_file(&dir, &name, MAX_READ_FILE_BYTES).map_err(|e| {
        if e.raw_os_error() == Some(libc::ELOOP) {
            refused(format!("{path}: is a symbolic link"))
        } else {
            failed(format!("{path}: {e}"))
        }
    })?;
    if looks_binary(&data) {
        return Err(failed(format!("{path}: looks binary (it has NUL bytes)")));
    }
    let text = String::from_utf8_lossy(&data);
    let all = lines(&text);
    let total = all.len() as u64;
    if start > total.max(1) {
        return Err(failed(format!(
            "start_line {start} is past the end; {path} has {total} lines"
        )));
    }
    let wanted = end.unwrap_or(total).min(total);
    let mut shown = String::new();
    let mut used = 0;
    let mut cut_lines = 0;
    let mut n = start;
    while n <= wanted && n - start < MAX_READ_LINES {
        let (line, was_cut) = cut(all[(n - 1) as usize], MAX_READ_LINE_BYTES);
        let entry = if was_cut {
            format!("{n:>6}\t{line}{CUT_MARK}\n")
        } else {
            format!("{n:>6}\t{line}\n")
        };
        let cost = json_len(&entry);
        if used + cost > MAX_READ_TEXT_BYTES {
            break;
        }
        used += cost;
        cut_lines += u64::from(was_cut);
        shown.push_str(&entry);
        n += 1;
    }
    let last = n - 1;
    Ok(FsOutcome::Read(ReadResult {
        path: path.to_owned(),
        start_line: start,
        end_line: last,
        total_lines: total,
        text: shown,
        cut_lines,
        truncated: last < wanted,
        next_line: (last < total).then_some(last + 1),
    }))
}

/// Lists a directory's entries by name. Names that are not UTF-8 are counted
/// and left out.
fn list(dir: &OwnedFd) -> io::Result<(Vec<String>, u64)> {
    // SAFETY: a valid descriptor; the duplicate is owned by the stream.
    let dup = check(unsafe { libc::fcntl(dir.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) })?;
    // SAFETY: a valid descriptor that the stream takes over.
    let stream = unsafe { libc::fdopendir(dup) };
    if stream.is_null() {
        let error = io::Error::last_os_error();
        // SAFETY: the stream did not take the descriptor.
        unsafe { libc::close(dup) };
        return Err(error);
    }
    // SAFETY: a valid stream.
    unsafe { libc::rewinddir(stream) };
    let mut names = Vec::new();
    let mut skipped = 0;
    loop {
        // SAFETY: a valid stream; the entry stays valid until the next call.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            break;
        }
        // SAFETY: d_name is a NUL-terminated name inside the entry.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        match name.to_str() {
            Ok("." | "..") => {}
            Ok(name) => names.push(name.to_owned()),
            Err(_) => skipped += 1,
        }
    }
    // SAFETY: a valid stream, closed once.
    unsafe { libc::closedir(stream) };
    Ok((names, skipped))
}

enum Flow {
    Continue,
    Stop,
}

/// Where a walk starts again.
#[derive(Clone, Copy)]
struct After<'a> {
    path: &'a str,
    /// The path itself is still to come.
    inclusive: bool,
}

/// A sorted, bounded walk that never follows a link.
struct Walk<'a> {
    after: Option<After<'a>>,
    entries: usize,
    /// The last entry looked at, for a continuation after it.
    last: Option<String>,
    /// The entry the walk stopped at without looking at it.
    stopped_at: Option<String>,
    skipped: u64,
}

type Visit<'v> = dyn FnMut(&str, &OwnedFd, &str, u64) -> Flow + 'v;

impl<'a> Walk<'a> {
    fn new(after: Option<After<'a>>) -> Self {
        Self {
            after,
            entries: 0,
            last: None,
            stopped_at: None,
            skipped: 0,
        }
    }

    fn dir(&mut self, fd: &OwnedFd, rel: &str, visit: &mut Visit<'_>) -> Flow {
        let (mut names, skipped) = match list(fd) {
            Ok(listed) => listed,
            Err(_) => {
                self.skipped += 1;
                return Flow::Continue;
            }
        };
        self.skipped += skipped;
        names.sort();
        for name in names {
            if name == ".git" {
                continue;
            }
            let path = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            if check_path(&path).is_err() {
                self.skipped += 1;
                continue;
            }
            // Entries before the continuation are not looked at, except the
            // directories that lead to it.
            let mut leads_to_after = false;
            if let Some(after) = self.after {
                match cmp_paths(&path, after.path) {
                    std::cmp::Ordering::Less if is_under(after.path, &path) => {
                        leads_to_after = true;
                    }
                    std::cmp::Ordering::Less => continue,
                    std::cmp::Ordering::Equal => leads_to_after = !after.inclusive,
                    std::cmp::Ordering::Greater => {}
                }
            }
            if !leads_to_after {
                if self.entries >= MAX_WALK_ENTRIES {
                    self.stopped_at = Some(path);
                    return Flow::Stop;
                }
                self.entries += 1;
                self.last = Some(path.clone());
            }
            let kind = match kind_at(fd, &name) {
                Ok(kind) => kind,
                Err(_) => {
                    self.skipped += 1;
                    continue;
                }
            };
            match kind {
                Kind::Directory => {
                    let Ok(child) = open_dir_at(fd, &name) else {
                        self.skipped += 1;
                        continue;
                    };
                    if let Flow::Stop = self.dir(&child, &path, visit) {
                        return Flow::Stop;
                    }
                }
                Kind::File { size, .. } if !leads_to_after => {
                    if let Flow::Stop = visit(&path, fd, &name, size) {
                        return Flow::Stop;
                    }
                }
                // Links, devices, sockets and pipes are never followed or
                // read, and a file that vanished is gone.
                _ => {}
            }
        }
        Flow::Continue
    }
}

/// Opens the directory a walk starts in. An empty path is the workspace.
fn start_dir(root: &OwnedFd, path: &str) -> Result<OwnedFd, FsOutcome> {
    if path.is_empty() {
        return open_dir_at(root, ".").map_err(|e| failed(e.to_string()));
    }
    let (dir, name, kind) = locate(root, path)?;
    match kind {
        Kind::Directory => open_dir_at(&dir, &name).map_err(|e| {
            if e.raw_os_error() == Some(libc::ELOOP) {
                refused(format!("{path}: is a symbolic link"))
            } else {
                failed(format!("{path}: {e}"))
            }
        }),
        Kind::File { .. } => Err(failed(format!("{path}: is a file, not a directory"))),
        other => Err(not_a_file(path, other)),
    }
}

fn glob_matcher(pattern: &str) -> Result<GlobMatcher, FsOutcome> {
    GlobBuilder::new(pattern)
        .literal_separator(true)
        .backslash_escape(true)
        .build()
        .map(|glob| glob.compile_matcher())
        .map_err(|e| failed(format!("the glob does not compile: {e}")))
}

/// `path` relative to `base`.
fn relative<'p>(path: &'p str, base: &str) -> &'p str {
    if base.is_empty() || path == base {
        path
    } else {
        &path[base.len() + 1..]
    }
}

fn glob(
    root: &OwnedFd,
    pattern: &str,
    path: Option<&str>,
    after: Option<&str>,
) -> Result<FsOutcome, FsOutcome> {
    let base = path.unwrap_or("");
    let matcher = glob_matcher(pattern)?;
    let dir = start_dir(root, base)?;
    let mut walk = Walk::new(after.map(|path| After {
        path,
        inclusive: false,
    }));
    let mut paths: Vec<String> = Vec::new();
    let mut used = 0;
    let mut full = false;
    let flow = walk.dir(&dir, base, &mut |path, _, _, _| {
        if !matcher.is_match(relative(path, base)) {
            return Flow::Continue;
        }
        let cost = json_len(path) + 3;
        if paths.len() >= MAX_GLOB_RESULTS || used + cost > MAX_GLOB_TEXT_BYTES {
            full = true;
            return Flow::Stop;
        }
        used += cost;
        paths.push(path.to_owned());
        Flow::Continue
    });
    let next_after = match flow {
        Flow::Continue => None,
        // The results are full: start again after the last one shown.
        Flow::Stop if full => paths.last().cloned(),
        // The walk is full: start again after the last entry looked at.
        Flow::Stop => walk.last.clone(),
    };
    Ok(FsOutcome::Glob(GlobResult {
        truncated: next_after.is_some(),
        next_after,
        paths,
    }))
}

fn compile(pattern: &str, regex: bool, case_insensitive: bool) -> Result<Regex, FsOutcome> {
    let source = if regex {
        pattern.to_owned()
    } else {
        regex::escape(pattern)
    };
    RegexBuilder::new(&source)
        .case_insensitive(case_insensitive)
        .size_limit(REGEX_SIZE_LIMIT)
        .dfa_size_limit(REGEX_SIZE_LIMIT)
        .build()
        .map_err(|e| failed(format!("the pattern does not compile: {e}")))
}

/// Which files a search looks in: a pattern with a `/` matches the path
/// below the search's directory, one without matches the file name.
struct Filter {
    matcher: GlobMatcher,
    by_name: bool,
}

impl Filter {
    fn new(pattern: &str) -> Result<Self, FsOutcome> {
        Ok(Self {
            matcher: glob_matcher(pattern)?,
            by_name: !pattern.contains('/'),
        })
    }

    fn admits(&self, path: &str, base: &str) -> bool {
        let subject = if self.by_name {
            path.rsplit('/').next().unwrap_or(path)
        } else {
            relative(path, base)
        };
        self.matcher.is_match(subject)
    }
}

struct Search {
    regex: Regex,
    filter: Option<Filter>,
    context: usize,
    skip: Option<GrepCursor>,
    base: String,
    matches: Vec<GrepMatch>,
    used: usize,
    scanned: u64,
    files_searched: u64,
    files_skipped: u64,
    /// Where to continue, once the search stopped at a limit.
    stopped_at: Option<GrepCursor>,
}

fn shown_line(line: &str) -> String {
    let (line, was_cut) = cut(line, MAX_GREP_LINE_BYTES);
    if was_cut {
        format!("{line}{CUT_MARK}")
    } else {
        line.to_owned()
    }
}

impl Search {
    fn file(&mut self, path: &str, dir: &OwnedFd, name: &str, size: u64) -> Flow {
        if let Some(filter) = &self.filter
            && !filter.admits(path, &self.base)
        {
            return Flow::Continue;
        }
        let skip_to = match &self.skip {
            Some(cursor) if cursor.path == path => cursor.line,
            _ => 0,
        };
        if size > MAX_GREP_FILE_BYTES {
            self.files_skipped += 1;
            return Flow::Continue;
        }
        if self.scanned + size > MAX_GREP_SCAN_BYTES && self.files_searched > 0 {
            self.stopped_at = Some(GrepCursor {
                path: path.to_owned(),
                line: skip_to,
            });
            return Flow::Stop;
        }
        let Ok(data) = read_file(dir, name, MAX_GREP_FILE_BYTES) else {
            self.files_skipped += 1;
            return Flow::Continue;
        };
        if looks_binary(&data) {
            self.files_skipped += 1;
            return Flow::Continue;
        }
        self.scanned += data.len() as u64;
        self.files_searched += 1;
        let text = String::from_utf8_lossy(&data);
        let all = lines(&text);
        for (index, line) in all.iter().enumerate() {
            let number = index as u64 + 1;
            if number <= skip_to || !self.regex.is_match(line) {
                continue;
            }
            let found = GrepMatch {
                path: path.to_owned(),
                line: number,
                text: shown_line(line),
                before: all[index.saturating_sub(self.context)..index]
                    .iter()
                    .map(|line| shown_line(line))
                    .collect(),
                after: all[index + 1..(index + 1 + self.context).min(all.len())]
                    .iter()
                    .map(|line| shown_line(line))
                    .collect(),
            };
            let cost = serde_json::to_vec(&found).map_or(usize::MAX, |v| v.len() + 1);
            if self.matches.len() >= MAX_GREP_MATCHES || self.used + cost > MAX_GREP_TEXT_BYTES {
                // Start again after the last match shown, or before this one
                // if none fit.
                self.stopped_at = Some(match self.matches.last() {
                    Some(last) => GrepCursor {
                        path: last.path.clone(),
                        line: last.line,
                    },
                    None => GrepCursor {
                        path: path.to_owned(),
                        line: number - 1,
                    },
                });
                return Flow::Stop;
            }
            self.used += cost;
            self.matches.push(found);
        }
        Flow::Continue
    }

    fn finish(self, walk_skipped: u64) -> FsOutcome {
        FsOutcome::Grep(GrepResult {
            matches: self.matches,
            files_searched: self.files_searched,
            files_skipped: self.files_skipped + walk_skipped,
            truncated: self.stopped_at.is_some(),
            next_cursor: self.stopped_at,
        })
    }
}

fn grep(root: &OwnedFd, mut search: Search) -> Result<FsOutcome, FsOutcome> {
    let base = search.base.clone();
    if !base.is_empty() {
        let (dir, name, kind) = locate(root, &base)?;
        match kind {
            Kind::Directory => {}
            Kind::File { size, .. } => {
                // One file: the cursor either is in it, before it or past it.
                if let Some(cursor) = &search.skip
                    && cmp_paths(&cursor.path, &base).is_gt()
                {
                    return Ok(search.finish(0));
                }
                search.file(&base, &dir, &name, size);
                return Ok(search.finish(0));
            }
            other => return Err(not_a_file(&base, other)),
        }
    }
    let dir = start_dir(root, &base)?;
    let skip = search.skip.clone();
    let mut walk = Walk::new(skip.as_ref().map(|cursor| After {
        path: &cursor.path,
        inclusive: true,
    }));
    let flow = walk.dir(&dir, &base, &mut |path, dir, name, size| {
        search.file(path, dir, name, size)
    });
    if let (Flow::Stop, None) = (&flow, &search.stopped_at) {
        // The walk stopped at an entry it did not look at yet.
        search.stopped_at = walk
            .stopped_at
            .clone()
            .map(|path| GrepCursor { path, line: 0 });
    }
    Ok(search.finish(walk.skipped))
}

#[cfg(test)]
mod tests;
