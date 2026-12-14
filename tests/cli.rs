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
