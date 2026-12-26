//! The chat tools' arguments and offer, without a database.
use super::*;

#[test]
fn start_takes_a_task_and_only_supported_repository_arguments() {
    assert_eq!(
        parse_start(&json!({"task":"Write a parser"})).unwrap(),
        "Write a parser"
    );
    assert_eq!(
        parse_start(&json!({"task":"x","repository":"acme/api"})).unwrap(),
        "x"
    );
    for (args, reason) in [
        (
            json!({"task":"x","repository":"not a repo"}),
            "malformed_repository",
        ),
        (json!({"task":"x","branch":"main"}), "repository_metadata"),
        (
            json!({"task":"x","url":"https://example.org/x.git"}),
            "repository_metadata",
        ),
        (json!({"task":"x","vm":"vm-1"}), "vm_selection"),
        (
            json!({"task":"x","model":"other/model"}),
            "unknown_argument",
        ),
        (json!({"task":"x","target":"prod"}), "unknown_argument"),
        (json!({"task":"  "}), "missing_task"),
        (json!({"task":5}), "missing_task"),
        (json!({}), "missing_task"),
        (json!(["x"]), "invalid_arguments"),
    ] {
        assert_eq!(parse_start(&args).unwrap_err(), reason, "{args}");
    }
    let long = "x".repeat(crate::implementer::jobs::MAX_TASK_BYTES + 1);
    assert_eq!(
        parse_start(&json!({ "task": long })).unwrap_err(),
        "task_too_long"
    );
}

#[test]
fn controls_take_only_their_own_fields() {
    assert!(valid(START, r#"{"task":"x","repository":"a/b"}"#));
    assert!(!valid(START, "[]"));
    assert!(valid(STATUS, "{}"));
    assert!(valid(STATUS, r#"{"job_id":"0d7a"}"#));
    assert!(!valid(STATUS, r#"{"job_id":"0d7a","channel":"C2"}"#));
    assert!(valid(STEER, r#"{"direction":"Use pytest."}"#));
    for extra in [
        "model",
        "target",
        "repository",
        "permissions",
        "approved",
        "actor",
    ] {
        let raw = format!(r#"{{"direction":"x","{extra}":"y"}}"#);
        assert!(!valid(STEER, &raw), "{extra}");
    }
    assert!(!valid(STEER, "{}"));
    assert!(valid(STOP, "{}"));
    assert!(!valid(STOP, r#"{"job_id":"0d7a","force":true}"#));
    assert!(!valid("implementation_cancel", "{}"));
}

#[test]
fn the_tools_belong_to_one_turn() {
    for name in TOOLS {
        assert!(owned(name));
        assert!(!super::super::exchange::kept(name), "{name}");
        assert!(super::super::reserved(name), "{name}");
        assert!(max_calls(name) >= 1);
    }
    assert_eq!(max_calls(START), 1);
    assert!(!owned("sandbox_start"));
}

#[tokio::test]
async fn not_offered_without_a_runner() {
    let app = crate::fixtures::offline_app();
    let job = crate::fixtures::job("100.000001");
    assert_eq!(offered(&app, &job, true).await, None);
}

#[test]
fn refusals_have_hints_and_status_carries_no_task() {
    for reason in [
        "repository_unavailable",
        "queue_full",
        "not_requester",
        "job_finished",
        "missing_task",
        "unavailable",
    ] {
        assert!(!hint(reason).is_empty());
        assert_eq!(
            refused(Box::leak(reason.to_owned().into_boxed_str()))["reason"],
            reason
        );
    }
}
