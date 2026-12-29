use super::Mirror;
use std::{
    path::{Path, PathBuf},
    process::Command,
};

struct Repo {
    root: PathBuf,
    upstream: PathBuf,
    clone: PathBuf,
}

fn run(dir: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    let text = [out.stdout, out.stderr].concat();
    (
        out.status.success(),
        String::from_utf8_lossy(&text).trim().to_owned(),
    )
}

fn git(dir: &Path, args: &[&str]) -> String {
    let (ok, text) = run(dir, args);
    assert!(ok, "{args:?}: {text}");
    text
}

fn commit(dir: &Path, path: &str, content: &str) {
    let file = dir.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, content).unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", path]);
}

async fn cloned() -> Repo {
    let root = std::env::temp_dir().join(format!("hoot-git-test-{}", uuid::Uuid::new_v4()));
    let (seed, upstream) = (root.join("seed"), root.join("upstream.git"));
    std::fs::create_dir_all(&seed).unwrap();
    git(&seed, &["init", "-q", "-b", "main"]);
    commit(&seed, "README.md", "one");
    commit(&seed, "src/lib.rs", "two");
    git(&root, &["clone", "-q", "--bare", "seed", "upstream.git"]);
    let mirror = Mirror::open("acme/app", upstream.display().to_string(), None)
        .await
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/acme/app.git", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, mirror.router()).await });
    let dir = root.clone();
    tokio::task::spawn_blocking(move || git(&dir, &["clone", "-q", &url, "clone"]))
        .await
        .unwrap();
    Repo {
        clone: root.join("clone"),
        root,
        upstream,
    }
}

async fn push(repo: &Repo, args: &'static [&'static str]) -> (bool, String) {
    let dir = repo.clone.clone();
    tokio::task::spawn_blocking(move || run(&dir, args))
        .await
        .unwrap()
}

fn head(dir: &Path, name: &str) -> Option<String> {
    let (ok, sha) = run(dir, &["rev-parse", "--verify", name]);
    ok.then_some(sha)
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_branch_is_fetched_and_pushed_through() {
    let repo = cloned().await;
    git(&repo.clone, &["checkout", "-q", "-b", "fix/typo"]);
    commit(&repo.clone, "README.md", "three");
    let (ok, text) = push(&repo, &["push", "origin", "fix/typo"]).await;
    assert!(ok, "{text}");
    assert_eq!(head(&repo.upstream, "fix/typo"), head(&repo.clone, "HEAD"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_default_branch_force_pushes_deletions_and_tags_are_refused() {
    let repo = cloned().await;
    git(&repo.clone, &["checkout", "-q", "-b", "feature"]);
    commit(&repo.clone, "README.md", "three");
    assert!(push(&repo, &["push", "origin", "feature"]).await.0);
    let before = head(&repo.upstream, "feature");
    let main = head(&repo.upstream, "main");

    git(&repo.clone, &["commit", "-q", "--amend", "-m", "rewritten"]);
    git(&repo.clone, &["tag", "v1"]);
    for args in [
        &["push", "origin", "HEAD:main"] as &[&str],
        &["push", "--force", "origin", "feature"],
        &["push", "origin", ":feature"],
        &["push", "origin", "v1"],
    ] {
        let (ok, text) = push(&repo, args).await;
        assert!(!ok, "{args:?}: {text}");
        assert!(text.contains("hoot:"), "{args:?}: {text}");
    }
    assert_eq!(head(&repo.upstream, "feature"), before);
    assert_eq!(head(&repo.upstream, "main"), main);
    assert_eq!(head(&repo.upstream, "v1"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn automation_files_are_refused_and_nothing_in_the_push_arrives() {
    let repo = cloned().await;
    git(&repo.clone, &["checkout", "-q", "-b", "clean"]);
    commit(&repo.clone, "README.md", "three");
    git(&repo.clone, &["checkout", "-q", "-b", "sneaky"]);
    commit(&repo.clone, ".GitHub/workflows/x.yml", "on: push");
    let (ok, text) = push(&repo, &["push", "origin", "clean", "sneaky"]).await;
    assert!(!ok, "{text}");
    assert!(text.contains("hoot:"), "{text}");
    assert_eq!(head(&repo.upstream, "clean"), None);
    assert_eq!(head(&repo.upstream, "sneaky"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_sandbox_setup_reaches_the_mirror_through_the_proxy_and_can_push() {
    let repo = cloned().await;
    let mirror = Mirror::open("acme/app", repo.upstream.display().to_string(), None)
        .await
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, mirror.router()).await });
    let commit_sha = head(&repo.upstream, "main").unwrap();
    let workspace = repo.root.join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    git(&workspace, &["init", "-q"]);
    std::fs::write(workspace.join("README.md"), "one").unwrap();
    let argv = crate::sandbox::history::fetch(
        "file:///nowhere",
        "http://git.hoot/acme/app.git",
        &commit_sha,
    );
    let env: Vec<_> = super::guest_env()
        .into_iter()
        .map(|(name, value)| {
            if name == "GIT_CONFIG_VALUE_0" {
                (name, proxy.clone())
            } else {
                (name, value)
            }
        })
        .collect();
    let dir = workspace.clone();
    let pushed = tokio::task::spawn_blocking(move || {
        let done = |argv: &[String]| {
            Command::new(&argv[0])
                .args(&argv[1..])
                .envs(env.clone())
                .current_dir(&dir)
                .status()
                .unwrap()
                .success()
        };
        let push = ["git", "push", "origin", "HEAD:fix/proxy"].map(str::to_owned);
        done(&argv) && {
            std::fs::write(dir.join("README.md"), "changed").unwrap();
            done(&["git", "commit", "-qam", "change"].map(str::to_owned)) && done(&push)
        }
    })
    .await
    .unwrap();
    assert!(pushed);
    assert_eq!(head(&repo.upstream, "fix/proxy"), head(&workspace, "HEAD"));
}
