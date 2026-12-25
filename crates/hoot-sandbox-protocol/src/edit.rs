//! File edits inside the sandbox workspace.
//!
//! The protocol has one way to change the guest: a command. A file edit is a
//! command too: the host runs `hoot-guestd edit` as the workload account with
//! an [`EditPatch`] in its arguments, and the helper prints one
//! [`EditOutcome`] as JSON. Because the patch is part of the command, an edit
//! gets the same operation IDs as any other command: a transport retry
//! replays its result and never applies it twice.
//!
//! A patch adds, changes, moves or deletes files by path relative to the
//! workspace. A change replaces text by context: each hunk's `old` text must
//! appear exactly once in the file as it stands, so an edit made against a
//! stale copy is refused. The helper checks every change before it writes
//! anything and refuses the whole patch on the first problem, so a refused
//! edit leaves the workspace as it was.
//!
//! Both sides check paths: [`check_path`] refuses absolute paths, `..`, empty
//! or hidden-control components and over-long paths, and the helper refuses
//! any path that goes through a symbolic link.

use serde::{Deserialize, Serialize};

/// The argument that selects the edit helper of `hoot-guestd`.
pub const EDIT_COMMAND: &str = "edit";

/// The most changes in one patch.
pub const MAX_EDIT_CHANGES: usize = 32;

/// The most hunks in one change.
pub const MAX_EDIT_HUNKS: usize = 64;

/// The longest path, in bytes.
pub const MAX_EDIT_PATH_BYTES: usize = 384;

/// The most components in one path.
pub const MAX_EDIT_PATH_DEPTH: usize = 32;

/// The largest patch, as JSON. It travels in the command's arguments, so it
/// stays well inside [`crate::MAX_COMMAND_BYTES`].
pub const MAX_EDIT_PATCH_BYTES: usize = 24 * 1024;

/// The largest file an edit reads or writes.
pub const MAX_EDIT_FILE_BYTES: u64 = 1024 * 1024;

/// The longest reason the helper gives for a conflict or a refusal.
pub const MAX_EDIT_REASON_CHARS: usize = 300;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditPatch {
    pub changes: Vec<EditChange>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum EditChange {
    /// Creates a file that does not exist yet, with any missing directories.
    Add { path: String, content: String },
    /// Replaces text in an existing file, and optionally moves it to a path
    /// that does not exist yet. A move with no hunks keeps the content.
    Update {
        path: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        hunks: Vec<Hunk>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        move_to: Option<String>,
    },
    /// Removes an existing file.
    Delete { path: String },
    /// Writes a whole file: creates it, with any missing directories, or
    /// replaces an existing regular file and keeps its mode. `write` sends
    /// this only when the caller asked to overwrite; otherwise it sends
    /// [`EditChange::Add`], which refuses an existing file.
    Write { path: String, content: String },
}

/// One replacement. `old` must appear exactly once in the file, after the
/// earlier hunks of the same change are applied.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hunk {
    pub old: String,
    pub new: String,
}

impl EditChange {
    pub fn path(&self) -> &str {
        match self {
            Self::Add { path, .. }
            | Self::Update { path, .. }
            | Self::Delete { path }
            | Self::Write { path, .. } => path,
        }
    }

    /// The path the change leaves behind, and what it did.
    pub fn expected(&self) -> ChangedPath {
        match self {
            Self::Add { path, .. } => ChangedPath {
                path: path.clone(),
                action: ChangeAction::Added,
                from: None,
            },
            Self::Update {
                path,
                move_to: Some(to),
                ..
            } => ChangedPath {
                path: to.clone(),
                action: ChangeAction::Moved,
                from: Some(path.clone()),
            },
            Self::Update { path, .. } => ChangedPath {
                path: path.clone(),
                action: ChangeAction::Updated,
                from: None,
            },
            Self::Delete { path } => ChangedPath {
                path: path.clone(),
                action: ChangeAction::Deleted,
                from: None,
            },
            Self::Write { path, .. } => ChangedPath {
                path: path.clone(),
                action: ChangeAction::Written,
                from: None,
            },
        }
    }
}

/// Splits a workspace-relative path into its components, or says why it is
/// refused. Nothing here touches a file system.
pub fn check_path(path: &str) -> Result<Vec<&str>, String> {
    if path.is_empty() {
        return Err("the path is empty".into());
    }
    if path.len() > MAX_EDIT_PATH_BYTES {
        return Err(format!(
            "the path is longer than {MAX_EDIT_PATH_BYTES} bytes"
        ));
    }
    if path.starts_with('/') {
        return Err("the path must be relative to the workspace".into());
    }
    if path
        .chars()
        .any(|c| c == '\0' || c == '\\' || c.is_control())
    {
        return Err("the path contains a control character or a backslash".into());
    }
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() > MAX_EDIT_PATH_DEPTH {
        return Err(format!(
            "the path has more than {MAX_EDIT_PATH_DEPTH} components"
        ));
    }
    for part in &parts {
        match *part {
            "" => return Err("the path has an empty component".into()),
            "." | ".." => return Err("the path must not contain '.' or '..'".into()),
            _ => {}
        }
    }
    Ok(parts)
}

impl EditPatch {
    /// Checks the patch's shape and paths. A patch that passes still has to
    /// match the workspace; the helper checks that.
    pub fn validate(&self) -> Result<(), String> {
        if self.changes.is_empty() {
            return Err("the patch has no changes".into());
        }
        if self.changes.len() > MAX_EDIT_CHANGES {
            return Err(format!(
                "the patch has more than {MAX_EDIT_CHANGES} changes"
            ));
        }
        let size = serde_json::to_vec(self)
            .map(|v| v.len())
            .unwrap_or(usize::MAX);
        if size > MAX_EDIT_PATCH_BYTES {
            return Err(format!(
                "the patch is larger than {MAX_EDIT_PATCH_BYTES} bytes"
            ));
        }
        let mut paths: Vec<(&str, Vec<&str>)> = Vec::new();
        for change in &self.changes {
            let mut own = vec![change.path()];
            match change {
                EditChange::Add { content, .. } | EditChange::Write { content, .. } => {
                    if content.contains('\0') {
                        return Err(format!("{}: the content has a NUL byte", change.path()));
                    }
                }
                EditChange::Update { hunks, move_to, .. } => {
                    if hunks.is_empty() && move_to.is_none() {
                        return Err(format!(
                            "{}: an update needs a hunk or a move_to",
                            change.path()
                        ));
                    }
                    if hunks.len() > MAX_EDIT_HUNKS {
                        return Err(format!(
                            "{}: more than {MAX_EDIT_HUNKS} hunks",
                            change.path()
                        ));
                    }
                    for (n, hunk) in hunks.iter().enumerate() {
                        if hunk.old.is_empty() {
                            return Err(format!(
                                "{}: hunk {} has no old text to find",
                                change.path(),
                                n + 1
                            ));
                        }
                        if hunk.old == hunk.new {
                            return Err(format!(
                                "{}: hunk {} changes nothing",
                                change.path(),
                                n + 1
                            ));
                        }
                        if hunk.new.contains('\0') {
                            return Err(format!(
                                "{}: hunk {} has a NUL byte",
                                change.path(),
                                n + 1
                            ));
                        }
                    }
                    if let Some(to) = move_to {
                        own.push(to);
                    }
                }
                EditChange::Delete { .. } => {}
            }
            for path in own {
                let parts = check_path(path).map_err(|why| format!("{path}: {why}"))?;
                for (other, other_parts) in &paths {
                    let shorter = parts.len().min(other_parts.len());
                    if parts[..shorter] == other_parts[..shorter] {
                        return Err(format!(
                            "{path} and {other} overlap; give each file one change"
                        ));
                    }
                }
                paths.push((path, parts));
            }
        }
        Ok(())
    }
}

/// What the helper prints. Untrusted on the host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub enum EditOutcome {
    /// Every change was written.
    Applied { changed: Vec<ChangedPath> },
    /// The patch did not match the workspace, such as stale context or a
    /// file that already exists. Nothing was written.
    Conflict { path: String, reason: String },
    /// The patch was refused, such as a path through a symbolic link, or it
    /// could not be written and was rolled back. Nothing was changed.
    Refused { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangedPath {
    pub path: String,
    pub action: ChangeAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeAction {
    Added,
    Updated,
    Moved,
    Deleted,
    /// Created or replaced whole by [`EditChange::Write`].
    Written,
}

/// Applies the hunks of one change to text, or says which hunk failed.
pub fn apply_hunks(text: &str, hunks: &[Hunk]) -> Result<String, String> {
    let mut text = text.to_owned();
    for (n, hunk) in hunks.iter().enumerate() {
        let mut found = text.match_indices(hunk.old.as_str());
        let Some((at, _)) = found.next() else {
            return Err(format!(
                "hunk {} does not match the file; read it again and resend",
                n + 1
            ));
        };
        if found.next().is_some() {
            return Err(format!(
                "hunk {} matches more than once; add surrounding lines",
                n + 1
            ));
        }
        text.replace_range(at..at + hunk.old.len(), &hunk.new);
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update(path: &str, old: &str, new: &str) -> EditChange {
        EditChange::Update {
            path: path.into(),
            hunks: vec![Hunk {
                old: old.into(),
                new: new.into(),
            }],
            move_to: None,
        }
    }

    #[test]
    fn paths_stay_inside_the_workspace() {
        assert_eq!(check_path("src/main.py").unwrap(), vec!["src", "main.py"]);
        assert!(check_path(".hidden").is_ok());
        for bad in [
            "",
            "/etc/passwd",
            "../x",
            "a/../../x",
            "a/./b",
            "a//b",
            "a/",
            "a\\b",
            "a\nb",
        ] {
            assert!(check_path(bad).is_err(), "{bad:?}");
        }
        assert!(check_path(&"a/".repeat(40)).is_err());
        assert!(check_path(&"x".repeat(MAX_EDIT_PATH_BYTES + 1)).is_err());
    }

    #[test]
    fn patches_are_checked_before_they_are_sent() {
        let ok = EditPatch {
            changes: vec![
                update("a.py", "x", "y"),
                EditChange::Add {
                    path: "b/c.py".into(),
                    content: "print(1)\n".into(),
                },
            ],
        };
        assert!(ok.validate().is_ok());
        let outside = EditPatch {
            changes: vec![update("../a.py", "x", "y")],
        };
        assert!(outside.validate().unwrap_err().contains("'..'"));
        let twice = EditPatch {
            changes: vec![
                update("a.py", "x", "y"),
                EditChange::Delete {
                    path: "a.py".into(),
                },
            ],
        };
        assert!(twice.validate().unwrap_err().contains("overlap"));
        let nested = EditPatch {
            changes: vec![
                EditChange::Add {
                    path: "a".into(),
                    content: String::new(),
                },
                EditChange::Add {
                    path: "a/b".into(),
                    content: String::new(),
                },
            ],
        };
        assert!(nested.validate().is_err());
        let moved_onto = EditPatch {
            changes: vec![
                EditChange::Update {
                    path: "a".into(),
                    hunks: vec![],
                    move_to: Some("b".into()),
                },
                EditChange::Delete { path: "b".into() },
            ],
        };
        assert!(moved_onto.validate().is_err());
        assert!(EditPatch { changes: vec![] }.validate().is_err());
        assert!(
            EditPatch {
                changes: vec![update("a", "", "y")]
            }
            .validate()
            .is_err()
        );
        let big = EditPatch {
            changes: vec![EditChange::Add {
                path: "a".into(),
                content: "x".repeat(MAX_EDIT_PATCH_BYTES),
            }],
        };
        assert!(big.validate().is_err());
    }

    #[test]
    fn hunks_need_exactly_one_match() {
        let hunk = |old: &str, new: &str| Hunk {
            old: old.into(),
            new: new.into(),
        };
        assert_eq!(
            apply_hunks("a\nb\nc\n", &[hunk("b\n", "B\n"), hunk("c", "C")]).unwrap(),
            "a\nB\nC\n"
        );
        assert!(
            apply_hunks("a\n", &[hunk("z", "y")])
                .unwrap_err()
                .contains("does not match")
        );
        assert!(
            apply_hunks("a a", &[hunk("a", "b")])
                .unwrap_err()
                .contains("more than once")
        );
    }

    #[test]
    fn outcomes_refuse_unknown_fields() {
        let text = r#"{"result":"applied","changed":[{"path":"a","action":"added"}]}"#;
        assert!(serde_json::from_str::<EditOutcome>(text).is_ok());
        let text = r#"{"result":"applied","changed":[],"extra":1}"#;
        assert!(serde_json::from_str::<EditOutcome>(text).is_err());
    }
}
