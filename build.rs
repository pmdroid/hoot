use std::{env, path::Path, process::Command};

/// Reviewed planners bundled into the binary as `$OUT_DIR/<id>.js`. A provider
/// PR adds its id here in the same change that adds `plugins/<id>/index.ts`
/// and the `include_str!` in its Rust host module, so every commit builds.
const PLUGINS: &[&str] = &["linear", "datadog", "sentry", "github"];

/// Test-only bundles: (id, entry). They exercise the SDK inside QuickJS and
/// are never registered as providers.
const FIXTURES: &[(&str, &str)] = &[
    ("rest_fixture", "packages/sdk/fixtures/rest/index.ts"),
    ("http_fixture", "packages/sdk/fixtures/http/index.ts"),
    // The Apps setup sample planner. Settings host tests replay its option
    // sources and connection test through QuickJS.
    ("sample_agent", "packages/sdk/fixtures/setup/index.ts"),
];

fn bundle(id: &str, entry: Option<&str>, output: &Path) {
    let status = Command::new("bun")
        .arg("packages/sdk/build.ts")
        .arg(id)
        .arg(output.join(format!("{id}.js")))
        .args(entry)
        .status()
        .expect("Building plugins requires Bun 1.3");
    assert!(status.success(), "{id} plugin build failed");
}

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

    // Model-facing tool metadata. tools-build.ts loads every
    // `plugins/<id>/tools.ts`, so adding tools needs no change here. Zod and
    // schema generation stay in Bun and never enter a QuickJS bundle.
    for (file, args) in [
        ("tools.json", None),
        ("tool-fixtures.json", Some("--fixtures")),
    ] {
        let status = Command::new("bun")
            .arg("packages/sdk/tools-build.ts")
            .arg(output.join(file))
            .args(args)
            .status()
            .expect("Building the tool manifest requires Bun 1.3");
        assert!(
            status.success(),
            "Tool manifest build failed. Run make bootstrap to install the SDK dependencies"
        );
    }

    // Apps metadata from every `plugins/<id>/setup.ts`. Building it here makes
    // an invalid declaration fail the build. The host loads `setup.json` in
    // PAS-3916; the dashboard renders it in PAS-3917.
    // `setup-fixtures.json` holds the SDK sample entries for host tests.
    for (file, args) in [
        ("setup.json", None),
        ("setup-fixtures.json", Some("--fixtures")),
    ] {
        let setup = Command::new("bun")
            .arg("packages/sdk/setup-build.ts")
            .arg(output.join(file))
            .args(args)
            .status()
            .expect("Building the Apps setup manifest requires Bun 1.3");
        assert!(setup.success(), "Apps setup manifest build failed");
    }

    // Network and credential declarations. access-build.ts loads every
    // `plugins/<id>/access.ts`; the host admits only approved declarations.
    for (file, args) in [
        ("access.json", None),
        ("access-fixtures.json", Some("--fixtures")),
    ] {
        let status = Command::new("bun")
            .arg("packages/sdk/access-build.ts")
            .arg(output.join(file))
            .args(args)
            .status()
            .expect("Building the access manifest requires Bun 1.3");
        assert!(status.success(), "Access manifest build failed");
    }

    // Bundle lookup for the broker by plugin id. Fixtures exist in tests only.
    let mut bundles = String::from("pub(crate) static BUNDLES: &[(&str, &str)] = &[\n");
    for id in PLUGINS {
        bundle(id, None, &output);
        bundles.push_str(&format!(
            "    ({id:?}, include_str!(concat!(env!(\"OUT_DIR\"), \"/{id}.js\"))),\n"
        ));
    }
    // Planner registry for the settings host: plugin id → reviewed bundle.
    // A setup entry without a planner here is inactive.
    let planners: String = PLUGINS
        .iter()
        .map(|id| format!("({id:?}, include_str!(concat!(env!(\"OUT_DIR\"), \"/{id}.js\"))),\n"))
        .collect();
    std::fs::write(output.join("planners.rs"), format!("&[\n{planners}]\n"))
        .expect("write planner registry");
    for (id, entry) in FIXTURES {
        bundle(id, Some(entry), &output);
        bundles.push_str(&format!(
            "    #[cfg(test)]\n    ({id:?}, include_str!(concat!(env!(\"OUT_DIR\"), \"/{id}.js\"))),\n"
        ));
    }
    bundles.push_str("];\n");
    std::fs::write(output.join("bundles.rs"), bundles).expect("write bundles.rs");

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
