pub(super) fn fetch(url: &str, commit: &str) -> Vec<String> {
    [
        "git",
        "fetch",
        "--quiet",
        "--no-tags",
        "--depth=200",
        url,
        &format!("{commit}:refs/remotes/origin/pinned"),
    ]
    .map(str::to_owned)
    .to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{path::Path, process::Command};

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    #[test]
    fn the_workspace_can_read_the_commits_behind_its_snapshot() {
        let root = std::env::temp_dir().join(format!("hoot-history-{}", uuid::Uuid::new_v4()));
        let (origin, workspace) = (root.join("origin"), root.join("workspace"));
        std::fs::create_dir_all(&origin).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        git(&origin, &["init", "-q"]);
        for message in ["added", "removed"] {
            git(&origin, &["commit", "-q", "--allow-empty", "-m", message]);
        }
        let head = git(&origin, &["rev-parse", "HEAD"]);
        git(&workspace, &["init", "-q"]);
        let argv = fetch(&format!("file://{}", origin.display()), &head);
        let done = Command::new(&argv[0])
            .args(&argv[1..])
            .current_dir(&workspace)
            .status()
            .unwrap();
        assert!(done.success());
        let log = git(&workspace, &["log", "--format=%s", "origin/pinned"]);
        assert_eq!(log, "removed\nadded");
        std::fs::remove_dir_all(root).unwrap();
    }
}
