use std::{env, process::Command};

fn main() {
    for path in [
        "migrations",
        "docs",
        "ui/src",
        "ui/build.mjs",
        "ui/package.json",
        "ui/package-lock.json",
        "ui/tsconfig.json",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }

    // Keep the frontend in Cargo's profile-specific build directory. No
    // source-tree assets are rewritten and no package installs occur here.
    let result = Command::new("node")
        .current_dir("ui")
        .arg("build.mjs")
        .arg(env::var_os("OUT_DIR").unwrap())
        .status()
        .expect("Building Hoot requires Node.js 22.12 or later. Run make bootstrap");
    assert!(
        result.success(),
        "Dashboard build failed. Install locked dependencies with npm --prefix ui ci"
    );
}
