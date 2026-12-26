//! Scoped file tools for an open sandbox's workspace: `read`, `glob`,
//! `workspace_grep`, `edit`, `write` and `patch`.
//!
//! The main agent and the Implementer use these same tools on the same
//! guest file system. They are built on [`super::ops`]: every tool is one
//! guest command in the open [`Session`], so it asks the [`Gate`] first,
//! waits its turn behind earlier operations of the session, and takes a
//! caller-supplied operation ID that replays a transport retry instead of
//! running it again. Nothing here reads, lists or writes a path on the host.
//!
//! - `read`, `glob` and `workspace_grep` run the guest's `hoot-guestd fs`
//!   helper ([`hoot_sandbox_protocol::fs`]). Their answers are bounded and
//!   say where to continue when they stop at a limit.
//! - `edit`, `write` and `patch` run the guest's existing edit helper
//!   through [`Session::edit`]: `edit` is one exact replacement that must
//!   match once, `write` creates a file and replaces one only with
//!   `overwrite`, and `patch` is the multi-file contextual patch of
//!   `sandbox_edit`, applied whole or not at all.
//!
//! Paths are relative to the workspace and checked on the host with
//! [`check_path`] before anything is sent, then walked again in the guest
//! one component at a time without following a symbolic link. Devices,
//! sockets and pipes are never opened. All of it works in a blank workspace
//! with no Git metadata.
//!
//! The snapshot tools of a turn already use the names `grep`, `read_file`
//! and `list_dir`, so the workspace search is `workspace_grep`.

use std::time::Duration;

use hoot_sandbox_protocol::client::ExecEvent;
use hoot_sandbox_protocol::edit::{EditChange, EditPatch, Hunk};
use hoot_sandbox_protocol::fs::{
    FS_COMMAND, FsOutcome, FsRequest, GlobResult, GrepCursor, GrepMatch, MAX_FS_OUTPUT_BYTES,
    MAX_FS_REASON_CHARS, MAX_GREP_CONTEXT, ReadResult,
};
use hoot_sandbox_protocol::{CommandSpec, OperationId, Outcome, StreamKind};
use rig_core::schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::ops::{
    EDIT_HELPER, EditArgs, EditReport, EditState, GUEST_WORKSPACE, Gate, Guest, HANDLING,
    MIN_BUDGET, Session, clean, clip, refused_by_guest, timeout_ms,
};
use super::policy::Action;

/// Tool names. `workspace_grep` keeps clear of the snapshot tool `grep`.
pub const READ_TOOL: &str = "read";
pub const GLOB_TOOL: &str = "glob";
pub const GREP_TOOL: &str = "workspace_grep";
pub const EDIT_TOOL: &str = "edit";
pub const WRITE_TOOL: &str = "write";
pub const PATCH_TOOL: &str = "patch";

/// Every workspace file tool, in the order a turn offers them.
pub const FILE_TOOLS: [&str; 6] = [
    READ_TOOL, GLOB_TOOL, GREP_TOOL, EDIT_TOOL, WRITE_TOOL, PATCH_TOOL,
];

pub const READ_DESCRIPTION: &str = "Read lines of one file in the sandbox workspace. \
Returns each line as NUMBER<TAB>TEXT for an inclusive 1-based range, at most 2000 lines \
and 48 KiB at a time; lines over 2000 bytes are cut. When `truncated` is true, or \
`next_line` is set, call again with `start_line` = `next_line` to continue. Paths are \
relative to the workspace. Symbolic links, devices and files over 8 MiB are refused.";

pub const GLOB_DESCRIPTION: &str = "List files in the sandbox workspace whose path matches \
a glob, sorted. `*` stays inside one directory and `**` crosses directories, so use \
`**/*.rs` for every Rust file. The pattern is relative to `path` (default: the whole \
workspace); returned paths are relative to the workspace. Returns at most 500 paths; when \
`truncated` is true, call again with `after_path` = `next_after`. Symbolic links are not \
followed and `.git` is skipped.";

pub const GREP_DESCRIPTION: &str = "Search file contents in the sandbox workspace (not the \
repository snapshot; that is `grep`). Matches a literal string, or a regular expression \
with `regex: true`, line by line in the file or directory `path` (default: the whole \
workspace), optionally only in files matching `glob` (a name like `*.py`, or a path \
pattern with `/`). Returns at most 100 matches sorted by path and line, each with its line \
number and up to 5 `context` lines before and after. When `truncated` is true, call again \
with the same arguments and `cursor` = `next_cursor`. Binary files, files over 4 MiB, \
symbolic links and `.git` are skipped.";

pub const EDIT_DESCRIPTION: &str = "Replace text in one file of the sandbox workspace. `old` \
must appear exactly once in the file as it is now; include enough surrounding lines to \
make it unique. A file that changed since you read it, or an `old` that matches zero or \
several times, is a conflict and changes nothing. Read the file again and resend.";

pub const WRITE_DESCRIPTION: &str = "Write a whole file in the sandbox workspace, creating \
missing directories. An existing file is replaced only with `overwrite: true`; without it \
the write is refused and nothing changes. Content is UTF-8 text of at most about 24 KiB; \
build larger files with several edits.";

pub const PATCH_DESCRIPTION: &str = "Apply several file changes in the sandbox workspace \
together, all of them or none. Each change adds a file, updates one by exact context \
(each hunk's `old` must appear exactly once), moves one with `move_to`, or deletes one. \
If any change does not match the files as they are now, nothing is applied: read the \
files again and resend.";

/// The longest a read, listing or search may take in the guest.
pub const FS_TIMEOUT: Duration = Duration::from_secs(30);

/// Arguments of `read`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rig_core::schemars")]
pub struct ReadArgs {
    /// A file path relative to the workspace.
    #[schemars(length(min = 1, max = 384))]
    pub path: String,
    /// The first line to show, counting from 1. Defaults to 1.
    #[schemars(range(min = 1))]
    pub start_line: Option<u64>,
    /// The last line to show, inclusive. Defaults to the end of the file.
    #[schemars(range(min = 1))]
    pub end_line: Option<u64>,
}

/// Arguments of `glob`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rig_core::schemars")]
pub struct GlobArgs {
    /// A glob such as `**/*.rs` or `tests/*.py`, relative to `path`.
    #[schemars(length(min = 1, max = 1024))]
    pub pattern: String,
    /// A directory relative to the workspace to search in.
    #[schemars(length(min = 1, max = 384))]
    pub path: Option<String>,
    /// Continue after this path: the `next_after` of a truncated answer.
    #[schemars(length(min = 1, max = 384))]
    pub after_path: Option<String>,
}

/// Arguments of `workspace_grep`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rig_core::schemars")]
pub struct GrepArgs {
    /// The text to find, or a regular expression with `regex`.
    #[schemars(length(min = 1, max = 1024))]
    pub pattern: String,
    /// Treat `pattern` as a regular expression. Defaults to false.
    #[serde(default)]
    pub regex: bool,
    /// Ignore case. Defaults to false.
    #[serde(default)]
    pub case_insensitive: bool,
    /// A file or directory relative to the workspace to search in.
    #[schemars(length(min = 1, max = 384))]
    pub path: Option<String>,
    /// Only files matching this glob: a name such as `*.py`, or a path
    /// pattern with `/` relative to `path`.
    #[schemars(length(min = 1, max = 1024))]
    pub glob: Option<String>,
    /// Lines of context before and after each match, 0 to 5. Defaults to 0.
    #[schemars(range(min = 0, max = 5))]
    pub context: Option<u32>,
    /// Continue from here: the `next_cursor` of a truncated answer.
    #[schemars(length(min = 1, max = 512))]
    pub cursor: Option<String>,
}

/// Arguments of `edit`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rig_core::schemars")]
pub struct EditFileArgs {
    /// A file path relative to the workspace.
    #[schemars(length(min = 1, max = 384))]
    pub path: String,
    /// Text that appears exactly once in the file.
    #[schemars(length(min = 1))]
    pub old: String,
    /// The text that replaces it.
    pub new: String,
}

/// Arguments of `write`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rig_core::schemars")]
pub struct WriteArgs {
    /// A file path relative to the workspace.
    #[schemars(length(min = 1, max = 384))]
    pub path: String,
    /// The whole new content of the file.
    pub content: String,
    /// Replace the file if it exists. Defaults to false, which refuses an
    /// existing file.
    #[serde(default)]
    pub overwrite: bool,
}

/// Arguments of `patch`: the changes of `sandbox_edit`.
pub type PatchArgs = EditArgs;

/// A `workspace_grep` answer as the model sees it, with the cursor as text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct GrepShown {
    pub matches: Vec<GrepMatch>,
    pub files_searched: u64,
    pub files_skipped: u64,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// How a read, listing or search ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum FsState {
    Read(ReadResult),
    Glob(GlobResult),
    Grep(GrepShown),
    /// The guest could not answer, such as a missing file or a pattern that
    /// does not compile.
    Failed {
        reason: String,
    },
    /// Refused before it reached the guest, or by the guest.
    Refused {
        reason: String,
    },
    /// No usable answer came back. Nothing in the workspace changed; ask
    /// again with a new operation ID.
    Unknown {
        reason: String,
    },
}

/// The result of `read`, `glob` or `workspace_grep`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FsReport {
    pub op: String,
    /// The guest replayed an earlier answer of this operation ID.
    pub replay: bool,
    #[serde(flatten)]
    pub state: FsState,
}

impl FsReport {
    fn new(op: &OperationId, replay: bool, state: FsState) -> Self {
        Self {
            op: op.as_str().to_owned(),
            replay,
            state,
        }
    }

    /// The tool result, marked as untrusted data.
    pub fn to_json(&self) -> Value {
        let mut value = serde_json::to_value(self).unwrap_or_else(|_| json!({}));
        value["untrusted"] = json!(true);
        value["handling"] = json!(HANDLING);
        value
    }
}

/// What one run of the guest helper gave.
pub(super) enum HelperRun {
    Done {
        replay: bool,
        code: i32,
        stdout: Vec<u8>,
    },
    Refused(String),
    Unknown(String),
}

fn refused(op: &OperationId, reason: impl Into<String>) -> FsReport {
    FsReport::new(
        op,
        false,
        FsState::Refused {
            reason: reason.into(),
        },
    )
}

/// Guest text without control characters other than newline and tab.
fn tidy(text: &str) -> String {
    clean(text.as_bytes())
}

fn tidy_match(found: GrepMatch) -> GrepMatch {
    GrepMatch {
        path: found.path,
        line: found.line,
        text: tidy(&found.text),
        before: found.before.iter().map(|l| tidy(l)).collect(),
        after: found.after.iter().map(|l| tidy(l)).collect(),
    }
}

impl<G: Guest> Session<G> {
    /// `read`: numbered lines of one workspace file.
    pub async fn read(
        &self,
        gate: &dyn Gate,
        op: OperationId,
        args: &ReadArgs,
        budget: Duration,
    ) -> FsReport {
        let request = FsRequest::Read {
            path: args.path.clone(),
            start_line: args.start_line.unwrap_or(1),
            end_line: args.end_line,
        };
        self.ask_fs(gate, op, request, budget).await
    }

    /// `glob`: sorted workspace paths that match a pattern.
    pub async fn glob(
        &self,
        gate: &dyn Gate,
        op: OperationId,
        args: &GlobArgs,
        budget: Duration,
    ) -> FsReport {
        let request = FsRequest::Glob {
            pattern: args.pattern.clone(),
            path: args.path.clone(),
            after: args.after_path.clone(),
        };
        self.ask_fs(gate, op, request, budget).await
    }

    /// `workspace_grep`: matching lines in workspace files.
    pub async fn workspace_grep(
        &self,
        gate: &dyn Gate,
        op: OperationId,
        args: &GrepArgs,
        budget: Duration,
    ) -> FsReport {
        let after = match args.cursor.as_deref().map(GrepCursor::decode).transpose() {
            Ok(after) => after,
            Err(why) => return refused(&op, why),
        };
        let context = args.context.unwrap_or(0);
        if context > MAX_GREP_CONTEXT {
            return refused(
                &op,
                format!("context is more than {MAX_GREP_CONTEXT} lines"),
            );
        }
        let request = FsRequest::Grep {
            pattern: args.pattern.clone(),
            regex: args.regex,
            case_insensitive: args.case_insensitive,
            path: args.path.clone(),
            glob: args.glob.clone(),
            context,
            after,
        };
        self.ask_fs(gate, op, request, budget).await
    }

    /// `edit`: one exact replacement in one file, which must match once.
    pub async fn edit_file(
        &self,
        gate: &dyn Gate,
        op: OperationId,
        args: &EditFileArgs,
        budget: Duration,
    ) -> EditReport {
        let patch = EditPatch {
            changes: vec![EditChange::Update {
                path: args.path.clone(),
                hunks: vec![Hunk {
                    old: args.old.clone(),
                    new: args.new.clone(),
                }],
                move_to: None,
            }],
        };
        let mut report = self.edit(gate, op, &patch, budget).await;
        // The edit helper speaks of hunks; this tool has one `old`.
        let reword = |reason: &mut String| *reason = reason.replace("hunk 1 ", "`old` ");
        match &mut report.state {
            EditState::Conflict { reason, .. } | EditState::Refused { reason } => reword(reason),
            _ => {}
        }
        report
    }

    /// `write`: a whole file, replacing an existing one only with
    /// `overwrite`.
    pub async fn write_file(
        &self,
        gate: &dyn Gate,
        op: OperationId,
        args: &WriteArgs,
        budget: Duration,
    ) -> EditReport {
        let change = if args.overwrite {
            EditChange::Write {
                path: args.path.clone(),
                content: args.content.clone(),
            }
        } else {
            EditChange::Add {
                path: args.path.clone(),
                content: args.content.clone(),
            }
        };
        let mut report = self
            .edit(
                gate,
                op,
                &EditPatch {
                    changes: vec![change],
                },
                budget,
            )
            .await;
        if !args.overwrite
            && let EditState::Conflict { reason, .. } = &mut report.state
            && reason == "already exists"
        {
            *reason =
                "already exists; nothing was written. Set overwrite to true to replace it".into();
        }
        report
    }

    /// `patch`: several changes applied together or not at all.
    pub async fn patch(
        &self,
        gate: &dyn Gate,
        op: OperationId,
        args: &PatchArgs,
        budget: Duration,
    ) -> EditReport {
        self.edit(gate, op, &EditPatch::from(args.clone()), budget)
            .await
    }

    async fn ask_fs(
        &self,
        gate: &dyn Gate,
        op: OperationId,
        request: FsRequest,
        budget: Duration,
    ) -> FsReport {
        if let Err(why) = request.validate() {
            return refused(&op, why);
        }
        if budget < MIN_BUDGET {
            return refused(&op, "the run has no time left");
        }
        let encoded = match serde_json::to_string(&request) {
            Ok(text) => text,
            Err(_) => return refused(&op, "the request did not encode"),
        };
        let limits = self.guest().limits();
        if limits.max_output_limit < MAX_FS_OUTPUT_BYTES {
            return refused(&op, "the guest keeps too little output for file tools");
        }
        let command = CommandSpec {
            argv: vec![
                EDIT_HELPER.into(),
                FS_COMMAND.into(),
                "--workspace".into(),
                GUEST_WORKSPACE.into(),
                encoded,
            ],
            cwd: None,
            env: vec![],
            timeout_ms: timeout_ms(None, FS_TIMEOUT, budget, &limits),
            output_limit: MAX_FS_OUTPUT_BYTES,
        };
        let (replay, code, stdout) = match self.run_helper(gate, &op, command).await {
            HelperRun::Done {
                replay,
                code,
                stdout,
            } => (replay, code, stdout),
            HelperRun::Refused(reason) => return refused(&op, reason),
            HelperRun::Unknown(reason) => {
                return FsReport::new(&op, false, FsState::Unknown { reason });
            }
        };
        FsReport::new(&op, replay, read_fs_outcome(&request, code, &stdout))
    }

    /// Runs one guest helper in this session's order and collects all of
    /// its standard output, up to the command's output limit.
    pub(super) async fn run_helper(
        &self,
        gate: &dyn Gate,
        op: &OperationId,
        command: CommandSpec,
    ) -> HelperRun {
        let turn = match self.turn(gate, Action::Read, op, &command).await {
            Ok(turn) => turn,
            Err(reason) => return HelperRun::Refused(reason),
        };
        let output_limit = command.output_limit as usize;
        let mut run = match self
            .guest()
            .start(op.clone(), turn.rerun_of.clone(), command)
            .await
        {
            Ok(run) => run,
            Err(error) => {
                return match refused_by_guest(&error) {
                    Some(reason) => HelperRun::Refused(reason),
                    None => HelperRun::Unknown("the guest's answer was lost".into()),
                };
            }
        };
        let replay = run.replay();
        let mut stdout = Vec::new();
        let mut overflow = false;
        let finished = loop {
            match run.next().await {
                Ok(Some(ExecEvent::Output {
                    stream: StreamKind::Stdout,
                    data,
                })) => {
                    if stdout.len() + data.len() > output_limit {
                        overflow = true;
                    } else {
                        stdout.extend_from_slice(&data);
                    }
                }
                Ok(Some(ExecEvent::Output { .. })) => {}
                Ok(Some(ExecEvent::Finished(done))) => break done,
                Ok(None) => {
                    return HelperRun::Unknown("the stream ended without a result".into());
                }
                Err(error) => return HelperRun::Unknown(clip(&error.to_string(), 200)),
            }
        };
        drop(turn);
        match finished.outcome {
            Outcome::Exited { code } if !overflow && !finished.stdout.truncated => {
                HelperRun::Done {
                    replay,
                    code,
                    stdout,
                }
            }
            Outcome::Exited { .. } => HelperRun::Unknown("the guest's answer was too long".into()),
            Outcome::SpawnFailed { .. } => {
                HelperRun::Refused("the guest could not start its file helper".into())
            }
            Outcome::TimedOut => {
                HelperRun::Unknown("the file helper ran out of time; narrow the request".into())
            }
            Outcome::Signaled { .. } | Outcome::Cancelled => {
                HelperRun::Unknown("the file helper did not finish".into())
            }
        }
    }
}

/// Reads the helper's answer, which is untrusted, and checks that it fits
/// the request that was sent.
fn read_fs_outcome(request: &FsRequest, code: i32, stdout: &[u8]) -> FsState {
    let unknown = |why: &str| FsState::Unknown {
        reason: format!("the guest's answer did not make sense ({why})"),
    };
    let text = match std::str::from_utf8(stdout) {
        Ok(text) => text,
        Err(_) => return unknown("not UTF-8"),
    };
    let outcome: FsOutcome = match serde_json::from_str(text.trim()) {
        Ok(outcome) => outcome,
        Err(_) => return unknown("not a file result"),
    };
    if let Err(why) = outcome.check(request) {
        return unknown(&why);
    }
    let answered = matches!(
        outcome,
        FsOutcome::Read(_) | FsOutcome::Glob(_) | FsOutcome::Grep(_)
    );
    if answered != (code == 0) {
        return unknown("its exit code does not fit");
    }
    match outcome {
        FsOutcome::Read(mut read) => {
            read.text = tidy(&read.text);
            FsState::Read(read)
        }
        FsOutcome::Glob(glob) => FsState::Glob(glob),
        FsOutcome::Grep(grep) => FsState::Grep(GrepShown {
            matches: grep.matches.into_iter().map(tidy_match).collect(),
            files_searched: grep.files_searched,
            files_skipped: grep.files_skipped,
            truncated: grep.truncated,
            next_cursor: grep.next_cursor.map(|cursor| cursor.encode()),
        }),
        FsOutcome::Failed { reason } => FsState::Failed {
            reason: clip(&reason, MAX_FS_REASON_CHARS),
        },
        FsOutcome::Refused { reason } => FsState::Refused {
            reason: clip(&reason, MAX_FS_REASON_CHARS),
        },
    }
}

#[cfg(test)]
mod tests;
