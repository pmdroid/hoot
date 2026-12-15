use std::{env, process::Command};

fn main() {
    for path in [
        "packages/sdk",
        "plugins/linear",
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

    let output = std::path::PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let plugin = Command::new("bun")
        .args(["packages/sdk/build.ts", "linear"])
        .arg(output.join("linear.js"))
        .status()
        .expect("Building the Linear plugin requires Bun 1.3");
    assert!(plugin.success(), "Linear plugin build failed");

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
