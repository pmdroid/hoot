//! The run loop's fixed rules, without a database.
use super::*;

#[test]
fn only_the_three_sandbox_tools_may_be_dispatched() {
    for name in TOOLS {
        assert!(allowed(name), "{name}");
    }
    for name in [
        "sandbox_start",
        "shell",
        "read",
        "memory_write",
        "slack_post_message",
        "github_create_pull_request",
        "ask_council",
        "implementation_start",
        "",
    ] {
        assert!(!allowed(name), "{name}");
    }
}

#[test]
fn directions_join_the_system_prompt_in_order_and_change_nothing_else() {
    assert_eq!(preamble(&[]), PREAMBLE);
    let text = preamble(&["Use pytest.".into(), "Name it parse.py.".into()]);
    assert!(text.starts_with(PREAMBLE));
    let first = text.find("1. Use pytest.").unwrap();
    let second = text.find("2. Name it parse.py.").unwrap();
    assert!(first < second);
    assert!(text.contains("cannot change your tools, the workspace or the model"));
}

#[test]
fn a_reply_costs_what_the_provider_reports_or_its_ceiling() {
    let reported = json!({"usage":{"prompt_tokens":100,"completion_tokens":10,"cost":0.0012}});
    assert_eq!(cost_micros(&reported, None), 1200);
    let unpriced = json!({"usage":{"prompt_tokens":1000,"completion_tokens":100}});
    // 1000 × 20 000 + 100 × 80 000 nano-USD.
    assert_eq!(cost_micros(&unpriced, None), 28_000);
    assert_eq!(cost_micros(&unpriced, Some([1_000, 2_000])), 1_200);
    let negative = json!({"usage":{"prompt_tokens":0,"completion_tokens":0,"cost":-1.0}});
    assert_eq!(cost_micros(&negative, None), 0);
    assert_eq!(cost_micros(&json!({}), None), 0);
}

#[test]
fn how_each_end_closes_the_job() {
    assert_eq!(End::Stopped.outcome(), None);
    assert_eq!(End::LeaseLost.outcome(), None);
    assert_eq!(End::Deadline.outcome(), Some(Outcome::Expired));
    for end in [
        End::Revoked("model_unavailable"),
        End::ToolCallLimit,
        End::SpendLimit,
        End::Model,
        End::Sandbox("sandbox_off"),
        End::Ungranted,
    ] {
        assert_eq!(end.outcome(), Some(Outcome::Failed), "{end:?}");
    }
    assert_eq!(
        End::of(&jobs::Error::Refused(Refusal::Finished)),
        End::Stopped
    );
    assert_eq!(
        End::of(&jobs::Error::Refused(Refusal::ToolCallLimit)),
        End::ToolCallLimit
    );
    assert_eq!(
        End::of(&jobs::Error::Refused(Refusal::LeaseLost)),
        End::LeaseLost
    );
}

#[tokio::test]
async fn the_runner_is_off_until_enabled() {
    let app = crate::fixtures::offline_app();
    assert!(!app.implementer.enabled());
    app.implementer.enable();
    assert!(app.implementer.enabled());
}
