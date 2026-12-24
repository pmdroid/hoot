//! Captured logs for mocked runs. Each run plants secrets
//! in the prompt, the model reply and the tool arguments, and checks that
//! none reaches the log while every outcome stays distinguishable.
use super::*;
use crate::telemetry::capture::Capture;

const PLANTED: &[&str] = &[
    "PLANTED-PROMPT",
    "PLANTED-REPLY",
    "PLANTED-ARG",
    "PLANTED_TOOL",
    "sk-or-planted",
];

/// An issue search question through the real Rig agent and transport,
/// offered the SDK GraphQL fixture as a generic plugin.
async fn ask(replies: Vec<Result<Value, Failure>>) -> (Capture, Result<Answer, Failure>, usize) {
    let _lock = crate::providers::apps::LOG_TEST.lock().await;
    let (log, _guard) = Capture::start();
    let requests = Arc::new(std::sync::Mutex::new(0));
    let seen = requests.clone();
    let input = Input {
        limits: crate::limits::Policy::default().run(),
        deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(90),
        model: "google/flash",
        tools: true,
        question: "Find our checkout issues PLANTED-PROMPT sk-or-planted",
        history: None,
        explicit: None,
    };
    let fixture = catalog(&manifest());
    let scope = scope(fixture.clone(), &workspace());
    let span = crate::diag::agent_span(Some(&scope.1));
    let run = crate::agent::execute(
        input,
        Some(scope),
        Some((
            workspace(),
            prepared(&fixture, &workspace(), &["graphql_fixture_search_issues"]).await,
        )),
        move |_| {
            let mut seen = seen.lock().unwrap();
            let reply = replies[(*seen).min(replies.len() - 1)].clone();
            *seen += 1;
            async move { reply }
        },
        |_| async { Err(Failure::Model) },
    );
    let result = tracing::Instrument::instrument(run, span).await;
    let count = *requests.lock().unwrap();
    log.assert_safe(PLANTED);
    (log, result, count)
}

fn one(log: &Capture, event: &str) -> String {
    let lines = log.lines(event);
    assert_eq!(lines.len(), 1, "{event}: {:?}", log.events());
    lines[0].clone()
}

fn has(line: &str, fields: &[&str]) {
    for field in fields {
        assert!(line.contains(field), "{field} missing in {line}");
    }
}

fn answer(text: &str) -> Value {
    reply(json!({"role":"assistant","content":text}), "stop")
}

#[tokio::test]
async fn issue_search_offered_but_not_called() {
    let (log, result, _) = ask(vec![Ok(answer("No lookup needed PLANTED-REPLY"))]).await;
    assert!(result.is_ok());
    let offered = one(&log, "agent.tools");
    has(
        &offered,
        &["outcome=offered", "graphql_fixture_search_issues"],
    );
    let gates = one(&log, "agent.scope");
    assert!(
        gates.contains("graphql_fixture") && gates.contains("signals"),
        "{gates}"
    );
    has(
        &one(&log, "model.call"),
        &[
            "outcome=ok",
            "model=google/flash",
            "turn=1",
            "tool_calls=0",
            "finish=stop",
        ],
    );
    assert!(log.lines("tool.call").is_empty());
    let run = one(&log, "agent.run");
    has(
        &run,
        &[
            "outcome=answered",
            "reason=model_chose_no_tools",
            "tool_calls=0",
        ],
    );
    // Every agent event carries the queue job's run ID from the span.
    assert!(run.contains("span.run_id="), "{run}");
}

#[tokio::test]
async fn issue_search_rejected_for_invalid_arguments() {
    let call = batch(&[(
        "graphql_fixture_search_issues",
        json!({"query": 42, "after": "PLANTED-ARG"}),
    )]);
    let (log, result, requests) = ask(vec![Ok(call), Ok(text())]).await;
    assert!(result.is_ok());
    assert_eq!(requests, 2);
    has(
        &log.lines("model.call")[0],
        &[
            "outcome=rejected",
            "reason=invalid_arguments",
            "cause=schema",
            "tool=graphql_fixture_search_issues",
            "tool_calls=1",
            "requests_left=200",
            "calls_left=199",
        ],
    );
    assert!(log.lines("tool.call").is_empty());
    has(
        &one(&log, "tool.correction"),
        &["span.run_id=", "outcome=corrected"],
    );
    has(
        &one(&log, "agent.run"),
        &[
            "outcome=answered",
            "invalid_calls=1",
            "corrections=1",
            "tool_calls=0",
        ],
    );
}

#[tokio::test]
async fn a_call_over_the_limit_is_a_call_limit_not_a_model_error() {
    let calls: Vec<_> = (0..201)
        .map(|i| {
            (
                "graphql_fixture_search_issues",
                json!({"query": format!("PLANTED-ARG {i}")}),
            )
        })
        .collect();
    let (log, result, requests) = ask(vec![
        Ok(batch(&calls)),
        Ok(answer("No evidence PLANTED-REPLY")),
    ])
    .await;
    assert!(result.is_ok());
    assert_eq!(requests, 2);
    let attempts = log.lines("model.call");
    assert_eq!(attempts.len(), 2);
    has(
        &attempts[0],
        &[
            "outcome=rejected",
            "reason=tool_budget",
            "finish=tool_calls",
            "tool_calls=201",
            "calls_left=0",
        ],
    );
    has(&attempts[1], &["tools_offered=0", "outcome=ok"]);
    has(
        &one(&log, "agent.budget"),
        &[
            "limit=tool_calls",
            "used=201",
            "max=200",
            "outcome=synthesizing",
            "requests=1",
        ],
    );
    assert!(log.lines("tool.call").is_empty());
    has(&one(&log, "agent.run"), &["requests=2", "invalid_calls=0"]);
}

#[tokio::test]
async fn a_truncated_reply_is_its_finish_reason_not_a_call_limit() {
    let cut = reply(
        json!({"role":"assistant","content":"Half an answer PLANTED-REPLY"}),
        "length",
    );
    let (log, result, requests) = ask(vec![Ok(cut)]).await;
    assert!(result.unwrap().text.contains("incomplete"));
    assert_eq!(requests, 3);
    for line in log.lines("model.call") {
        has(&line, &["reason=truncated_reply", "finish=length"]);
    }
    assert!(log.lines("agent.budget").is_empty());
    has(&one(&log, "model.synthesis"), &["reason=truncated_reply"]);
}

#[tokio::test]
async fn html_refusals_separate_unsupported_tags_from_oversize() {
    for (html, cause) in [
        ("<img>PLANTED-ARG".to_owned(), "cause=unsupported_tag"),
        (
            format!("<div>PLANTED-ARG{}</div>", "x".repeat(16384)),
            "cause=oversize",
        ),
    ] {
        let call = batch(&[("artifact_create_html", json!({ "html": html }))]);
        let (log, _, _) = ask(vec![Ok(call), Ok(text())]).await;
        has(
            &log.lines("model.call")[0],
            &[
                "reason=invalid_arguments",
                cause,
                "tool=artifact_create_html",
            ],
        );
        has(
            &one(&log, "agent.run"),
            &["invalid_calls=1", "tool_calls=0"],
        );
    }
}

#[tokio::test]
async fn unknown_tool_names_from_the_model_are_never_logged() {
    let call = batch(&[("PLANTED_TOOL", json!({}))]);
    let (log, result, _) = ask(vec![Ok(call)]).await;
    assert_eq!(
        result.err(),
        Some(Failure::Stopped(crate::agent::Gap::Arguments))
    );
    let line = one(&log, "model.call");
    has(&line, &["outcome=rejected", "reason=unknown_tool"]);
    assert!(!line.contains("tool="), "{line}");
}

#[tokio::test]
async fn issue_search_called_then_denied_when_the_scope_changes() {
    // The dispatcher rechecks the live channel scope, which the offline pool
    // cannot load, so the call is denied before any provider request.
    let call = batch(&[(
        "graphql_fixture_search_issues",
        json!({"query": "PLANTED-ARG"}),
    )]);
    let (log, result, _) = ask(vec![Ok(call), Ok(text())]).await;
    assert_eq!(result.err(), Some(Failure::Revoked));
    has(
        &one(&log, "model.call"),
        &["outcome=ok", "tool_calls=1", "finish=tool_calls"],
    );
    has(
        &one(&log, "tool.denied"),
        &[
            "tool=graphql_fixture_search_issues",
            "provider=graphql_fixture",
            "reason=scope_changed",
        ],
    );
    has(
        &one(&log, "tool.call"),
        &[
            "tool=graphql_fixture_search_issues",
            "outcome=error",
            "reason=access_revoked",
            "elapsed_ms=",
        ],
    );
    has(
        &one(&log, "agent.run"),
        &["outcome=failed", "reason=access_revoked", "tool_calls=1"],
    );
}

#[tokio::test]
async fn model_failures_are_classified() {
    let (log, result, _) = ask(vec![Err(Failure::Model)]).await;
    assert_eq!(result.err(), Some(Failure::Model));
    has(
        &one(&log, "model.call"),
        &["outcome=error", "reason=model_error", "attempt=1"],
    );
    has(
        &one(&log, "agent.run"),
        &["outcome=failed", "reason=model_error", "rounds=1"],
    );

    // A temporary failure retries, then gives up with the same safe class.
    let temporary = Failure::Temporary(crate::providers::retry::Temporary(Default::default()));
    let (log, result, requests) = ask(vec![Err(temporary)]).await;
    assert!(matches!(result, Err(Failure::Temporary(_))));
    assert_eq!(requests, 3);
    assert_eq!(log.lines("model.call").len(), 3);
    let retries = log.lines("provider.retry");
    assert_eq!(retries.len(), 3, "{:?}", log.events());
    has(&retries[0], &["decision=retry", "provider=openrouter"]);
    has(&retries[2], &["decision=give_up", "limit=attempts"]);
    has(&one(&log, "agent.run"), &["reason=model_temporary"]);
}

/// Stands in for a tracker provider: a successful read with no projects.
struct NoProjects;

impl Tool for NoProjects {
    const NAME: &'static str = "tracker_list_projects";
    type Args = Value;
    type Output = ToolOutput;
    type Error = Failure;
    fn description(&self) -> String {
        "List projects.".into()
    }
    fn parameters(&self) -> Value {
        json!({"type":"object","properties":{"query":{"type":"string"}}})
    }
    async fn call(&self, _: &mut ToolContext, _: Value) -> Result<ToolOutput, Failure> {
        Ok(ToolOutput::text(
            json!({"projects":[],"next_cursor":null}).to_string(),
        ))
    }
}

#[tokio::test]
async fn tracker_projects_called_and_returned_zero_projects() {
    let _lock = crate::providers::apps::LOG_TEST.lock().await;
    let (log, _guard) = Capture::start();
    let replies = [
        batch(&[("tracker_list_projects", json!({"query": "PLANTED-ARG"}))]),
        answer("There are no projects PLANTED-REPLY"),
    ];
    let count = Arc::new(std::sync::Mutex::new(0));
    let failure = Arc::new(OnceLock::new());
    let stats = Arc::<Stats>::default();
    let agent = crate::providers::openrouter::builder(
        "google/flash",
        Arc::new(crate::providers::openrouter::Budget::new(
            crate::limits::Policy::default().run(),
            tokio::time::Instant::now() + std::time::Duration::from_secs(90),
            true,
            stats.clone(),
        )),
        None,
        move |_| {
            let mut n = count.lock().unwrap();
            let reply = replies[*n].clone();
            *n += 1;
            async move { Ok(reply) }
        },
        failure.clone(),
        Arc::new(|_: &str, _: &str| Some(crate::agent::Effect::Read)),
    )
    .unwrap()
    .tool(NoProjects)
    .build();
    let start = std::time::Instant::now();
    let response = agent
        .prompt("List tracker projects PLANTED-PROMPT")
        .add_hook(crate::agent::trace::Trace {
            stats: stats.clone(),
            failure,
            started: Default::default(),
        })
        .max_turns(3)
        .await;
    let result = response
        .map(|r| Answer {
            text: r.output(),
            evidence: None,
            notes: Default::default(),
        })
        .map_err(|_| Failure::Model);
    crate::agent::trace::finish("google/flash", &stats, start, Ok(()), &result);
    assert!(result.is_ok());
    has(
        &one(&log, "tool.call"),
        &[
            "tool=tracker_list_projects",
            "outcome=empty",
            "count=0",
            "empty=true",
        ],
    );
    let calls = log.lines("model.call");
    assert_eq!(calls.len(), 2, "{:?}", log.events());
    has(&calls[0], &["tool_calls=1", "finish=tool_calls"]);
    has(
        &one(&log, "agent.run"),
        &["reason=answered_with_tools", "tool_calls=1", "rounds=2"],
    );
    log.assert_safe(PLANTED);
}
