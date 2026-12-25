//! `hoot-guestd edit`: applies one [`EditPatch`] to the workspace.
//!
//! The daemon runs this helper like any other command, as the workload
//! account, so it can change nothing the workload could not change itself.
//! What it adds is care: it walks every path from the workspace one
//! component at a time with `O_NOFOLLOW`, so a symbolic link never takes an
//! edit outside the workspace, it checks every change before it writes
//! anything, and it writes each file through a temporary file and a rename.
//! If a write fails part way, the files already written are put back.

use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use hoot_sandbox_protocol::edit::{
    ChangedPath, EditChange, EditOutcome, EditPatch, MAX_EDIT_FILE_BYTES, MAX_EDIT_PATCH_BYTES,
    MAX_EDIT_REASON_CHARS, apply_hunks, check_path,
};

/// Parses the patch, applies it under `workspace` and returns what to print.
pub fn run(workspace: &Path, patch_json: &str) -> EditOutcome {
    if patch_json.len() > MAX_EDIT_PATCH_BYTES {
        return refused("the patch is too large");
    }
    let patch: EditPatch = match serde_json::from_str(patch_json) {
        Ok(patch) => patch,
        Err(error) => return refused(format!("the patch did not parse: {error}")),
    };
    if let Err(why) = patch.validate() {
        return refused(why);
    }
    let root = match open_dir(workspace) {
        Ok(root) => root,
        Err(error) => return refused(format!("cannot open the workspace: {error}")),
    };
    apply(&root, &patch)
}

fn clip(mut text: String) -> String {
    if text.len() > MAX_EDIT_REASON_CHARS {
        let mut end = MAX_EDIT_REASON_CHARS;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

fn refused(reason: impl Into<String>) -> EditOutcome {
    EditOutcome::Refused {
        reason: clip(reason.into()),
    }
}

fn conflict(path: &str, reason: impl Into<String>) -> EditOutcome {
    EditOutcome::Conflict {
        path: path.to_owned(),
        reason: clip(reason.into()),
    }
}

pub(crate) fn cstr(name: &str) -> io::Result<CString> {
    CString::new(name).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
}

pub(crate) fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

pub(crate) fn open_dir(path: &Path) -> io::Result<OwnedFd> {
    let path = CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: a valid C string; the descriptor is owned below.
    let fd = check(unsafe {
        libc::open(
            path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    })?;
    // SAFETY: open returned a new descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Opens a directory below `dir` without following a symbolic link.
pub(crate) fn open_dir_at(dir: &OwnedFd, name: &str) -> io::Result<OwnedFd> {
    let name = cstr(name)?;
    // SAFETY: a valid descriptor and C string; the result is owned below.
    let fd = check(unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    })?;
    // SAFETY: openat returned a new descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Missing,
    File { mode: u32, size: u64 },
    Link,
    Directory,
    Other,
}

pub(crate) fn kind_at(dir: &OwnedFd, name: &str) -> io::Result<Kind> {
    let name = cstr(name)?;
    // SAFETY: stat is plain data and fully written on success.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: a valid descriptor, C string and stat buffer.
    let result = unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            &mut stat,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if result < 0 {
        let error = io::Error::last_os_error();
        return if error.kind() == io::ErrorKind::NotFound {
            Ok(Kind::Missing)
        } else {
            Err(error)
        };
    }
    Ok(match stat.st_mode & libc::S_IFMT {
        libc::S_IFREG => Kind::File {
            mode: stat.st_mode & 0o7777,
            size: stat.st_size as u64,
        },
        libc::S_IFLNK => Kind::Link,
        libc::S_IFDIR => Kind::Directory,
        _ => Kind::Other,
    })
}

fn read_at(dir: &OwnedFd, name: &str) -> io::Result<Vec<u8>> {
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
    file.take(MAX_EDIT_FILE_BYTES + 1).read_to_end(&mut data)?;
    if data.len() as u64 > MAX_EDIT_FILE_BYTES {
        return Err(io::Error::other("the file is too large"));
    }
    Ok(data)
}

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Writes `data` to a new temporary file in `dir` and renames it to `name`.
/// With `replace` false the rename fails when `name` exists.
fn write_at(dir: &OwnedFd, name: &str, data: &[u8], mode: u32, replace: bool) -> io::Result<()> {
    let temp = format!(
        ".hoot-edit-{}-{}.tmp",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
    );
    let ctemp = cstr(&temp)?;
    // SAFETY: a valid descriptor and C string; the result is owned below.
    let fd = check(unsafe {
        libc::openat(
            dir.as_raw_fd(),
            ctemp.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    })?;
    // SAFETY: openat returned a new descriptor.
    let mut file = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
    let written = (|| {
        file.write_all(data)?;
        // SAFETY: a valid descriptor.
        check(unsafe { libc::fchmod(file.as_raw_fd(), mode as libc::mode_t) })?;
        file.sync_all()?;
        let cname = cstr(name)?;
        let flags = if replace { 0 } else { libc::RENAME_NOREPLACE };
        // The raw system call, because the musl the static guest binary links
        // against has no renameat2 wrapper.
        // SAFETY: valid descriptors and C strings.
        let result = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                dir.as_raw_fd(),
                ctemp.as_ptr(),
                dir.as_raw_fd(),
                cname.as_ptr(),
                flags,
            )
        };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    })();
    if written.is_err() {
        // SAFETY: valid descriptor and C string.
        unsafe { libc::unlinkat(dir.as_raw_fd(), ctemp.as_ptr(), 0) };
    }
    written
}

fn unlink_at(dir: &OwnedFd, name: &str, directory: bool) -> io::Result<()> {
    let cname = cstr(name)?;
    let flags = if directory { libc::AT_REMOVEDIR } else { 0 };
    // SAFETY: a valid descriptor and C string.
    check(unsafe { libc::unlinkat(dir.as_raw_fd(), cname.as_ptr(), flags) })?;
    Ok(())
}

fn mkdir_at(dir: &OwnedFd, name: &str) -> io::Result<()> {
    let cname = cstr(name)?;
    // SAFETY: a valid descriptor and C string.
    check(unsafe { libc::mkdirat(dir.as_raw_fd(), cname.as_ptr(), 0o755) })?;
    Ok(())
}

/// Where a path's parent stands before anything is written.
struct Parent {
    /// The deepest directory that exists.
    dir: OwnedFd,
    /// Components below it that have to be created, then the file name.
    missing: Vec<String>,
    name: String,
}

/// Walks to the parent of `path` without following links. Directories that
/// do not exist yet are allowed only when `create` is set.
fn locate(root: &OwnedFd, path: &str, create: bool) -> Result<Parent, EditOutcome> {
    let parts = check_path(path).map_err(|why| refused(format!("{path}: {why}")))?;
    let (name, dirs) = parts.split_last().expect("a checked path has a component");
    let mut dir = open_dir_at(root, ".").map_err(|e| refused(e.to_string()))?;
    let mut missing = Vec::new();
    for (n, part) in dirs.iter().enumerate() {
        match kind_at(&dir, part).map_err(|e| refused(format!("{path}: {e}")))? {
            Kind::Directory => {
                dir = open_dir_at(&dir, part).map_err(|e| {
                    if e.raw_os_error() == Some(libc::ELOOP) {
                        refused(format!("{path}: goes through a symbolic link"))
                    } else {
                        refused(format!("{path}: {e}"))
                    }
                })?;
            }
            Kind::Link => {
                return Err(refused(format!("{path}: goes through a symbolic link")));
            }
            Kind::Missing if create => {
                missing.extend(dirs[n..].iter().map(|part| part.to_string()));
                break;
            }
            Kind::Missing => return Err(conflict(path, "the file does not exist")),
            Kind::File { .. } | Kind::Other => {
                return Err(conflict(path, format!("{part} is not a directory")));
            }
        }
    }
    Ok(Parent {
        dir,
        missing,
        name: name.to_string(),
    })
}

/// One write, checked and ready.
enum Step {
    /// Write a new file that must not exist.
    Create { parent: Parent, data: Vec<u8> },
    /// Replace an existing file.
    Replace {
        parent: Parent,
        data: Vec<u8>,
        mode: u32,
        original: Vec<u8>,
    },
    /// Remove an existing file.
    Remove {
        parent: Parent,
        mode: u32,
        original: Vec<u8>,
    },
}

enum Undo {
    Remove {
        dir: OwnedFd,
        name: String,
    },
    Restore {
        dir: OwnedFd,
        name: String,
        data: Vec<u8>,
        mode: u32,
    },
    Rmdir {
        dir: OwnedFd,
        name: String,
    },
}

/// Reads an existing regular file for an update, a move or a delete.
fn existing(root: &OwnedFd, path: &str) -> Result<(Parent, u32, Vec<u8>), EditOutcome> {
    let parent = locate(root, path, false)?;
    let mode =
        match kind_at(&parent.dir, &parent.name).map_err(|e| refused(format!("{path}: {e}")))? {
            Kind::File { mode, size } if size <= MAX_EDIT_FILE_BYTES => mode,
            Kind::File { .. } => return Err(conflict(path, "the file is larger than 1 MiB")),
            Kind::Missing => return Err(conflict(path, "the file does not exist")),
            Kind::Link => return Err(refused(format!("{path}: is a symbolic link"))),
            Kind::Directory => return Err(conflict(path, "is a directory, not a file")),
            Kind::Other => return Err(conflict(path, "is not a regular file")),
        };
    let data = read_at(&parent.dir, &parent.name).map_err(|e| {
        if e.raw_os_error() == Some(libc::ELOOP) {
            refused(format!("{path}: is a symbolic link"))
        } else {
            conflict(path, e.to_string())
        }
    })?;
    Ok((parent, mode, data))
}

fn fresh(root: &OwnedFd, path: &str) -> Result<Parent, EditOutcome> {
    let parent = locate(root, path, true)?;
    if parent.missing.is_empty() {
        match kind_at(&parent.dir, &parent.name).map_err(|e| refused(format!("{path}: {e}")))? {
            Kind::Missing => {}
            Kind::Link => return Err(refused(format!("{path}: is a symbolic link"))),
            _ => return Err(conflict(path, "already exists")),
        }
    }
    Ok(parent)
}

fn plan(root: &OwnedFd, patch: &EditPatch) -> Result<Vec<Step>, EditOutcome> {
    let mut steps = Vec::new();
    for change in &patch.changes {
        match change {
            EditChange::Add { path, content } => {
                let parent = fresh(root, path)?;
                steps.push(Step::Create {
                    parent,
                    data: content.clone().into_bytes(),
                });
            }
            EditChange::Update {
                path,
                hunks,
                move_to,
            } => {
                let (parent, mode, original) = existing(root, path)?;
                let data = if hunks.is_empty() {
                    original.clone()
                } else {
                    let text = std::str::from_utf8(&original)
                        .map_err(|_| conflict(path, "is not UTF-8 text"))?;
                    apply_hunks(text, hunks)
                        .map_err(|why| conflict(path, why))?
                        .into_bytes()
                };
                if data.len() as u64 > MAX_EDIT_FILE_BYTES {
                    return Err(conflict(path, "the result would be larger than 1 MiB"));
                }
                match move_to {
                    None => steps.push(Step::Replace {
                        parent,
                        data,
                        mode,
                        original,
                    }),
                    Some(to) => {
                        let target = fresh(root, to)?;
                        steps.push(Step::Create {
                            parent: target,
                            data,
                        });
                        steps.push(Step::Remove {
                            parent,
                            mode,
                            original,
                        });
                    }
                }
            }
            EditChange::Write { path, content } => {
                let data = content.clone().into_bytes();
                if data.len() as u64 > MAX_EDIT_FILE_BYTES {
                    return Err(conflict(path, "the file would be larger than 1 MiB"));
                }
                let parent = locate(root, path, true)?;
                let kind = if parent.missing.is_empty() {
                    kind_at(&parent.dir, &parent.name)
                        .map_err(|e| refused(format!("{path}: {e}")))?
                } else {
                    Kind::Missing
                };
                match kind {
                    Kind::Missing => steps.push(Step::Create { parent, data }),
                    Kind::Link => return Err(refused(format!("{path}: is a symbolic link"))),
                    Kind::Directory => return Err(conflict(path, "is a directory, not a file")),
                    Kind::Other => return Err(conflict(path, "is not a regular file")),
                    Kind::File { .. } => {
                        let (parent, mode, original) = existing(root, path)?;
                        steps.push(Step::Replace {
                            parent,
                            data,
                            mode,
                            original,
                        });
                    }
                }
            }
            EditChange::Delete { path } => {
                let (parent, mode, original) = existing(root, path)?;
                steps.push(Step::Remove {
                    parent,
                    mode,
                    original,
                });
            }
        }
    }
    Ok(steps)
}

/// Creates the missing directories of a new file and returns its directory.
fn make_dirs(parent: &Parent, undo: &mut Vec<Undo>) -> io::Result<OwnedFd> {
    let mut dir = open_dir_at(&parent.dir, ".")?;
    for part in &parent.missing {
        match mkdir_at(&dir, part) {
            Ok(()) => undo.push(Undo::Rmdir {
                dir: open_dir_at(&dir, ".")?,
                name: part.clone(),
            }),
            // Another change of this patch created it a moment ago.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        dir = open_dir_at(&dir, part)?;
    }
    Ok(dir)
}

fn execute(steps: &[Step], undo: &mut Vec<Undo>) -> io::Result<()> {
    for step in steps {
        match step {
            Step::Create { parent, data } => {
                let dir = make_dirs(parent, undo)?;
                write_at(&dir, &parent.name, data, 0o644, false)?;
                undo.push(Undo::Remove {
                    dir,
                    name: parent.name.clone(),
                });
            }
            Step::Replace {
                parent,
                data,
                mode,
                original,
            } => {
                write_at(&parent.dir, &parent.name, data, *mode, true)?;
                undo.push(Undo::Restore {
                    dir: open_dir_at(&parent.dir, ".")?,
                    name: parent.name.clone(),
                    data: original.clone(),
                    mode: *mode,
                });
            }
            Step::Remove {
                parent,
                mode,
                original,
            } => {
                unlink_at(&parent.dir, &parent.name, false)?;
                undo.push(Undo::Restore {
                    dir: open_dir_at(&parent.dir, ".")?,
                    name: parent.name.clone(),
                    data: original.clone(),
                    mode: *mode,
                });
            }
        }
    }
    Ok(())
}

fn rollback(undo: Vec<Undo>) -> bool {
    let mut clean = true;
    for step in undo.into_iter().rev() {
        let result = match step {
            Undo::Remove { dir, name } => unlink_at(&dir, &name, false),
            Undo::Restore {
                dir,
                name,
                data,
                mode,
            } => write_at(&dir, &name, &data, mode, true),
            Undo::Rmdir { dir, name } => unlink_at(&dir, &name, true),
        };
        clean &= result.is_ok();
    }
    clean
}

fn apply(root: &OwnedFd, patch: &EditPatch) -> EditOutcome {
    let steps = match plan(root, patch) {
        Ok(steps) => steps,
        Err(outcome) => return outcome,
    };
    let mut undo = Vec::new();
    if let Err(error) = execute(&steps, &mut undo) {
        return if rollback(undo) {
            refused(format!(
                "could not write the edit, so nothing was changed: {error}"
            ))
        } else {
            refused(format!(
                "could not write the edit and could not undo every part of it: {error}"
            ))
        };
    }
    let changed: Vec<ChangedPath> = patch.changes.iter().map(EditChange::expected).collect();
    EditOutcome::Applied { changed }
}

/// The exit code that goes with an outcome.
pub fn exit_code(outcome: &EditOutcome) -> u8 {
    match outcome {
        EditOutcome::Applied { .. } => 0,
        EditOutcome::Conflict { .. } | EditOutcome::Refused { .. } => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoot_sandbox_protocol::edit::{ChangeAction, Hunk};
    use std::fs;
    use std::path::PathBuf;

    fn workspace(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hoot-edit-{name}-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn run_patch(dir: &Path, changes: Vec<EditChange>) -> EditOutcome {
        run(dir, &serde_json::to_string(&EditPatch { changes }).unwrap())
    }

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

    fn listing(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) {
            for entry in fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                let rel = path.strip_prefix(base).unwrap().display().to_string();
                if entry.file_type().unwrap().is_dir() {
                    out.push(format!("{rel}/"));
                    walk(base, &path, out);
                } else {
                    out.push(rel);
                }
            }
        }
        walk(dir, dir, &mut out);
        out.sort();
        out
    }

    #[test]
    fn adds_changes_moves_and_deletes_without_git() {
        let dir = workspace("all");
        fs::write(dir.join("a.py"), "x = 1\nprint(x)\n").unwrap();
        fs::write(dir.join("old.txt"), "keep me\n").unwrap();
        fs::write(dir.join("gone.txt"), "bye\n").unwrap();
        let outcome = run_patch(
            &dir,
            vec![
                EditChange::Add {
                    path: "pkg/sub/new.py".into(),
                    content: "print('new')\n".into(),
                },
                update("a.py", "x = 1\n", "x = 2\n"),
                EditChange::Update {
                    path: "old.txt".into(),
                    hunks: vec![],
                    move_to: Some("moved/new.txt".into()),
                },
                EditChange::Delete {
                    path: "gone.txt".into(),
                },
            ],
        );
        let EditOutcome::Applied { changed } = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(changed.len(), 4);
        assert_eq!(changed[2].action, ChangeAction::Moved);
        assert_eq!(changed[2].from.as_deref(), Some("old.txt"));
        assert_eq!(
            fs::read_to_string(dir.join("a.py")).unwrap(),
            "x = 2\nprint(x)\n"
        );
        assert_eq!(
            fs::read_to_string(dir.join("moved/new.txt")).unwrap(),
            "keep me\n"
        );
        assert_eq!(
            listing(&dir),
            [
                "a.py",
                "moved/",
                "moved/new.txt",
                "pkg/",
                "pkg/sub/",
                "pkg/sub/new.py"
            ]
        );
        assert!(!dir.join(".git").exists());
    }

    #[test]
    fn stale_context_changes_nothing() {
        let dir = workspace("stale");
        fs::write(dir.join("a.py"), "x = 1\n").unwrap();
        fs::write(dir.join("b.py"), "y = 1\n").unwrap();
        let outcome = run_patch(
            &dir,
            vec![
                EditChange::Add {
                    path: "new/c.py".into(),
                    content: "z\n".into(),
                },
                update("a.py", "x = 1", "x = 2"),
                update("b.py", "y = 9", "y = 2"),
            ],
        );
        let EditOutcome::Conflict { path, reason } = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(path, "b.py");
        assert!(reason.contains("does not match"), "{reason}");
        assert_eq!(fs::read_to_string(dir.join("a.py")).unwrap(), "x = 1\n");
        assert_eq!(listing(&dir), ["a.py", "b.py"]);
    }

    #[test]
    fn symbolic_links_never_lead_outside() {
        let outside = workspace("outside");
        fs::write(outside.join("secret"), "s\n").unwrap();
        let dir = workspace("links");
        std::os::unix::fs::symlink(&outside, dir.join("out")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret"), dir.join("link")).unwrap();
        for change in [
            EditChange::Add {
                path: "out/x".into(),
                content: "x".into(),
            },
            update("out/secret", "s", "t"),
            update("link", "s", "t"),
            EditChange::Delete {
                path: "link".into(),
            },
            EditChange::Add {
                path: "link".into(),
                content: "x".into(),
            },
        ] {
            let outcome = run_patch(&dir, vec![change]);
            let EditOutcome::Refused { reason } = &outcome else {
                panic!("{outcome:?}");
            };
            assert!(reason.contains("symbolic link"), "{reason}");
        }
        assert_eq!(fs::read_to_string(outside.join("secret")).unwrap(), "s\n");
        assert_eq!(listing(&outside), ["secret"]);
    }

    #[test]
    fn unsafe_patches_are_refused_before_reading() {
        let dir = workspace("unsafe");
        for patch in [
            r#"{"changes":[{"op":"add","path":"/etc/x","content":""}]}"#,
            r#"{"changes":[{"op":"delete","path":"../x"}]}"#,
            r#"{"changes":[{"op":"delete","path":"x","extra":1}]}"#,
            "not json",
        ] {
            assert!(
                matches!(run(&dir, patch), EditOutcome::Refused { .. }),
                "{patch}"
            );
        }
    }

    #[test]
    fn existing_files_and_missing_files_conflict() {
        let dir = workspace("exists");
        fs::write(dir.join("a"), "a").unwrap();
        fs::create_dir(dir.join("d")).unwrap();
        assert!(matches!(
            run_patch(
                &dir,
                vec![EditChange::Add {
                    path: "a".into(),
                    content: String::new()
                }]
            ),
            EditOutcome::Conflict { .. }
        ));
        assert!(matches!(
            run_patch(&dir, vec![update("missing", "a", "b")]),
            EditOutcome::Conflict { .. }
        ));
        assert!(matches!(
            run_patch(&dir, vec![EditChange::Delete { path: "d".into() }]),
            EditOutcome::Conflict { .. }
        ));
        assert!(matches!(
            run_patch(
                &dir,
                vec![EditChange::Add {
                    path: "a/b".into(),
                    content: String::new()
                }]
            ),
            EditOutcome::Conflict { .. }
        ));
    }

    #[test]
    fn a_failed_write_is_rolled_back() {
        let dir = workspace("rollback");
        fs::write(dir.join("a"), "one\n").unwrap();
        fs::create_dir(dir.join("locked")).unwrap();
        let mut perms = fs::metadata(dir.join("locked")).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o555);
        fs::set_permissions(dir.join("locked"), perms).unwrap();
        // Root ignores directory permissions, so the test only means
        // something for an unprivileged user.
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let outcome = run_patch(
            &dir,
            vec![
                update("a", "one", "two"),
                EditChange::Add {
                    path: "locked/x".into(),
                    content: "x".into(),
                },
            ],
        );
        assert!(
            matches!(outcome, EditOutcome::Refused { .. }),
            "{outcome:?}"
        );
        assert_eq!(fs::read_to_string(dir.join("a")).unwrap(), "one\n");
    }
}
