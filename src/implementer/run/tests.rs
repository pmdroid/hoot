//! The run loop's fixed rules, without a database.
use super::*;

#[test]
fn only_the_sandbox_tools_may_be_dispatched() {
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
fn pinned_model_compacts_old_results_before_billing() {
    let mut limits = crate::limits::Policy::default().run();
    limits.context = 8192;
    limits.model_output = 3000;
    let mut body = json!({"max_tokens":openrouter::PLAN_OUTPUT,"messages":[
        {"role":"system","content":"workspace policy"},
        {"role":"user","content":"inspect the tests"},
        {"role":"assistant","tool_calls":[{"id":"a","function":{"name":EXEC}}]},
        {"role":"tool","tool_call_id":"a","content":"test output ".repeat(5000)}
    ]});
    openrouter::fit_background(&mut body, limits).unwrap();
    assert!(body.to_string().len() < 16384);
    assert_eq!(body["messages"][1]["content"], "inspect the tests");
    assert_eq!(body["messages"][3]["tool_call_id"], "a");
    assert!((1..=3000).contains(&body["max_tokens"].as_u64().unwrap()));
}

#[test]
fn how_each_end_closes_the_job() {
    assert_eq!(End::Stopped.outcome(), None);
    assert_eq!(End::LeaseLost.outcome(), None);
    assert_eq!(End::Deadline.outcome(), Some(Outcome::Expired));
    for end in [
        End::Revoked("model_unavailable"),
        End::ChannelBudget,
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
