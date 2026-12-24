use super::{Read, Snapshot, valid_path};
use crate::tools::{RepoFile, RepoFindFiles, RepoSearch};
use globset::{GlobBuilder, GlobMatcher};
use regex::RegexBuilder;
use serde_json::{Value, json};
use std::ops::Bound::{Excluded, Unbounded};

const MATCHES: usize = 12;
const PATHS: usize = 20;
const DEFAULT_LINES: usize = 24;
const MAX_LINES: usize = 80;
const LINE_BYTES: usize = 240;
const FILE_JSON_BYTES: usize = 6 * 1024;

pub(crate) fn valid_filter(prefix: Option<&str>, glob: Option<&str>) -> bool {
    prefix.is_none_or(|path| valid_path(path.strip_suffix('/').unwrap_or(path)))
        && glob.is_none_or(|pattern| {
            !pattern.trim().is_empty()
                && pattern.len() <= 160
                && !pattern.chars().any(char::is_control)
        })
}

struct Files<'a> {
    prefix: Option<&'a str>,
    glob: Option<GlobMatcher>,
}

impl<'a> Files<'a> {
    fn new(prefix: Option<&'a str>, pattern: Option<&str>) -> Result<Self, globset::Error> {
        let glob = pattern
            .map(|pattern| {
                let pattern = if pattern.contains('/') {
                    pattern.to_owned()
                } else {
                    format!("**/{pattern}")
                };
                GlobBuilder::new(&pattern)
                    .literal_separator(true)
                    .build()
                    .map(|glob| glob.compile_matcher())
            })
            .transpose()?;
        Ok(Self { prefix, glob })
    }

    fn includes(&self, path: &str) -> bool {
        self.prefix.is_none_or(|prefix| path.starts_with(prefix))
            && self.glob.as_ref().is_none_or(|glob| glob.is_match(path))
    }
}

impl Snapshot {
    pub(super) fn query(&self, repo: &str, query: Read) -> Value {
        let result = match query {
            Read::Clone(_) => Ok(json!({"status":"ready","files":self.files.len()})),
            Read::Search(args) => self.search(args),
            Read::FindFiles(args) => self.find_files(args),
            Read::File(args) => Ok(self.read_file(args)),
        };
        let mut result = result.unwrap_or_else(
            |reason| json!({"status":"invalid_pattern","reason":reason,"operation_failed":true}),
        );
        result["repository"] = json!(repo);
        result["commit"] = json!(self.commit);
        result
    }

    fn search(&self, args: RepoSearch) -> Result<Value, &'static str> {
        let files = Files::new(args.path_prefix.as_deref(), args.glob.as_deref())
            .map_err(|_| "invalid_glob")?;
        let expression = args
            .regex
            .then(|| {
                RegexBuilder::new(&args.pattern)
                    .size_limit(256 * 1024)
                    .dfa_size_limit(256 * 1024)
                    .build()
            })
            .transpose()
            .map_err(|_| "invalid_regex")?;
        let query = &args.pattern;
        let expression = &expression;
        let matches = self.files.iter()
            .filter(|(path, _)| files.includes(path))
            .flat_map(|(path, text)| text.lines().enumerate().filter_map(move |(index, line)| {
                let found = match expression {
                    Some(regex) => regex.find(line).map(|found| found.start()),
                    None => line.find(query),
                }?;
                let mut start = found.saturating_sub(LINE_BYTES / 3);
                if line.len() <= LINE_BYTES {
                    start = 0;
                }
                while !line.is_char_boundary(start) {
                    start -= 1;
                }
                Some(json!({"path":path,"line":index + 1,"text":clip(&line[start..], LINE_BYTES),"column":line[..found].chars().count() + 1}))
            }))
            .take(MATCHES + 1)
            .collect::<Vec<_>>();
        Ok(
            json!({"status":"ready","matches":&matches[..matches.len().min(MATCHES)],"more":matches.len()>MATCHES}),
        )
    }

    fn find_files(&self, args: RepoFindFiles) -> Result<Value, &'static str> {
        let prefix = args.path.as_deref().map_or_else(String::new, |path| {
            format!("{}/", path.trim_end_matches('/'))
        });
        let files = Files::new(Some(&prefix), args.glob.as_deref()).map_err(|_| "invalid_glob")?;
        if args.glob.is_some() {
            let after = args.after_path.as_deref().map_or(Unbounded, Excluded);
            let paths = self
                .files
                .range::<str, _>((after, Unbounded))
                .map(|(path, _)| path.clone())
                .filter(|path| files.includes(path))
                .take(PATHS + 1)
                .map(|path| (path, "file"));
            return Ok(page(paths));
        }
        let children: std::collections::BTreeMap<_, _> = self
            .files
            .range::<str, _>((std::ops::Bound::Included(prefix.as_str()), Unbounded))
            .map(|(path, _)| path)
            .map_while(|path| path.strip_prefix(&prefix))
            .map(|rest| match rest.split_once('/') {
                Some((directory, _)) => (format!("{prefix}{directory}"), "directory"),
                None => (format!("{prefix}{rest}"), "file"),
            })
            .collect();
        let entries = children
            .into_iter()
            .filter(|(path, _)| args.after_path.as_ref().is_none_or(|after| path > after));
        let mut result = page(entries);
        result["path"] = json!(args.path);
        Ok(result)
    }

    fn read_file(&self, args: RepoFile) -> Value {
        let Some(text) = self.files.get(&args.path) else {
            return json!({"status":"file_unavailable","path":args.path});
        };
        let first = args.start_line as usize;
        let requested = args
            .end_line
            .map_or(usize::MAX, |last| last as usize - first + 1);
        let page = args.end_line.map_or(DEFAULT_LINES, |_| MAX_LINES);
        let mut lines = text.lines().skip(first - 1).take(requested).peekable();
        let mut excerpt = Vec::new();
        let mut bytes_left = FILE_JSON_BYTES;
        let mut truncated_line = None;
        while excerpt.len() < page
            && let Some(&line) = lines.peek()
        {
            let bytes = json!(line).to_string().len() + 1;
            if bytes <= bytes_left {
                excerpt.push(line);
                bytes_left -= bytes;
                lines.next();
            } else if excerpt.is_empty() {
                excerpt.push(clip(line, (FILE_JSON_BYTES - 3) / 6));
                truncated_line = Some(first);
                lines.next();
                break;
            } else {
                break;
            }
        }
        let next = lines.peek().map(|_| first + excerpt.len());
        let end_line = (!excerpt.is_empty()).then(|| first + excerpt.len() - 1);
        json!({
            "status":"ready","path":args.path,"start_line":first,"end_line":end_line,
            "lines":excerpt,"next_line":next,"truncated_line":truncated_line
        })
    }
}

fn page(entries: impl Iterator<Item = (String, &'static str)>) -> Value {
    let entries: Vec<_> = entries.take(PATHS + 1).collect();
    let next = (entries.len() > PATHS).then(|| entries[PATHS - 1].0.as_str());
    let entries: Vec<_> = entries
        .iter()
        .take(PATHS)
        .map(|(path, kind)| json!({"path":path,"kind":kind}))
        .collect();
    json!({"status":"ready","entries":entries,"next_after_path":next})
}

fn clip(text: &str, max: usize) -> &str {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}
