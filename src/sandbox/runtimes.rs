//! Which language runtimes a sandbox job gets beyond the guest image, and
//! the exact, verified artifacts behind them.
//!
//! The guest image carries Python, Node.js, Git, ripgrep, the shell tools,
//! Debian's `build-essential`, Chromium with Playwright and a pinned `mise`.
//! Every other toolchain stays out of the image. A job that needs one gets
//! it from a [`Selection`] the host makes before the VM boots:
//!
//! 1. **The image's own runtimes** when nothing else asks: no repository, no
//!    file, no installation default and no start request.
//! 2. **A trusted installation default** ([`Trusted::default`]), which the
//!    operator sets in `HOOT_SANDBOX_TOOLS_DEFAULT`.
//! 3. **A repository's root `mise.toml`**, read only from the pinned baseline
//!    Hoot seeded on the host ([`Baseline::of`]), never from the guest.
//! 4. **Scratch tool versions at start**, only those the operator allowlisted
//!    in `HOOT_SANDBOX_TOOLS_START`. With a repository, its file decides.
//!
//! [`declare`] reads `mise.toml` as data: a bounded subset of plain
//! `[tools]` entries. Nothing in the file is evaluated, here or anywhere on
//! the host. Hooks, tasks, environment expansion, templates, custom
//! backends, plugins, tool options and URLs are excluded and reported.
//! Only tools whose source the operator approved in
//! `HOOT_SANDBOX_TOOL_SOURCES` can be selected; with none approved, which is
//! the default, nothing is ever downloaded.
//!
//! [`resolve`] turns each selected request (a version, a prefix such as
//! `24`, or a channel such as `lts` or `stable`) into one exact version for
//! [`PLATFORM`], the artifact's URL and the digest its approved source
//! publishes, once per run. Every fetch asks the sandbox policy first
//! ([`crate::sandbox::policy::Action::Fetch`]), goes only to an approved
//! HTTPS host through [`crate::egress`], follows no redirect, sends no body
//! and no header the guest could choose, and stops at a byte limit, a
//! deadline or a revocation. A guest edit cannot change a running job's
//! selection or authorize a download: the selection and its plan are made
//! and kept on the host, from host inputs only.
//!
//! Every rejected or unavailable tool is reported with a fixed reason, so a
//! job says what it lacks instead of guessing. npm dependencies are not
//! runtimes: neither a `mise.toml` entry nor a lockfile in the guest grants
//! access to a package. They need their own approved lockfile and digest.
//!
//! The plan's artifacts are cached, verified and provided to the guest
//! read-only by the runtime cache (PAS-4551). See docs/sandbox.md.
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;

use serde::Serialize;

pub mod declare;
pub mod resolve;

#[cfg(test)]
mod tests;

/// The guest's platform, in the words the sources use for it.
pub const PLATFORM: &str = "linux-x64";

/// The most tools one selection holds, from all of its inputs.
pub const MAX_TOOLS: usize = 16;

/// The longest tool name or request text read from any input.
const MAX_TEXT: usize = 64;

/// A runtime with an operator-approved source. Nothing else can be selected.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Tool {
    Bun,
    Node,
    Rust,
}

impl Tool {
    pub const ALL: [Tool; 3] = [Tool::Bun, Tool::Node, Tool::Rust];

    pub fn name(self) -> &'static str {
        match self {
            Self::Bun => "bun",
            Self::Node => "node",
            Self::Rust => "rust",
        }
    }

    /// The tool `mise.toml` names exactly this way. Aliases, backends and
    /// other spellings are not tools here.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.name() == name)
    }
}

/// A release number with three parts.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Version(pub u64, pub u64, pub u64);

impl Version {
    /// `X.Y.Z` in plain decimal.
    pub fn parse(text: &str) -> Option<Self> {
        match numbers(text)?.as_slice() {
            [major, minor, patch] => Some(Self(*major, *minor, *patch)),
            _ => None,
        }
    }

    fn starts_with(self, prefix: &[u64]) -> bool {
        [self.0, self.1, self.2].starts_with(prefix)
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// One to three plain decimal parts separated by dots, each at most nine
/// digits and without a sign or leading zero.
fn numbers(text: &str) -> Option<Vec<u64>> {
    let parts = text.split('.').collect::<Vec<_>>();
    if !(1..=3).contains(&parts.len()) {
        return None;
    }
    parts
        .into_iter()
        .map(|part| {
            let plain = (1..=9).contains(&part.len())
                && part.bytes().all(|b| b.is_ascii_digit())
                && (part == "0" || !part.starts_with('0'));
            plain.then(|| part.parse().ok()).flatten()
        })
        .collect()
}

/// What a selection asks of a tool, before it is resolved.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Request {
    /// One exact version.
    Exact(Version),
    /// The newest version that starts with these parts, such as `24` or
    /// `1.85`.
    Prefix(Vec<u64>),
    /// The newest release.
    Latest,
    /// Node.js: the newest long-term support release.
    Lts,
    /// Rust: the current stable channel.
    Stable,
}

impl Request {
    /// Reads a request for `tool`. Each tool takes its own small grammar.
    pub fn parse(tool: Tool, text: &str) -> Result<Self, Reason> {
        if text.is_empty() || text.len() > MAX_TEXT || !text.is_ascii() {
            return Err(Reason::UnsupportedVersion);
        }
        if text.contains("{{") || text.contains("{%") {
            return Err(Reason::Template);
        }
        if text.contains('$') {
            return Err(Reason::EnvironmentExpansion);
        }
        let request = match text {
            "latest" if tool == Tool::Rust => Self::Stable,
            "latest" => Self::Latest,
            "lts" if tool == Tool::Node => Self::Lts,
            "stable" if tool == Tool::Rust => Self::Stable,
            _ => match numbers(text).ok_or(Reason::UnsupportedVersion)?.as_slice() {
                [major, minor, patch] => Self::Exact(Version(*major, *minor, *patch)),
                // Rust publishes channels for X.Y and X.Y.Z, not for X.
                [_] if tool == Tool::Rust => return Err(Reason::UnsupportedVersion),
                prefix => Self::Prefix(prefix.to_vec()),
            },
        };
        Ok(request)
    }
}

impl std::fmt::Display for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exact(version) => write!(f, "{version}"),
            Self::Prefix(parts) => {
                let parts = parts.iter().map(u64::to_string).collect::<Vec<_>>();
                f.write_str(&parts.join("."))
            }
            Self::Latest => f.write_str("latest"),
            Self::Lts => f.write_str("lts"),
            Self::Stable => f.write_str("stable"),
        }
    }
}

impl Serialize for Request {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// Where a selected or rejected tool came from.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// `HOOT_SANDBOX_TOOLS_DEFAULT`.
    Installation,
    /// The repository's root `mise.toml` at its pinned baseline.
    Repository,
    /// `sandbox_start`, within `HOOT_SANDBOX_TOOLS_START`.
    Start,
}

/// Why a tool was not selected or not resolved. Each is a fixed word, safe
/// to log and to show.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// Not a tool with an approved source on this host.
    NotApproved,
    /// A backend such as `npm:`, `ubi:`, `cargo:` or `github:`.
    CustomBackend,
    /// A table, an array or another value that is not a plain version.
    ToolOptions,
    /// A version this tool's grammar does not take.
    UnsupportedVersion,
    /// A `{{ }}` or `{% %}` template.
    Template,
    /// A `$` expansion.
    EnvironmentExpansion,
    /// Syntax outside the subset, such as a dotted `tools.` key.
    UnsupportedSyntax,
    /// The tool is named twice.
    Duplicate,
    /// A start request outside the operator's allowlist.
    NotAllowlisted,
    /// A start request with a repository, whose file decides.
    RepositorySelects,
    /// More tools than [`MAX_TOOLS`].
    TooMany,
    /// The source has no release that matches, for [`PLATFORM`].
    Unavailable,
    /// The sandbox policy stopped the fetch, or the run was cancelled.
    Revoked,
    /// The destination was not an approved HTTPS host or not public.
    SourceRefused,
    /// The source answered with a redirect, which is never followed.
    SourceRedirect,
    /// The answer was larger than its limit.
    SourceTooLarge,
    /// The source did not answer in time or with success.
    SourceFailed,
    /// The answer was not in the source's format, or named another artifact.
    SourceUnreadable,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotApproved => "not_approved",
            Self::CustomBackend => "custom_backend",
            Self::ToolOptions => "tool_options",
            Self::UnsupportedVersion => "unsupported_version",
            Self::Template => "template",
            Self::EnvironmentExpansion => "environment_expansion",
            Self::UnsupportedSyntax => "unsupported_syntax",
            Self::Duplicate => "duplicate",
            Self::NotAllowlisted => "not_allowlisted",
            Self::RepositorySelects => "repository_selects",
            Self::TooMany => "too_many_tools",
            Self::Unavailable => "unavailable",
            Self::Revoked => "revoked",
            Self::SourceRefused => "source_refused",
            Self::SourceRedirect => "source_redirect",
            Self::SourceTooLarge => "source_too_large",
            Self::SourceFailed => "source_failed",
            Self::SourceUnreadable => "source_unreadable",
        }
    }
}

/// A tool that was asked for and is not provided.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Rejected {
    /// The name as asked, when it is a plain name; otherwise `(unnamed)`.
    pub tool: String,
    pub origin: Origin,
    pub reason: Reason,
}

/// A plain name to show for a rejected tool. A name that is not plain text
/// is never repeated.
fn shown(name: &str) -> String {
    let plain = (1..=MAX_TEXT).contains(&name.len())
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:@/+".contains(&b));
    if plain {
        name.to_owned()
    } else {
        "(unnamed)".to_owned()
    }
}

/// What the operator trusts, from the service's environment.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Trusted {
    /// `HOOT_SANDBOX_TOOL_SOURCES`: tools whose approved source may be
    /// fetched. Empty by default, so nothing is downloaded until the
    /// operator opts in.
    pub sources: BTreeSet<Tool>,
    /// `HOOT_SANDBOX_TOOLS_DEFAULT`: what every job gets in place of the
    /// image's runtime when nothing else asks.
    pub default: Vec<(Tool, Request)>,
    /// `HOOT_SANDBOX_TOOLS_START`: what `sandbox_start` may ask for in a
    /// scratch workspace. `None` as the request allows any request.
    pub start: Vec<(Tool, Option<Request>)>,
}

/// A setting that could not be read, by its variable's name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Invalid(pub &'static str);

impl std::fmt::Display for Invalid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} is not a list of approved tools with versions (see docs/sandbox.md)",
            self.0
        )
    }
}

impl std::error::Error for Invalid {}

impl Trusted {
    /// Reads the three settings. Entries are separated by spaces or commas:
    /// `node,rust` for sources, `node@24 rust@stable` for the default and
    /// `node@22 node@24 bun@*` for the start allowlist. A default or
    /// allowlist entry needs an approved source.
    pub fn from_env(get: impl Fn(&str) -> Option<OsString>) -> Result<Self, Invalid> {
        let read = |name: &'static str| -> Result<Vec<String>, Invalid> {
            let Some(value) = get(name) else {
                return Ok(Vec::new());
            };
            let value = value.into_string().map_err(|_| Invalid(name))?;
            Ok(value
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|item| !item.is_empty())
                .map(str::to_owned)
                .collect())
        };
        let mut trusted = Self::default();
        const SOURCES: &str = "HOOT_SANDBOX_TOOL_SOURCES";
        for name in read(SOURCES)? {
            trusted
                .sources
                .insert(Tool::from_name(&name).ok_or(Invalid(SOURCES))?);
        }
        let entry = |name: &'static str, item: &str, any: bool| {
            let (tool, request) = item.split_once('@').ok_or(Invalid(name))?;
            let tool = Tool::from_name(tool)
                .filter(|tool| trusted.sources.contains(tool))
                .ok_or(Invalid(name))?;
            let request = match request {
                "*" if any => None,
                text => Some(Request::parse(tool, text).map_err(|_| Invalid(name))?),
            };
            Ok::<_, Invalid>((tool, request))
        };
        const DEFAULT: &str = "HOOT_SANDBOX_TOOLS_DEFAULT";
        let mut default = Vec::new();
        for item in read(DEFAULT)? {
            let (tool, request) = entry(DEFAULT, &item, false)?;
            if default.iter().any(|(seen, _)| *seen == tool) {
                return Err(Invalid(DEFAULT));
            }
            default.push((tool, request.ok_or(Invalid(DEFAULT))?));
        }
        const START: &str = "HOOT_SANDBOX_TOOLS_START";
        let mut start = Vec::new();
        for item in read(START)? {
            start.push(entry(START, &item, true)?);
        }
        if default.len() > MAX_TOOLS || start.len() > MAX_TOOLS * 4 {
            return Err(Invalid(DEFAULT));
        }
        trusted.default = default;
        trusted.start = start;
        Ok(trusted)
    }

    fn allows(&self, tool: Tool, request: &Request) -> bool {
        self.start.iter().any(|(allowed, exact)| {
            *allowed == tool && exact.as_ref().is_none_or(|exact| exact == request)
        })
    }
}

/// A repository's root `mise.toml` at its pinned baseline, as the host
/// seeded it. `None` when the baseline has no such file.
#[derive(Clone, Copy, Debug, Default)]
pub struct Baseline<'a>(Option<&'a [u8]>);

/// Why a baseline's `mise.toml` was not read. Fixed words.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Unreadable {
    /// A link or another entry that is not a regular file.
    NotAFile,
    /// The tree's content does not match the binding's manifest.
    Mismatch,
    TooLarge,
    /// Not UTF-8 text, or it holds a NUL or control character.
    NotText,
    /// An unterminated string or bracket, a key without a value, or a
    /// repeated table.
    Malformed,
    /// More than [`declare::MAX_ENTRIES`] tool entries.
    TooManyTools,
}

impl Unreadable {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotAFile => "mise_toml_not_a_file",
            Self::Mismatch => "mise_toml_mismatch",
            Self::TooLarge => "mise_toml_too_large",
            Self::NotText => "mise_toml_not_text",
            Self::Malformed => "mise_toml_malformed",
            Self::TooManyTools => "mise_toml_too_many_tools",
        }
    }
}

/// The file Hoot reads, at the repository's root and nowhere else.
pub const MISE_TOML: &str = "mise.toml";

impl<'a> Baseline<'a> {
    /// The root `mise.toml` of a seeded repository, checked against the
    /// digest its binding recorded. Never read from a guest.
    pub fn of(seeded: &'a super::seed::Seeded) -> Result<Self, Unreadable> {
        Self::from_tree(&seeded.tree, &seeded.binding.manifest)
    }

    pub(crate) fn from_tree(
        tree: &'a super::seed::tree::Tree,
        manifest: &super::seed::tree::Manifest,
    ) -> Result<Self, Unreadable> {
        use super::seed::tree::{MODE_EXECUTABLE, MODE_FILE, Node, sha256};
        let (Some(entry), node) = (manifest.get(MISE_TOML), tree.nodes.get(MISE_TOML)) else {
            return match tree.nodes.contains_key(MISE_TOML) {
                true => Err(Unreadable::Mismatch),
                false => Ok(Self(None)),
            };
        };
        if entry.mode != MODE_FILE && entry.mode != MODE_EXECUTABLE {
            return Err(Unreadable::NotAFile);
        }
        let Some(Node::File { content, .. }) = node else {
            return Err(Unreadable::Mismatch);
        };
        if sha256(content) != entry.sha256 || content.len() as u64 != entry.size {
            return Err(Unreadable::Mismatch);
        }
        Ok(Self(Some(content)))
    }

    /// A baseline from bytes the host already trusts, for tests and for a
    /// caller that checked them itself.
    pub fn trusted(bytes: Option<&'a [u8]>) -> Self {
        Self(bytes)
    }
}

/// A selected tool.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Selected {
    pub request: Request,
    pub origin: Origin,
}

/// What one job asks for, before resolution. Made once, on the host.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct Selection {
    /// Tools to resolve. Empty means the image's own runtimes.
    pub tools: BTreeMap<Tool, Selected>,
    pub rejected: Vec<Rejected>,
    /// Parts of the repository's `mise.toml` that were not read, by kind,
    /// such as `env`, `tasks` or `hooks`.
    pub excluded: Vec<&'static str>,
    /// Why the repository's `mise.toml` could not be read at all.
    pub unreadable: Option<Unreadable>,
}

impl Selection {
    fn reject(&mut self, tool: &str, origin: Origin, reason: Reason) {
        let tool = shown(tool);
        if !self
            .rejected
            .iter()
            .any(|r| r.tool == tool && r.origin == origin)
        {
            self.rejected.push(Rejected {
                tool,
                origin,
                reason,
            });
        }
    }

    fn take(&mut self, trusted: &Trusted, tool: Tool, request: Request, origin: Origin) {
        if !trusted.sources.contains(&tool) {
            return self.reject(tool.name(), origin, Reason::NotApproved);
        }
        if !self.tools.contains_key(&tool) && self.tools.len() >= MAX_TOOLS {
            return self.reject(tool.name(), origin, Reason::TooMany);
        }
        self.tools.insert(tool, Selected { request, origin });
    }
}

/// Makes the job's selection from its trusted inputs: the installation
/// default, then the repository's baseline file, then allowlisted start
/// requests for scratch. A later input replaces an earlier one per tool.
/// `start` holds `sandbox_start`'s requested tools as name and version.
pub fn select(
    trusted: &Trusted,
    repository: Option<Baseline<'_>>,
    start: &[(String, String)],
) -> Selection {
    let mut selection = Selection::default();
    for (tool, request) in &trusted.default {
        selection.take(trusted, *tool, request.clone(), Origin::Installation);
    }
    if let Some(Baseline(Some(bytes))) = repository {
        match declare::read(bytes) {
            Err(unreadable) => selection.unreadable = Some(unreadable),
            Ok(file) => {
                selection.excluded = file.excluded.into_iter().collect();
                let mut seen = BTreeSet::new();
                let duplicates = file
                    .entries
                    .iter()
                    .filter(|entry| !seen.insert(entry.name.as_str()))
                    .map(|entry| entry.name.clone())
                    .collect::<BTreeSet<_>>();
                for entry in file.entries {
                    if duplicates.contains(&entry.name) {
                        selection.reject(&entry.name, Origin::Repository, Reason::Duplicate);
                        continue;
                    }
                    match entry.request() {
                        Ok((tool, request)) => {
                            selection.take(trusted, tool, request, Origin::Repository)
                        }
                        Err(reason) => selection.reject(&entry.name, Origin::Repository, reason),
                    }
                }
            }
        }
    }
    for (index, (name, text)) in start.iter().enumerate() {
        let parsed = if repository.is_some() {
            Err(Reason::RepositorySelects)
        } else if index >= MAX_TOOLS {
            Err(Reason::TooMany)
        } else {
            declare::tool(name).and_then(|tool| {
                let request = Request::parse(tool, text)?;
                match trusted.allows(tool, &request) {
                    true => Ok((tool, request)),
                    false => Err(Reason::NotAllowlisted),
                }
            })
        };
        match parsed {
            Ok((tool, request)) => selection.take(trusted, tool, request, Origin::Start),
            Err(reason) => selection.reject(name, Origin::Start, reason),
        }
    }
    selection
}
