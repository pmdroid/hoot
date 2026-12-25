use std::{env, fmt::Write as _, fs, path::Path, process::Command};

/// SDK fixtures bundle as `<dir>_fixture` unless listed here. The Apps setup
/// sample keeps the plugin id its setup entries and settings tests use, and
/// the skills fixture keeps the `signals` id its tool names carry.
const FIXTURE_IDS: &[(&str, &str)] = &[
    ("setup", "sample_agent"),
    ("connected", "app_fixture"),
    ("skills", "signals"),
];

/// Directories under `dir` that contain `index.ts`, sorted. Every reviewed
/// planner in `plugins/<id>/index.ts` is bundled as `$OUT_DIR/<id>.js`, so a
/// new plugin needs no change here.
fn discover(dir: &str) -> Vec<String> {
    let mut found: Vec<String> = fs::read_dir(dir)
        .unwrap_or_else(|_| panic!("missing {dir}"))
        .filter_map(|e| e.ok())
        .filter(|e| e.path().join("index.ts").is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    found.sort();
    for id in &found {
        assert!(
            id.starts_with(|c: char| c.is_ascii_lowercase())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
            "invalid plugin directory {dir}/{id}"
        );
    }
    found
}

/// The Bun release that CI and release builds use, as set in the CI
/// workflows. The digests in `src/registry/upgrades.json` are those of
/// bundles built with it; another Bun release can emit other bytes.
const PINNED_BUN: &str = "1.3.14";

/// Records the Bun release of this build for the embedded upgrade error and
/// warns when it is not the pinned one. The build itself continues.
fn note_bun_version() {
    let version = Command::new("bun")
        .arg("--version")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|text| text.trim().to_owned())
        .filter(|text| {
            !text.is_empty()
                && text
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
        })
        .unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=HOOT_BUILD_BUN={version}");
    println!("cargo:rustc-env=HOOT_PINNED_BUN={PINNED_BUN}");
    if version != PINNED_BUN {
        println!(
            "cargo:warning=Building plugins with Bun {version}, not the pinned Bun {PINNED_BUN}. The bundled plugin digests can differ from src/registry/upgrades.json, and this binary then refuses to start on an installation whose bundled plugins a release build enabled."
        );
    }
}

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
        "src/settings/mcp-starters.json",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }

    note_bun_version();
    let output = std::path::PathBuf::from(env::var_os("OUT_DIR").unwrap());
    assert!(
        Command::new("bun")
            .arg("packages/sdk/release-build.ts")
            .arg(&output)
            .status()
            .expect("Build release sources")
            .success()
    );
    let auth = Command::new("bun")
        .arg("packages/sdk/auth-build.ts")
        .arg(output.join("auth.json"))
        .status()
        .expect("Building plugin authentication metadata requires Bun 1.3");
    assert!(auth.success(), "Plugin metadata build failed");

    // Model-facing tool metadata. tools-build.ts loads every
    // `plugins/<id>/tools.ts`, so adding tools needs no change here. Zod and
    // schema generation stay in Bun and never enter a QuickJS bundle.
    for (file, skills, args) in [
        ("tools.json", "skills.json", None),
        (
            "tool-fixtures.json",
            "skill-fixtures.json",
            Some("--fixtures"),
        ),
    ] {
        let status = Command::new("bun")
            .arg("packages/sdk/tools-build.ts")
            .env("HOOT_SKILL_OUTPUT", output.join(skills))
            .arg(output.join(file))
            .args(args)
            .status()
            .expect("Building the tool manifest requires Bun 1.3");
        assert!(
            status.success(),
            "Tool manifest build failed. Run make bootstrap to install the SDK dependencies"
        );
    }

    // Keep test-only declarations out of production discovery. The SDK
    // tests verify this snapshot against the sample declarations.
    let setup = Command::new("bun")
        .arg("packages/sdk/setup-build.ts")
        .arg(output.join("setup.json"))
        .status()
        .expect("Building the Apps setup manifest requires Bun 1.3");
    assert!(setup.success(), "Apps setup manifest build failed");
    fs::copy(
        "packages/sdk/fixtures/setup/manifest.json",
        output.join("setup-fixtures.json"),
    )
    .expect("copy setup fixtures");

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

    // `$OUT_DIR/bundles.rs` registers every bundle with the generic tool
    // dispatcher. Test-only SDK fixtures in `packages/sdk/fixtures/<dir>` are
    // bundled as `<dir>_fixture` and registered only in test builds.
    let mut registry = String::from("pub(crate) const BUNDLES: &[(&str, &str)] = &[\n");
    let plugins = discover("plugins");
    let guides: String = plugins
        .iter()
        .filter(|id| Path::new("docs").join(format!("{id}.md")).is_file())
        .map(|id| format!("({id:?}, include_str!(concat!(env!(\"OUT_DIR\"), \"/{id}.html\"))),\n"))
        .collect();
    fs::write(output.join("guides.rs"), format!("&[{guides}]")).unwrap();
    for id in &plugins {
        bundle(id, None, &output);
        writeln!(
            registry,
            "    (\"{id}\", include_str!(concat!(env!(\"OUT_DIR\"), \"/{id}.js\"))),"
        )
        .unwrap();
    }
    // Planner registry for the settings host: plugin id → reviewed bundle.
    // A setup entry without a planner here is inactive.
    let planners: String = plugins
        .iter()
        .map(|id| format!("({id:?}, include_str!(concat!(env!(\"OUT_DIR\"), \"/{id}.js\"))),\n"))
        .collect();
    fs::write(output.join("planners.rs"), format!("&[\n{planners}]\n"))
        .expect("write planner registry");
    registry.push_str("];\n#[cfg(test)]\npub(crate) const FIXTURE_BUNDLES: &[(&str, &str)] = &[\n");
    for dir in discover("packages/sdk/fixtures") {
        let id = FIXTURE_IDS
            .iter()
            .find(|(d, _)| *d == dir)
            .map_or_else(|| format!("{dir}_fixture"), |(_, id)| (*id).to_string());
        let entry = format!("packages/sdk/fixtures/{dir}/index.ts");
        bundle(&id, Some(&entry), &output);
        writeln!(
            registry,
            "    (\"{id}\", include_str!(concat!(env!(\"OUT_DIR\"), \"/{id}.js\"))),"
        )
        .unwrap();
    }
    registry.push_str("];\n");
    fs::write(output.join("bundles.rs"), registry).unwrap();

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
