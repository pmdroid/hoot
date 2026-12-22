use std::process::{Command, Output};

fn hoot(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hoot"))
        .args(args)
        .output()
        .expect("failed to run hoot")
}

#[test]
fn shows_help_by_default_and_on_request() {
    for args in [&[][..], &["-h"], &["--help"]] {
        let output = hoot(args);
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("Usage: hoot"));
        assert!(output.stderr.is_empty());
    }
}

#[test]
fn reports_package_version() {
    for flag in ["-V", "--version"] {
        let output = hoot(&[flag]);
        assert!(output.status.success());
        assert_eq!(
            output.stdout,
            concat!("hoot ", env!("CARGO_PKG_VERSION"), "\n").as_bytes()
        );
        assert!(output.stderr.is_empty());
    }
}

#[test]
fn rejects_unsupported_arguments() {
    for args in [&["unsupported"][..], &["--unknown"], &["--help", "extra"]] {
        let output = hoot(args);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("hoot --help"));
    }
}

#[test]
fn service_commands_validate_the_environment_before_connecting() {
    for (command, expected) in [
        ("migrate", "MIGRATION_DATABASE_URL"),
        ("rekey", "MIGRATION_DATABASE_URL"),
        ("check", "DATABASE_URL"),
        ("serve", "DATABASE_URL"),
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_hoot"))
            .env_clear()
            .arg(command)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&result.stderr).contains(expected));
    }
}

#[test]
fn invalid_service_configuration_does_not_print_secrets() {
    let result = Command::new(env!("CARGO_BIN_EXE_hoot"))
        .env_clear()
        .env("DATABASE_URL", "postgres://do-not-leak.example.com")
        .env("SLACK_INSTALLATION_GENERATION", "1")
        .env("HOOT_ENCRYPTION_KEY", "do-not-leak")
        .arg("check")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    let err = String::from_utf8(result.stderr).unwrap();
    assert!(err.contains("HOOT_ENCRYPTION_KEY"));
    assert!(!err.contains("do-not-leak"));
}

#[test]
fn rekey_is_listed_and_takes_only_its_own_flag() {
    let help = hoot(&["--help"]);
    let help = String::from_utf8_lossy(&help.stdout);
    assert!(help.contains("rekey") && help.contains("--dry-run"));
    // The flag is accepted: the command gets as far as its configuration.
    for flag in ["--dry-run", "--check"] {
        let result = Command::new(env!("CARGO_BIN_EXE_hoot"))
            .env_clear()
            .args(["rekey", flag])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&result.stderr).contains("MIGRATION_DATABASE_URL"));
    }
    for args in [&["rekey", "--force"][..], &["rekey", "--dry-run", "extra"]] {
        let output = hoot(args);
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains("hoot --help"));
    }
}

#[test]
fn invalid_key_rings_do_not_print_keys() {
    // Standard Base64 of 32 bytes, recognisable if it were echoed.
    let current = "ZG8tbm90LWxlYWstY3VycmVudC1rZXktMDAwMDAwMDA=";
    let older = "ZG8tbm90LWxlYWstcHJldmlvdXMta2V5LTAwMDAwMDA=";
    for (previous, index, expected) in [
        // Not ID:KEY.
        (
            Some(older.to_owned()),
            None,
            "HOOT_ENCRYPTION_PREVIOUS_KEYS",
        ),
        // A key that is not 32 bytes.
        (
            Some("old:ZG8tbm90LWxlYWs=".to_owned()),
            Some(format!("old:{older}")),
            "HOOT_ENCRYPTION_PREVIOUS_KEYS",
        ),
        // The current ID listed again as a previous key.
        (
            Some(format!("key-2:{older}")),
            Some(format!("old:{older}")),
            "HOOT_ENCRYPTION_PREVIOUS_KEYS",
        ),
        // Previous keys without the index key.
        (
            Some(format!("old:{older}")),
            None,
            "HOOT_ENCRYPTION_INDEX_KEY",
        ),
        // An index key that is not ID:KEY.
        (None, Some(older.to_owned()), "HOOT_ENCRYPTION_INDEX_KEY"),
    ] {
        for command in ["rekey", "check"] {
            let mut hoot = Command::new(env!("CARGO_BIN_EXE_hoot"));
            hoot.env_clear()
                .env(
                    if command == "rekey" {
                        "MIGRATION_DATABASE_URL"
                    } else {
                        "DATABASE_URL"
                    },
                    "postgres://do-not-leak.example.com",
                )
                .env("SLACK_INSTALLATION_GENERATION", "1")
                .env("HOOT_ENCRYPTION_KEY", current)
                .env("HOOT_ENCRYPTION_KEY_ID", "key-2")
                .arg(command);
            if let Some(previous) = &previous {
                hoot.env("HOOT_ENCRYPTION_PREVIOUS_KEYS", previous);
            }
            if let Some(index) = &index {
                hoot.env("HOOT_ENCRYPTION_INDEX_KEY", index);
            }
            let result = hoot.output().unwrap();
            assert_eq!(result.status.code(), Some(1), "{command} {expected}");
            let err = String::from_utf8(result.stderr).unwrap();
            assert!(err.contains(expected), "{command}: {err}");
            // Log lines go to stdout, so neither stream may show a key.
            let out = String::from_utf8(result.stdout).unwrap();
            for secret in [current, older, "ZG8tbm90LWxlYWs", "do-not-leak"] {
                assert!(!err.contains(secret), "{command} {expected}");
                assert!(!out.contains(secret), "{command} {expected}");
            }
        }
    }
}
