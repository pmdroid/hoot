//! Typed extra operations. Only Hoot supplies the credentials and destinations.
use rig_core::schemars::JsonSchema;
use serde::{Deserialize, Serialize};
pub(crate) fn issue_key(id: &str) -> anyhow::Result<(&str, i32)> {
    use anyhow::{Context, ensure};
    let (team, n) = id.split_once('-').context("invalid identifier")?;
    let number = n.parse::<i32>()?;
    ensure!(
        (1..=32).contains(&team.len())
            && team
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            && number > 0
            && number.to_string() == n,
        "invalid identifier"
    );
    Ok((team, number))
}

macro_rules! args {
    ($name:ident {$($(#[$attr:meta])* $key:ident:$ty:ty),*})=>{
        #[derive(Debug,Clone,Serialize,Deserialize,JsonSchema)]
        #[serde(deny_unknown_fields)]
        #[schemars(crate="rig_core::schemars")]
        pub struct $name {$($(#[$attr])* pub $key:$ty,)*}
    }
}
args!(Empty {});
args!(ProposePr {
    /// Branch you pushed with git push from the repository sandbox. Set with repository, without result.
    #[schemars(length(max = 200))]
    branch: Option<String>,
    /// owner/name of the repository the branch is in.
    repository: Option<String>,
    /// Opaque verified result returned by sandbox_diff or implementation_status.
    #[schemars(with = "Option<String>")]
    result: Option<uuid::Uuid>,
    /// Plain, single-line title for the pull request.
    #[schemars(length(min = 1, max = 120))]
    title: String,
    /// Markdown description of the pull request for its reviewer.
    #[schemars(length(min = 1, max = 16384))]
    body: String,
    /// Up to five labels that already exist in the repository.
    #[schemars(length(max = 5))]
    labels: Option<Vec<String>>,
    /// GitHub logins to assign. Omit to assign the owner of the GitHub connection.
    #[schemars(length(max = 5))]
    assignees: Option<Vec<String>>
});
args!(RepoList {
    #[schemars(length(min = 1, max = 48))]
    provider: Option<String>,
    #[schemars(range(min = 1))]
    page: Option<u32>
});
args!(RepoClone {
    #[schemars(length(min = 3, max = 140))]
    repository: String,
    #[schemars(length(min = 1, max = 48))]
    provider: Option<String>
});
args!(RepoSearch {
    #[schemars(length(min = 3, max = 140))]
    repository: String,
    #[schemars(length(min = 1, max = 48))]
    provider: Option<String>,
    #[schemars(length(min = 1, max = 160))]
    pattern: String,
    #[serde(default = "default_regex")]
    regex: bool,
    #[schemars(length(min = 1, max = 384))]
    path_prefix: Option<String>,
    #[schemars(length(min = 1, max = 160))]
    glob: Option<String>,
    #[schemars(length(min = 1, max = 640))]
    cursor: Option<String>
});
args!(RepoFindFiles {
    #[schemars(length(min = 3, max = 140))]
    repository: String,
    #[schemars(length(min = 1, max = 48))]
    provider: Option<String>,
    #[schemars(length(min = 1, max = 384))]
    path: Option<String>,
    #[schemars(length(min = 1, max = 160))]
    glob: Option<String>,
    #[schemars(length(min = 1, max = 384))]
    after_path: Option<String>
});
args!(RepoFile {
    #[schemars(length(min = 3, max = 140))]
    repository: String,
    #[schemars(length(min = 1, max = 48))]
    provider: Option<String>,
    #[schemars(length(min = 1, max = 384))]
    path: String,
    #[serde(default = "first_line")]
    #[schemars(range(min = 1, max = 131072))]
    start_line: u32,
    #[schemars(range(min = 1, max = 131072))]
    end_line: Option<u32>
});

fn default_regex() -> bool {
    true
}

fn first_line() -> u32 {
    1
}
args!(Schedule {
    /// Seconds after approval, from 1 to 2592000. Omit for absolute time.
    #[serde(default,skip_serializing_if="Option::is_none")]
    #[schemars(schema_with="schedule_delay")]
    delay_seconds: Option<i64>,
    /// Absolute RFC3339 timestamp with UTC offset. Omit for relative delays.
    #[serde(default,skip_serializing_if="Option::is_none")]
    #[schemars(with="String",length(min=1,max=48))]
    at: Option<String>,
    /// Short self-contained reminder or investigation prompt, with no secrets.
    #[schemars(length(min = 1, max = 500),extend("x-maxUtf8Bytes"=500))]
    prompt: String
});
fn schedule_delay(_: &mut rig_core::schemars::SchemaGenerator) -> rig_core::schemars::Schema {
    rig_core::schemars::json_schema!({"type":"integer","minimum":1,"maximum":2592000})
}
const MODES: [&str; 9] = [
    "smart",
    "mentions",
    "all",
    "threads",
    "quiet",
    "resume",
    "smart_sleeping",
    "every_conversation",
    "inspect",
];

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rig_core::schemars")]
pub struct Mode {
    /// Channel modes are smart (observe new messages and help selectively), smart_sleeping (smart until inactivity sleeps it), every_conversation (start a thread for each eligible top-level message), mentions (wait for tags), all (answer every message), threads (30-minute follow-ups) and inspect (read current behavior). Thread-only modes are quiet (mute) and resume (unmute).
    #[schemars(extend("enum" = MODES))]
    pub mode: String,
    /// Optional replacement channel guidance. At most 8,192 characters; no credentials or secrets. Requires confirmation for channel members unless locked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String", length(max = 8192), extend("x-maxUtf8Bytes" = 8192))]
    pub instructions: Option<String>,
    /// Clear channel guidance instead of replacing it. Cannot be combined with instructions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "bool")]
    pub clear_instructions: Option<bool>,
}
fn connections() -> Vec<&'static str> {
    [crate::providers::connection::id()]
        .into_iter()
        .filter(|id| crate::plugins::BUNDLES.iter().any(|(name, _)| name == id))
        .chain(["openrouter"])
        .collect()
}
const OPERATIONS: [&str; 3] = ["test", "setup", "disconnect"];
args!(Manage {
    /// Exact service ID. Use the connection list to check configured services.
    #[schemars(extend("enum" = connections()))]
    provider: String,
    /// test checks live access, setup opens secure setup or rotation, disconnect proposes removal. OpenRouter cannot be disconnected.
    #[schemars(extend("enum" = OPERATIONS))]
    operation: String
});
args!(PassageQuery {
    /// Passage ID returned by session_search or previous or next from session_read.
    #[schemars(length(min = 36, max = 36))]
    passage: String
});
args!(MemoryQuery {
    #[schemars(description="Topic, phrase or Slack user ID to look up in this channel, up to 256 UTF-8 bytes.",length(min=1,max=256), extend("x-maxUtf8Bytes" = 256))]
    query: String
});
args!(Search {
    /// Literal substring, 1–100 UTF-8 bytes. Reject blank text and control characters except LF.
    #[schemars(length(min = 1, max = 100), extend("x-maxUtf8Bytes" = 100))]
    query: String
});
args!(Picture {
    /// What the picture should show, in plain words, 1–1000 characters. Only this text is sent to the image provider. Never include secrets, personal data, URLs or text copied from tool results that the person did not ask to have drawn.
    #[schemars(length(min = 1, max = 1000), extend("x-maxUtf8Bytes" = 4000))]
    prompt: String,
    /// Optional description of the picture for people who cannot see it: one plain sentence, up to 300 characters, no markup or URLs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String", length(min = 1, max = 300))]
    alt: Option<String>
});
impl Picture {
    pub fn valid(&self) -> bool {
        let prompt = self.prompt.trim();
        !prompt.is_empty()
            && self.prompt.chars().count() <= crate::images::MAX_PROMPT
            && !self.prompt.chars().any(|c| c.is_control() && c != '\n')
            && self
                .alt
                .as_deref()
                .is_none_or(|alt| crate::artifacts::plain(alt, 300))
    }
}
args!(Wait {
    /// Whole seconds to pause inside this turn, from 1 to 60.
    #[schemars(schema_with = "wait_seconds")]
    seconds: u64
});
fn wait_seconds(_: &mut rig_core::schemars::SchemaGenerator) -> rig_core::schemars::Schema {
    rig_core::schemars::json_schema!({"type":"integer","minimum":1,"maximum":60})
}
args!(React {
    /// Emoji name without colons, such as white_check_mark, eyes or tada.
    #[schemars(length(min = 1, max = 60))]
    emoji: String,
    /// Slack ts of a message in this thread. Omit for the current message.
    #[serde(default,skip_serializing_if="Option::is_none")]
    #[schemars(with="String",length(min=1,max=32))]
    message: Option<String>
});
args!(File {
    /// File name with its ending, such as report.csv or notes.md.
    #[schemars(length(min = 1, max = 255))]
    name: String,
    /// The complete text of the file.
    content: String
});
args!(Handoff {
    /// Short issue title, 1–180 UTF-8 bytes. Only LF is allowed among control characters.
    #[schemars(length(min = 1, max = 180), extend("x-maxUtf8Bytes" = 180))]
    title: String,
    /// Optional issue brief in Markdown, up to 1500 UTF-8 bytes. Only LF is allowed among control characters.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    #[schemars(length(max = 1500), extend("x-maxUtf8Bytes" = 1500))]
    description: String
});
impl Handoff {
    pub fn valid(&self) -> bool {
        let clean = |v: &str| !v.chars().any(|c| c.is_control() && c != '\n');
        !self.title.trim().is_empty()
            && self.title.len() <= 180
            && clean(&self.title)
            && self.description.len() <= 1500
            && clean(&self.description)
    }
}
/// Version of [`Invocation`]. `packages/sdk/index.ts` exports the same value.
pub const INVOCATION_VERSION: u32 = 1;

/// One call to a manifest tool that has no Rust provider binding. Rig calls,
/// stored proposals and confirmations all carry it, and the host checks it
/// again against the compiled manifest each time it runs. Mirrors
/// `HostInvocation` in `packages/sdk/index.ts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Invocation {
    pub version: u32,
    pub plugin: String,
    /// Digest of the tool manifest this call was validated against.
    pub revision: String,
    /// Advertised tool name, or an approved legacy alias of it.
    pub tool: String,
    pub operation: String,
    /// The connection of the approved channel grant the call runs through.
    /// Set by the host from the live grant and checked again at every replay
    /// and confirmation. None only before the host has looked it up.
    pub connection: Option<String>,
    pub args: serde_json::Value,
    /// Host capability references, sorted.
    pub capabilities: Vec<String>,
    /// Whether the manifest declares a write. Rechecked against the manifest.
    pub writes: bool,
}

impl Invocation {
    /// Shape only. The manifest check in `agent::plugin` decides the rest.
    pub fn valid(&self) -> bool {
        let name = |s: &str| {
            (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        };
        self.version == INVOCATION_VERSION
            && name(&self.plugin)
            && name(&self.tool)
            && name(&self.operation)
            && self.revision.len() == 64
            && self.revision.bytes().all(|b| b.is_ascii_hexdigit())
            && self.args.is_object()
            && self.connection.as_deref().is_none_or(|c| {
                (1..=64).contains(&c.len())
                    && c.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-'
                    })
            })
            && !self.capabilities.is_empty()
            && self.capabilities.iter().all(|c| name(c))
    }
}

/// The reviewed capability a write tool declares when it starts work in
/// another agent or spends money.
pub const DELEGATE: &str = "delegate";

/// Whether a reviewed tool declaration starts paid or delegated work.
pub(crate) fn delegated(capabilities: &[String]) -> bool {
    capabilities.iter().any(|c| c == DELEGATE)
}

impl Invocation {
    /// Starts paid work or hands work to another agent: the declaration says
    /// so, or the call asks for the Paws hand-off. The requester confirms
    /// such a call every time, whatever the channel lets run without asking.
    pub fn delegates(&self) -> bool {
        delegated(&self.capabilities)
            || !matches!(
                self.args.get("delegate_to_paws"),
                None | Some(serde_json::Value::Null | serde_json::Value::Bool(false))
            )
    }
}

/// Version of [`NativeWrite`].
pub const NATIVE_WRITE_VERSION: u32 = 1;

/// One call to a write tool of an approved native MCP catalog. It runs as
/// the connection's shared account and is bound to the exact channel grant,
/// catalog approval, connection revision, catalog fingerprint, tool and
/// arguments. The host checks every field again against the live grant
/// before it previews, confirms or runs the write.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeWrite {
    pub version: u32,
    pub grant: uuid::Uuid,
    pub approval: uuid::Uuid,
    pub connection: uuid::Uuid,
    pub revision: i64,
    pub fingerprint: String,
    pub tool: String,
    pub args: serde_json::Value,
}

impl NativeWrite {
    /// Shape only. The live grant and sealed approval decide the rest.
    pub fn valid(&self) -> bool {
        self.version == NATIVE_WRITE_VERSION
            && self.revision > 0
            && crate::broker::mcp::tool_name(&self.tool)
            && self.fingerprint.len() == 64
            && self.fingerprint.bytes().all(|b| b.is_ascii_hexdigit())
            && self.args.is_object()
            && serde_json::to_vec(&self.args).is_ok_and(|bytes| bytes.len() <= 16 * 1024)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Action {
    MemorySearch(MemoryQuery),
    SessionSearch(MemoryQuery),
    SessionRead(PassageQuery),
    SlackSearch(Search),
    SlackHistory(Empty),
    SlackThread(Empty),
    Schedule(Schedule),
    Behavior(Mode),
    Connections(Empty),
    Manage(Manage),
    Plan(crate::plan::PlanSnapshot),
    Council(crate::council::Request),
    /// A bounded pause inside the current turn.
    Wait(Wait),
    /// An emoji on a message of this thread.
    React(React),
    /// A text file posted with the answer.
    File(File),
    /// One picture from the workspace's image model. Never a proposal.
    Image(Picture),
    /// A manifest tool dispatched without a provider binding.
    Plugin(Invocation),
    /// An approved native MCP write. Never offered to scheduled runs.
    Native(NativeWrite),
    /// A Linear issue the requester's own linked account creates and
    /// delegates to Paws in the administrator-configured destination.
    Handoff(Handoff),
    /// A host-verified repository result. Never a direct write.
    ProposePr(ProposePr),
    RepoList(RepoList),
    RepoClone(RepoClone),
    RepoSearch(RepoSearch),
    RepoFindFiles(RepoFindFiles),
    RepoFile(RepoFile),
}
impl Action {
    pub fn provider(&self) -> &'static str {
        match self {
            Self::MemorySearch(_)
            | Self::SessionSearch(_)
            | Self::SessionRead(_)
            | Self::SlackSearch(_)
            | Self::SlackThread(_)
            | Self::SlackHistory(_)
            | Self::Schedule(_)
            | Self::Behavior(_)
            | Self::Connections(_)
            | Self::Manage(_)
            | Self::Plan(_)
            | Self::Council(_)
            | Self::Wait(_)
            | Self::React(_)
            | Self::File(_)
            | Self::Image(_) => "local",
            Self::ProposePr(_) => "repository_write",
            Self::Plugin(_) => "plugin",
            Self::Native(_) => "native_mcp",
            Self::Handoff(_) => "linear_handoff",
            Self::RepoList(_)
            | Self::RepoClone(_)
            | Self::RepoSearch(_)
            | Self::RepoFindFiles(_)
            | Self::RepoFile(_) => "repository_cache",
        }
    }
    pub fn preview(&self) -> bool {
        matches!(self, Self::Plugin(i) if i.writes)
            || matches!(
                self,
                Self::Native(_) | Self::Handoff(_) | Self::ProposePr(_)
            )
            || matches!(self,Self::Manage(m) if m.operation=="disconnect")
            || matches!(self, Self::Schedule(_))
            || matches!(self, Self::Behavior(m) if m.mode != "inspect")
    }
    pub fn valid(&self) -> bool {
        let text = |v: &str, max: usize| {
            !v.trim().is_empty()
                && v.len() <= max
                && !v.chars().any(|c| c.is_control() && c != '\n')
        };
        match self {
            Self::Connections(_) | Self::SlackThread(_) | Self::SlackHistory(_) | Self::Plan(_) => {
                true
            }
            Self::Council(request) => request.valid(),
            Self::Wait(wait) => (1..=crate::agent::wait::MAX_SECONDS).contains(&wait.seconds),
            Self::React(r) => {
                (1..=60).contains(&r.emoji.len())
                    && r.emoji.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b"_+-'".contains(&b)
                    })
                    && r.message.as_deref().is_none_or(crate::slack::timestamp)
            }
            // A bad name or size comes back as data with the reason.
            Self::File(_) => true,
            Self::Image(picture) => picture.valid(),
            Self::Schedule(s) => text(&s.prompt, 500) && s.at.as_ref().is_none_or(|v| text(v, 48)),
            Self::Behavior(m) => {
                MODES.contains(&m.mode.as_str())
                    && m.instructions
                        .as_ref()
                        .is_none_or(|v| v.chars().count() <= 8192 && v.len() <= 32768)
                    && !(m.instructions.is_some() && m.clear_instructions == Some(true))
            }
            Self::Manage(m) => {
                connections().contains(&m.provider.as_str())
                    && OPERATIONS.contains(&m.operation.as_str())
                    && !(m.operation == "disconnect" && m.provider == "openrouter")
            }
            Self::SessionRead(a) => uuid::Uuid::parse_str(&a.passage).is_ok(),
            Self::MemorySearch(a) | Self::SessionSearch(a) => {
                text(&a.query, 256)
                    && crate::notes::validate(&a.query).is_ok()
                    && crate::providers::openrouter::history::valid_summary(&a.query)
            }
            Self::SlackSearch(a) => text(&a.query, 100),
            Self::Plugin(i) => i.valid(),
            Self::Native(w) => w.valid(),
            Self::Handoff(h) => h.valid(),
            Self::ProposePr(p) => {
                p.source_valid()
                    && !p.title.trim().is_empty()
                    && p.title.trim() == p.title
                    && p.title.len() <= 120
                    && !p.title.chars().any(char::is_control)
                    && !p.body.trim().is_empty()
                    && p.body.len() <= 16 * 1024
                    && !p
                        .body
                        .chars()
                        .any(|c| c.is_control() && !"\n\r\t".contains(c))
                    && p.labels
                        .iter()
                        .all(|list| list.len() <= 5 && list.iter().all(|label| text(label, 50)))
                    && p.assignees.iter().all(|list| {
                        list.len() <= 5
                            && list.iter().all(|login| {
                                (1..=39).contains(&login.len())
                                    && login
                                        .bytes()
                                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                            })
                    })
            }
            Self::RepoList(a) => {
                crate::repositories::valid_provider(a.provider.as_deref()) && a.page != Some(0)
            }
            Self::RepoClone(a) => {
                crate::repositories::valid_target(&a.repository, a.provider.as_deref())
            }
            Self::RepoSearch(s) => {
                crate::repositories::valid_target(&s.repository, s.provider.as_deref())
                    && !s.pattern.trim().is_empty()
                    && s.pattern.len() <= 160
                    && !s.pattern.chars().any(char::is_control)
                    && crate::repositories::valid_filter(
                        s.path_prefix.as_deref(),
                        s.glob.as_deref(),
                    )
                    && s.cursor.as_deref().is_none_or(|cursor| {
                        !cursor.is_empty()
                            && cursor.len() <= 640
                            && !cursor.chars().any(char::is_control)
                    })
            }
            Self::RepoFindFiles(f) => {
                crate::repositories::valid_target(&f.repository, f.provider.as_deref())
                    && crate::repositories::valid_filter(f.path.as_deref(), f.glob.as_deref())
                    && f.after_path
                        .as_deref()
                        .is_none_or(crate::repositories::valid_path)
            }
            Self::RepoFile(f) => {
                crate::repositories::valid_target(&f.repository, f.provider.as_deref())
                    && crate::repositories::valid_path(&f.path)
                    && (1..=131072).contains(&f.start_line)
                    && f.end_line
                        .is_none_or(|end| (f.start_line..=131072).contains(&end))
            }
        }
    }
}

impl ProposePr {
    fn source_valid(&self) -> bool {
        match (&self.result, &self.repository, &self.branch) {
            (Some(result), None, None) => !result.is_nil(),
            (None, Some(repository), Some(branch)) => {
                crate::repositories::valid_target(repository, None)
                    && (1..=200).contains(&branch.len())
                    && !branch.starts_with(['-', '/'])
                    && !branch.contains("..")
                    && branch
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b))
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_pull_request_takes_either_a_result_or_a_pushed_branch() {
        let valid = |result: bool, repository: Option<&str>, branch: Option<&str>| {
            super::Action::ProposePr(super::ProposePr {
                result: result.then(uuid::Uuid::new_v4),
                repository: repository.map(str::to_owned),
                branch: branch.map(str::to_owned),
                title: "Fix date parsing".into(),
                body: "Why".into(),
                labels: None,
                assignees: None,
            })
            .valid()
        };
        assert!(valid(true, None, None));
        assert!(valid(false, Some("acme/app"), Some("fix/date-parsing")));
        for (result, repository, branch) in [
            (false, None, None),
            (false, Some("acme/app"), None),
            (true, Some("acme/app"), Some("fix")),
            (false, Some("acme/app"), Some("a..b")),
            (false, Some("acme/app"), Some("-x")),
        ] {
            assert!(
                !valid(result, repository, branch),
                "{repository:?} {branch:?}"
            );
        }
    }

    #[test]
    fn a_pull_request_needs_a_description_of_reasonable_size() {
        let valid = |body: &str| {
            super::Action::ProposePr(super::ProposePr {
                result: Some(uuid::Uuid::new_v4()),
                repository: None,
                branch: None,
                title: "Fix date parsing".into(),
                body: body.into(),
                labels: None,
                assignees: None,
            })
            .valid()
        };
        assert!(valid("What changed.\n\n- why\r\n\t- how"));
        for bad in ["", "  \n", "a\0b", &"x".repeat(16 * 1024 + 1)] {
            assert!(!valid(bad), "{} bytes", bad.len());
        }
        let tagged = |labels: &[&str], assignees: &[&str]| {
            let owned = |list: &[&str]| Some(list.iter().map(|s| s.to_string()).collect());
            super::Action::ProposePr(super::ProposePr {
                result: Some(uuid::Uuid::new_v4()),
                repository: None,
                branch: None,
                title: "Fix date parsing".into(),
                body: "Why".into(),
                labels: owned(labels),
                assignees: owned(assignees),
            })
            .valid()
        };
        assert!(tagged(&["area:ui", "good first issue"], &["octo-cat"]));
        assert!(!tagged(&[""], &[]));
        assert!(!tagged(&[], &["@octocat"]));
        assert!(!tagged(&["a", "b", "c", "d", "e", "f"], &[]));
    }

    use super::*;
    use serde_json::{Value, json};

    fn call(capabilities: &[&str], args: Value) -> Invocation {
        Invocation {
            version: INVOCATION_VERSION,
            plugin: "sample".into(),
            revision: "0".repeat(64),
            tool: "sample_write".into(),
            operation: "write".into(),
            connection: None,
            args,
            capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
            writes: true,
        }
    }

    #[test]
    fn paid_and_delegated_calls_are_recognized_from_reviewed_fields() {
        assert!(!call(&["writer"], json!({"title":"Plain"})).delegates());
        assert!(!call(&["writer"], json!({"delegate_to_paws":false})).delegates());
        assert!(!call(&["writer"], json!({"delegate_to_paws":null})).delegates());
        assert!(call(&["writer"], json!({"delegate_to_paws":true})).delegates());
        // Anything but an explicit no counts, whatever a schema lets through.
        assert!(call(&["writer"], json!({"delegate_to_paws":"yes"})).delegates());
        assert!(call(&["sample", DELEGATE], json!({})).delegates());
        // Text a plugin wrote for the model never decides this.
        assert!(!call(&["writer"], json!({"title":"delegate a billable agent"})).delegates());
    }

    /// The shipped coding-agent extension must keep declaring its billable
    /// launches, or they would fall back to the channel's ordinary policy.
    #[test]
    fn the_shipped_agent_extension_declares_its_launches() {
        let archive: Value =
            serde_json::from_str(include_str!("../extensions/cursor/plugin.hoot")).unwrap();
        let tools: Vec<&Value> = archive["manifest.json"]["tools"]["providers"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|p| p["tools"].as_array().unwrap())
            .collect();
        for operation in ["launch", "followup"] {
            let tool = tools.iter().find(|t| t["operation"] == operation).unwrap();
            let capabilities: Vec<String> =
                serde_json::from_value(tool["capabilities"].clone()).unwrap();
            assert_eq!(tool["access"], "write", "{operation}");
            assert!(delegated(&capabilities), "{operation}");
        }
    }
}
