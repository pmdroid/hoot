use std::{env, process::Command};

fn main() {
    for path in [
        "packages/sdk",
        "plugins",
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
    let auth = Command::new("bun")
        .arg("packages/sdk/auth-build.ts")
        .arg(output.join("auth.json"))
        .status()
        .expect("Building plugin authentication metadata requires Bun 1.3");
    assert!(auth.success(), "Plugin metadata build failed");

    for id in ["linear", "github", "datadog", "sentry"] {
        let plugin = Command::new("bun")
            .args(["packages/sdk/build.ts", id])
            .arg(output.join(format!("{id}.js")))
            .status()
            .expect("Building plugins requires Bun 1.3");
        assert!(plugin.success(), "{id} plugin build failed");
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
