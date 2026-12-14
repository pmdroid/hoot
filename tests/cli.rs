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
    for args in [&["serve"][..], &["--unknown"], &["--help", "extra"]] {
        let output = hoot(args);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("hoot --help"));
    }
}
