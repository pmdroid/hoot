//! A bounded reader for the plain `[tools]` entries of a `mise.toml`.
//!
//! The file is read as data and nothing in it is evaluated. Only this subset
//! counts:
//!
//! ```toml
//! [tools]
//! node = "24"
//! "bun" = '1.3.14'   # quoted keys and literal strings work too
//! rust = "stable"
//! ```
//!
//! Everything else is excluded and reported, never followed: `[env]`,
//! `[tasks]`, `[hooks]`, `[plugins]`, `[settings]`, `[alias]`, `[vars]` and
//! any other table, keys outside a table, tool tables such as `[tools.node]`
//! or `node = { version = "24", ... }`, arrays of versions, strings with
//! escapes, multi-line strings, and backends such as `npm:` or `ubi:`. A tool
//! is only a name from [`super::Tool`] with a plain version; [`Entry::request`]
//! says why anything else is not.
//!
//! The reader understands TOML's strings, comments and brackets well enough
//! to find where each table really starts, so a `[tools]` line inside a
//! task's multi-line script is not a table. A file it cannot split that way
//! is refused whole as [`Unreadable::Malformed`].
use std::collections::BTreeSet;

use super::{MAX_TEXT, Reason, Request, Tool, Unreadable};

/// The largest `mise.toml` read.
pub const MAX_BYTES: usize = 64 * 1024;

/// The most tool entries read from one file.
pub const MAX_ENTRIES: usize = 64;

/// A tool's value in `[tools]`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Value {
    /// A plain string with no escape.
    Text(String),
    /// A string with a backslash escape.
    Escaped,
    /// A table, an inline table, an array or any other value.
    Options,
    /// A dotted `tools.` key outside the `[tools]` table.
    Syntax,
}

/// One tool entry, as written.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    pub name: String,
    pub value: Value,
}

impl Entry {
    /// The approved tool and its request, or why not.
    pub fn request(&self) -> Result<(Tool, Request), Reason> {
        let tool = tool(&self.name)?;
        match &self.value {
            Value::Text(text) => Ok((tool, Request::parse(tool, text)?)),
            Value::Escaped => Err(Reason::UnsupportedVersion),
            Value::Options => Err(Reason::ToolOptions),
            Value::Syntax => Err(Reason::UnsupportedSyntax),
        }
    }
}

/// A tool by its plain name. A backend prefix is refused before the name is
/// looked at.
pub fn tool(name: &str) -> Result<Tool, Reason> {
    if name.contains(':') {
        return Err(Reason::CustomBackend);
    }
    Tool::from_name(name).ok_or(Reason::NotApproved)
}

/// What a `mise.toml` declares.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct File {
    pub entries: Vec<Entry>,
    /// The kinds of content that were not read, such as `env` or `tasks`.
    pub excluded: BTreeSet<&'static str>,
}

/// A fixed word for a table or key that is not read.
fn kind(name: &str) -> &'static str {
    match name {
        "env" => "env",
        "tasks" | "task_config" => "tasks",
        "hooks" => "hooks",
        "plugins" => "plugins",
        "settings" => "settings",
        "alias" | "tool_alias" | "shell_alias" => "alias",
        "vars" => "vars",
        "redactions" => "redactions",
        "min_version" => "min_version",
        _ => "other",
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Section {
    /// Before any table header.
    Root,
    Tools,
    /// A table that is not read.
    Skip,
}

/// Reads `bytes` as a `mise.toml`.
pub fn read(bytes: &[u8]) -> Result<File, Unreadable> {
    if bytes.len() > MAX_BYTES {
        return Err(Unreadable::TooLarge);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| Unreadable::NotText)?;
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
    {
        return Err(Unreadable::NotText);
    }
    let mut file = File::default();
    let mut section = Section::Root;
    let mut headers = BTreeSet::new();
    let mut tables = BTreeSet::new();
    for line in lines(text)? {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(header) = line.strip_prefix('[') {
            let (inner, array) = match header.strip_prefix('[') {
                Some(rest) => (rest.strip_suffix("]]"), true),
                None => (header.strip_suffix(']'), false),
            };
            let path = path(inner.ok_or(Unreadable::Malformed)?)?;
            if !array && !headers.insert(path.clone()) {
                return Err(Unreadable::Malformed);
            }
            section = match path.as_slice() {
                [tools] if tools == "tools" && !array => Section::Tools,
                [tools] if tools == "tools" => return Err(Unreadable::Malformed),
                [tools, name, ..] if tools == "tools" => {
                    // One entry per tool table, however many tables it has.
                    if tables.insert(name.clone()) {
                        push(&mut file, name, Value::Options)?;
                    }
                    Section::Skip
                }
                [first, ..] => {
                    file.excluded.insert(kind(first));
                    Section::Skip
                }
                [] => return Err(Unreadable::Malformed),
            };
            continue;
        }
        let (key, value) = split(line)?;
        let key = path(key)?;
        let value = value.trim();
        if value.is_empty() {
            return Err(Unreadable::Malformed);
        }
        match (section, key.as_slice()) {
            (Section::Skip, _) => {}
            (Section::Root, [tools, name, ..]) if tools == "tools" => {
                push(&mut file, name, Value::Syntax)?;
            }
            (Section::Root, [tools]) if tools == "tools" => {
                file.excluded.insert("inline_tools");
            }
            (Section::Root, [first, ..]) => {
                file.excluded.insert(kind(first));
            }
            (Section::Tools, [name]) => push(&mut file, name, value_of(value))?,
            (Section::Tools, [name, ..]) => push(&mut file, name, Value::Options)?,
            (_, []) => return Err(Unreadable::Malformed),
        }
    }
    Ok(file)
}

fn push(file: &mut File, name: &str, value: Value) -> Result<(), Unreadable> {
    if file.entries.len() >= MAX_ENTRIES {
        return Err(Unreadable::TooManyTools);
    }
    file.entries.push(Entry {
        name: name.to_owned(),
        value,
    });
    Ok(())
}

/// A value in `[tools]`. Only a single-line string can be a version.
fn value_of(value: &str) -> Value {
    if value.starts_with("\"\"\"") || value.starts_with("'''") {
        return Value::Options;
    }
    for quote in ['"', '\''] {
        if let Some(inner) = value
            .strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote))
        {
            if inner.contains(quote) || inner.len() > MAX_TEXT {
                return Value::Options;
            }
            if quote == '"' && inner.contains('\\') {
                return Value::Escaped;
            }
            return Value::Text(inner.to_owned());
        }
    }
    Value::Options
}

/// Splits `key = value` at the first `=` outside a quoted key.
fn split(line: &str) -> Result<(&str, &str), Unreadable> {
    let mut quote = None;
    for (at, c) in line.char_indices() {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(open), c) if c == open => quote = None,
            (None, '=') => return Ok((&line[..at], &line[at + 1..])),
            _ => {}
        }
    }
    Err(Unreadable::Malformed)
}

/// A dotted key or table name, as its parts. Bare parts are
/// `A-Z a-z 0-9 _ -`; quoted parts are taken as written.
fn path(key: &str) -> Result<Vec<String>, Unreadable> {
    let mut parts = Vec::new();
    let mut rest = key.trim();
    loop {
        let (part, after) = match rest.chars().next() {
            Some(quote @ ('"' | '\'')) => {
                let body = &rest[1..];
                let end = body.find(quote).ok_or(Unreadable::Malformed)?;
                (&body[..end], &body[end + 1..])
            }
            _ => {
                let end = rest.find(['.', ' ', '\t']).unwrap_or(rest.len());
                let part = &rest[..end];
                if part.is_empty()
                    || !part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                {
                    return Err(Unreadable::Malformed);
                }
                (part, &rest[end..])
            }
        };
        parts.push(part.to_owned());
        rest = after.trim_start();
        match rest.strip_prefix('.') {
            Some(next) => rest = next.trim_start(),
            None if rest.is_empty() => return Ok(parts),
            None => return Err(Unreadable::Malformed),
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Lex {
    Normal,
    Comment,
    Basic,
    Literal,
    MultiBasic,
    MultiLiteral,
}

/// Splits the file into logical lines: a newline ends one only outside
/// strings and brackets. Comments are dropped and strings kept as written,
/// so a line's own brackets and quotes are all that is left to read.
fn lines(text: &str) -> Result<Vec<String>, Unreadable> {
    let chars = text.chars().collect::<Vec<_>>();
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut depth = 0usize;
    let mut state = Lex::Normal;
    let triple = |at: usize, quote: char| chars[at..].starts_with(&[quote; 3]);
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        at += 1;
        match state {
            Lex::Comment if c == '\n' => {
                state = Lex::Normal;
                at -= 1;
            }
            Lex::Comment => {}
            Lex::Normal => match c {
                '#' => state = Lex::Comment,
                '"' | '\'' if triple(at - 1, c) => {
                    line.extend([c; 3]);
                    at += 2;
                    state = if c == '"' {
                        Lex::MultiBasic
                    } else {
                        Lex::MultiLiteral
                    };
                }
                '"' | '\'' => {
                    line.push(c);
                    state = if c == '"' { Lex::Basic } else { Lex::Literal };
                }
                '[' | '{' => {
                    depth += 1;
                    line.push(c);
                }
                ']' | '}' => {
                    depth = depth.checked_sub(1).ok_or(Unreadable::Malformed)?;
                    line.push(c);
                }
                '\n' if depth == 0 => lines.push(std::mem::take(&mut line)),
                '\n' | '\r' => line.push(' '),
                c => line.push(c),
            },
            Lex::Basic | Lex::Literal if c == '\n' => return Err(Unreadable::Malformed),
            Lex::Basic if c == '\\' => {
                let next = *chars.get(at).ok_or(Unreadable::Malformed)?;
                if next == '\n' {
                    return Err(Unreadable::Malformed);
                }
                line.extend([c, next]);
                at += 1;
            }
            Lex::Basic | Lex::Literal => {
                line.push(c);
                if c == if state == Lex::Basic { '"' } else { '\'' } {
                    state = Lex::Normal;
                }
            }
            Lex::MultiBasic if c == '\\' => {
                line.push(c);
                if let Some(&next) = chars.get(at) {
                    line.push(if next == '\n' { ' ' } else { next });
                    at += 1;
                }
            }
            Lex::MultiBasic | Lex::MultiLiteral => {
                let quote = if state == Lex::MultiBasic { '"' } else { '\'' };
                if c == quote && triple(at - 1, quote) {
                    // Up to two more quotes may belong to the content.
                    let mut end = at + 2;
                    while end < chars.len() && end < at + 4 && chars[end] == quote {
                        end += 1;
                    }
                    line.extend(std::iter::repeat_n(quote, end - at + 1));
                    at = end;
                    state = Lex::Normal;
                } else {
                    line.push(if c == '\n' { ' ' } else { c });
                }
            }
        }
    }
    if depth != 0 || !matches!(state, Lex::Normal | Lex::Comment) {
        return Err(Unreadable::Malformed);
    }
    lines.push(line);
    Ok(lines)
}
