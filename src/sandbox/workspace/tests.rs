//! `sandbox_open` arguments and the workspace mode on the wire.
use super::*;

#[test]
fn no_repository_argument_is_scratch() {
    for args in [Value::Null, json!({})] {
        assert_eq!(parse(&args), Ok(Workspace::Scratch {}), "{args}");
    }
}

#[test]
fn any_repository_argument_is_refused_and_never_becomes_scratch() {
    let cases = [
        (
            json!({"repository": "pmdroid/hoot"}),
            Refused::RepositoryUnavailable,
        ),
        (
            json!({"repository": "a.b/c-d_e"}),
            Refused::RepositoryUnavailable,
        ),
        // Repository details beside a repository are still a repository.
        (
            json!({"repository": "pmdroid/hoot", "ref": "main"}),
            Refused::RepositoryUnavailable,
        ),
        (json!({"repository": null}), Refused::MalformedRepository),
        (json!({"repository": ""}), Refused::MalformedRepository),
        (json!({"repository": 42}), Refused::MalformedRepository),
        (
            json!({"repository": {"owner": "a", "name": "b"}}),
            Refused::MalformedRepository,
        ),
        (json!({"repository": "hoot"}), Refused::MalformedRepository),
        (json!({"repository": "a/b/c"}), Refused::MalformedRepository),
        (
            json!({"repository": "../etc"}),
            Refused::MalformedRepository,
        ),
        (json!({"repository": "a/.."}), Refused::MalformedRepository),
        (json!({"repository": "a /b"}), Refused::MalformedRepository),
        (
            json!({"repository": "https://github.com/a/b"}),
            Refused::MalformedRepository,
        ),
        (
            json!({"repository": format!("a/{}", "b".repeat(101))}),
            Refused::MalformedRepository,
        ),
        // Repository details without a repository are not quietly dropped.
        (json!({"ref": "main"}), Refused::RepositoryMetadata),
        (json!({"revision": "abc123"}), Refused::RepositoryMetadata),
        (json!({"path": "src"}), Refused::RepositoryMetadata),
        (
            json!({"url": "https://example.com/r.git"}),
            Refused::RepositoryMetadata,
        ),
        (json!({"token": "x"}), Refused::RepositoryMetadata),
        (json!({"language": "python"}), Refused::UnknownArgument),
        (json!("pmdroid/hoot"), Refused::InvalidArguments),
        (json!([]), Refused::InvalidArguments),
    ];
    for (args, refused) in cases {
        assert_eq!(parse(&args), Err(refused), "{args}");
    }
    assert!(Refused::RepositoryMetadata.repository());
    assert!(Refused::MalformedRepository.repository());
    assert!(!Refused::UnknownArgument.repository());
}

#[test]
fn scratch_carries_no_repository_or_revision() {
    let scratch = serde_json::to_value(Workspace::Scratch {}).unwrap();
    assert_eq!(scratch, json!({"mode": "scratch"}));
    assert_eq!(Mode::from(Workspace::Scratch {}), Mode::Scratch);
    for refused in [
        json!({"mode": "scratch", "repository": "a/b"}),
        json!({"mode": "scratch", "revision": "abc"}),
        json!({"mode": "repository", "repository": "a/b"}),
        json!({}),
    ] {
        assert!(
            serde_json::from_value::<Workspace>(refused.clone()).is_err(),
            "{refused}"
        );
    }
}

#[test]
fn tool_results_name_the_mode_and_nothing_of_the_host() {
    let opened = Outcome::Opened(Opened {
        run: Uuid::nil(),
        workspace: Workspace::Scratch {},
        vm: "vm-secret-id".into(),
        disk: Uuid::nil(),
    });
    assert_eq!(
        opened.to_json(),
        json!({"status": "opened", "workspace": {"mode": "scratch"}, "cwd": "/workspace"})
    );
    assert_eq!(
        Outcome::Refused("repository_unavailable").to_json(),
        json!({"status": "refused", "reason": "repository_unavailable"})
    );
    assert_eq!(
        Outcome::Failed.to_json(),
        json!({"status": "failed", "reason": "start_failed"})
    );
}
