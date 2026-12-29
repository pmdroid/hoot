const SCRIPT: &str = r#"url=$1
git config --get "http.http://git.hoot/.proxy" >/dev/null 2>&1 && url=$2
git remote get-url origin >/dev/null 2>&1 || git remote add origin "$url" || exit 1
git fetch --quiet --no-tags --depth=200 "$url" "$3:refs/remotes/origin/pinned" || exit 1
git rev-parse --quiet --verify HEAD >/dev/null || git reset --quiet refs/remotes/origin/pinned"#;

pub(super) fn fetch(public: &str, guarded: &str, commit: &str) -> Vec<String> {
    ["sh", "-c", SCRIPT, "sh", public, guarded, commit]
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
        let argv = fetch(
            &format!("file://{}", origin.display()),
            "file:///nowhere",
            &head,
        );
        let done = Command::new(&argv[0])
            .args(&argv[1..])
            .current_dir(&workspace)
            .status()
            .unwrap();
        assert!(done.success());
        let log = git(&workspace, &["log", "--format=%s", "origin/pinned"]);
        assert_eq!(log, "removed\nadded");
        assert_eq!(git(&workspace, &["rev-parse", "HEAD"]), head);
        std::fs::remove_dir_all(root).unwrap();
    }
}
