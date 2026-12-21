//! Bounded host-admin MCP skill discovery and review. This code does not
//! activate skills or expose them to model-facing brokers.
use anyhow::{Context, Result, bail, ensure};
use async_trait::async_trait;
use rmcp::model::{SKILLS_EXTENSION_ID, Skill};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use url::Url;

const PROTOCOL: &str = "2026-07-28";
const MAX_PAGES: usize = 4;
const MAX_SKILLS: usize = 64;
const MAX_MARKDOWN: usize = 32 * 1024;
pub const MAX_RESPONSE: usize = 256 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Request<'a> {
    Discover,
    List(Option<&'a str>),
    ToolList(Option<&'a str>),
    Get(&'a str),
    Read(&'a str),
}

impl Request<'_> {
    pub fn method(&self) -> &'static str {
        match self {
            Self::Discover => "server/discover",
            Self::List(_) => "skills/list",
            Self::ToolList(_) => "tools/list",
            Self::Get(_) => "skills/get",
            Self::Read(_) => "resources/read",
        }
    }

    pub fn body(&self, id: u32) -> Value {
        let mut params = match self {
            Self::Discover | Self::List(None) | Self::ToolList(None) => json!({}),
            Self::List(Some(cursor)) | Self::ToolList(Some(cursor)) => json!({"cursor": cursor}),
            Self::Get(uri) | Self::Read(uri) => json!({"uri": uri}),
        };
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": PROTOCOL,
            "io.modelcontextprotocol/clientInfo": {"name": "Hoot", "version": env!("CARGO_PKG_VERSION")},
            "io.modelcontextprotocol/clientCapabilities": {}
        });
        json!({"jsonrpc":"2.0", "id":id, "method":self.method(), "params":params})
    }
}

#[async_trait]
pub trait ApprovedTransport: Send {
    /// A future production adapter must verify the actor, generation and
    /// exact reviewed HTTPS endpoint on each call, attach only its selected
    /// credential, enforce MAX_RESPONSE as bytes arrive, and never redirect.
    async fn send(&mut self, request: Request<'_>, id: u32) -> Result<Vec<u8>>;
}

#[derive(Clone, Eq, PartialEq, Serialize)]
pub struct Installation {
    pub workspace: String,
    pub generation: i64,
    pub plugin: String,
    pub connection: String,
    pub revision: i64,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct ListedSkill {
    pub uri: String,
    pub name: String,
    pub description: String,
    pub reviewable: bool,
}

#[derive(Serialize)]
pub struct Proposal {
    pub installation: Installation,
    pub uri: String,
    pub name: String,
    pub description: String,
    pub sha256: String,
    pub instructions: String,
    /// Copied from the host's approved exact read tools. No names are taken
    /// from remote metadata or text, and no remote field authorizes behavior.
    pub read_tools: BTreeMap<String, String>,
}

pub struct Review<T> {
    transport: T,
    installation: Installation,
    next: u32,
}

pub(super) async fn complete(
    transport: &mut impl ApprovedTransport,
    request: Request<'_>,
    id: u32,
) -> Result<Value> {
    let bytes = transport
        .send(request, id)
        .await
        .map_err(|_| anyhow::anyhow!("MCP review request failed"))?;
    ensure!(
        bytes.len() <= MAX_RESPONSE,
        "MCP review response exceeds budget"
    );
    let mut reply: Value = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("invalid MCP review response"))?;
    ensure!(
        reply["jsonrpc"] == "2.0"
            && reply["id"] == id
            && reply.get("error").is_none()
            && reply["result"].is_object(),
        "invalid MCP review response"
    );
    let result = reply["result"].take();
    ensure!(
        result["resultType"] == "complete"
            && result.get("requestState").is_none()
            && result.get("inputRequests").is_none()
            && result["ttlMs"].as_u64().is_some()
            && matches!(result["cacheScope"].as_str(), Some("public" | "private")),
        "MCP review request did not return a complete snapshot"
    );
    Ok(result)
}

impl<T: ApprovedTransport> Review<T> {
    pub async fn negotiate(transport: T, installation: Installation) -> Result<Self> {
        let mut this = Self {
            transport,
            installation,
            next: 1,
        };
        let found = this.call(Request::Discover).await?;
        ensure!(
            found["capabilities"]["resources"].is_object()
                && found["capabilities"]["extensions"][SKILLS_EXTENSION_ID].is_object()
                && found
                    .get("acceptedVersion")
                    .is_none_or(|version| version == PROTOCOL)
                && found["supportedVersions"]
                    .as_array()
                    .is_some_and(|versions| versions.iter().any(|version| version == PROTOCOL)),
            "server has not negotiated MCP Skills"
        );
        Ok(this)
    }

    async fn call(&mut self, request: Request<'_>) -> Result<Value> {
        let id = self.next;
        self.next = self.next.checked_add(1).context("MCP request budget")?;
        complete(&mut self.transport, request, id).await
    }

    pub async fn list(&mut self) -> Result<Vec<ListedSkill>> {
        let mut cursor = None;
        let mut cursors = HashSet::new();
        let mut uris = HashSet::new();
        let mut list = vec![];
        for _ in 0..MAX_PAGES {
            let result = self.call(Request::List(cursor.as_deref())).await?;
            let page = result["skills"]
                .as_array()
                .context("invalid MCP skill list")?;
            ensure!(
                list.len() + page.len() <= MAX_SKILLS,
                "MCP skill list exceeds budget"
            );
            for value in page {
                let meta = metadata(value)?;
                ensure!(uris.insert(meta.uri.clone()), "duplicate MCP skill URI");
                list.push(ListedSkill {
                    reviewable: manifest(value, &meta.uri).is_ok() && base_frontmatter(value),
                    ..meta
                });
            }
            let Some(next) = result.get("nextCursor") else {
                return Ok(list);
            };
            let next = next
                .as_str()
                .filter(|next| !next.is_empty() && next.len() <= 512 && plain(next))
                .context("invalid MCP cursor")?;
            ensure!(cursors.insert(next.to_owned()), "repeated MCP cursor");
            cursor = Some(next.to_owned());
        }
        bail!("MCP skill list exceeds page budget")
    }

    pub async fn preview(
        &mut self,
        uri: &str,
        selected_read_tools: &[String],
        current_read_tools: &BTreeMap<String, String>,
    ) -> Result<Proposal> {
        uri_name(uri).context("invalid MCP skill URI")?;
        let mut read_tools = BTreeMap::new();
        ensure!(
            selected_read_tools.len() <= 16,
            "too many reviewed skill tools"
        );
        for name in selected_read_tools {
            let revision = current_read_tools
                .get(name)
                .context("skill tool is not approved for reading")?;
            ensure!(
                read_tools.insert(name.clone(), revision.clone()).is_none(),
                "duplicate skill tool"
            );
        }
        let result = self.call(Request::Get(uri)).await?;
        let entry = &result["skill"];
        let meta = metadata(entry)?;
        ensure!(meta.uri == uri, "MCP returned a different skill URI");
        ensure!(base_frontmatter(entry), "unsupported MCP skill frontmatter");
        let (expected, bytes) = manifest(entry, uri)?;
        let content = self.call(Request::Read(uri)).await?;
        let items = content["contents"]
            .as_array()
            .context("invalid MCP skill content")?;
        let [item] = items.as_slice() else {
            bail!("expected one MCP skill text resource");
        };
        ensure!(
            item["uri"] == uri
                && item.get("blob").is_none()
                && item.get("mimeType").is_none_or(|kind| matches!(
                    kind.as_str(),
                    Some("text/markdown" | "text/plain")
                )),
            "unexpected MCP skill resource"
        );
        let instructions = item["text"]
            .as_str()
            .context("expected MCP skill Markdown")?;
        ensure!(
            instructions.len() == bytes && digest(instructions.as_bytes()) == expected,
            "MCP skill content changed during review"
        );
        ensure!(
            document_frontmatter(instructions)? == [meta.name.as_str(), meta.description.as_str()],
            "MCP skill frontmatter differs from its manifest"
        );
        Ok(Proposal {
            installation: self.installation.clone(),
            uri: uri.to_owned(),
            name: meta.name,
            description: meta.description,
            sha256: expected,
            instructions: instructions.to_owned(),
            read_tools,
        })
    }
}

fn digest(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn unsafe_character(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn plain(text: &str) -> bool {
    !text.chars().any(unsafe_character)
}

pub(crate) fn uri_name(uri: &str) -> Option<&str> {
    if uri.len() > 512 || !uri.is_ascii() || uri.contains(['%', '\\']) {
        return None;
    }
    let parsed = Url::parse(uri).ok()?;
    if matches!(parsed.scheme(), "file" | "data" | "javascript")
        || parsed.cannot_be_a_base()
        || parsed.as_str() != uri
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return None;
    }
    let root = uri.split_once("://")?.1.strip_suffix("/SKILL.md")?;
    if root.split('/').any(|part| matches!(part, "" | "." | "..")) {
        return None;
    }
    let name = root.rsplit('/').next()?;
    ((1..=64).contains(&name.len())
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
    .then_some(name)
}

fn metadata(entry: &Value) -> Result<ListedSkill> {
    let wire: Skill = serde_json::from_value(entry.clone())
        .map_err(|_| anyhow::anyhow!("invalid MCP skill manifest"))?;
    wire.validate()
        .map_err(|_| anyhow::anyhow!("invalid MCP skill manifest"))?;
    let uri = entry["uri"].as_str().context("invalid MCP skill URI")?;
    let name = uri_name(uri).context("invalid MCP skill URI")?;
    let fm = &entry["frontmatter"];
    let description = fm["description"]
        .as_str()
        .context("invalid MCP skill description")?;
    ensure!(
        fm["name"] == name
            && !description.is_empty()
            && description.len() <= 1024
            && plain(description),
        "invalid MCP skill frontmatter"
    );
    Ok(ListedSkill {
        uri: uri.into(),
        name: name.into(),
        description: description.into(),
        reviewable: false,
    })
}

fn base_frontmatter(entry: &Value) -> bool {
    entry["frontmatter"].as_object().is_some_and(|fields| {
        fields.len() == 2 && fields.contains_key("name") && fields.contains_key("description")
    })
}

fn manifest(entry: &Value, uri: &str) -> Result<(String, usize)> {
    let files = entry["resources"]
        .as_array()
        .context("dynamic MCP skills cannot be reviewed")?;
    let [file] = files.as_slice() else {
        bail!("only a single SKILL.md can be reviewed");
    };
    let checksum = file["digest"]
        .as_str()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .context("missing MCP skill digest")?;
    let size = file["size"]
        .as_u64()
        .filter(|size| (1..=MAX_MARKDOWN as u64).contains(size))
        .context("invalid MCP skill size")?;
    ensure!(
        file["uri"] == uri
            && checksum.len() == 64
            && checksum
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
        "invalid MCP skill resource manifest"
    );
    Ok((checksum.into(), size as usize))
}

/// The experiment accepts only a strict two-field YAML subset: simple plain
/// scalars and no tags, aliases, additional keys or executable directives.
fn document_frontmatter(text: &str) -> Result<[&str; 2]> {
    ensure!(
        !text
            .chars()
            .any(|c| !matches!(c, '\n' | '\r' | '\t') && unsafe_character(c)),
        "invalid control character in MCP skill"
    );
    let mut lines = text.lines();
    ensure!(lines.next() == Some("---"), "missing MCP skill frontmatter");
    let mut name = None;
    let mut description = None;
    let mut indentation = None;
    for line in lines.by_ref() {
        if line == "---" {
            ensure!(
                lines.any(|line| !line.trim().is_empty()),
                "MCP skill has no instructions"
            );
            return Ok([
                name.context("missing MCP skill name")?,
                description.context("missing MCP skill description")?,
            ]);
        }
        let trimmed = line.trim_start_matches(' ');
        let width = line.len() - trimmed.len();
        ensure!(
            *indentation.get_or_insert(width) == width,
            "inconsistent MCP skill frontmatter indentation"
        );
        let (key, value) = trimmed
            .split_once(": ")
            .context("unsupported MCP skill frontmatter")?;
        let value = value.trim();
        // Reject scalars that YAML might resolve as bool/null/numbers or fold.
        ensure!(
            value
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphabetic)
                && !matches!(
                    value.to_ascii_lowercase().as_str(),
                    "null" | "true" | "false" | "y" | "n" | "yes" | "no" | "on" | "off"
                )
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b" ._,()+/-".contains(&b)),
            "unsupported MCP skill scalar"
        );
        match key {
            "name" if name.is_none() => name = Some(value),
            "description" if description.is_none() => description = Some(value),
            _ => bail!("unsupported MCP skill frontmatter"),
        }
    }
    bail!("unterminated MCP skill frontmatter")
}
