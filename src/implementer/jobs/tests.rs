//! Offline checks of the admission, binding, steering and settlement rules.
//! `db_tests.rs` covers the same rules against PostgreSQL.
use super::*;

const JOB: Uuid = Uuid::from_u128(1);

fn start() -> Start<'static> {
    Start {
        channel: "C1",
        root: "100.000001",
        actor: "U2",
        origin: "Ev1",
        model: "anthropic/claude-sonnet",
        task: "Fix the flaky test",
        limits: Limits::default(),
        grant: None,
    }
}

fn status(state: State) -> Status {
    Status {
        id: JOB,
        state,
        channel: "C1".into(),
        root: "100.000001".into(),
        actor: "U2".into(),
        model: "anthropic/claude-sonnet".into(),
        note: String::new(),
        progress_ts: None,
        deadline: Utc::now(),
        tool_calls: 0,
        max_tool_calls: 200,
        spend_micros: 0,
        max_spend_micros: 5_000_000,
        attempts: 0,
        pending: 0,
        created_at: Utc::now(),
        finished_at: None,
    }
}

fn control() -> Control<'static> {
    Control {
        job: JOB,
        channel: "C1",
        root: "100.000001",
        actor: "U2",
    }
}

#[test]
fn a_new_turn_in_a_free_thread_is_admitted_within_capacity() {
    assert_eq!(admit(&start(), "UHOOT", None, None, 0, 4), Ok(Admit::New));
    assert_eq!(admit(&start(), "UHOOT", None, None, 3, 4), Ok(Admit::New));
    assert_eq!(
        admit(&start(), "UHOOT", None, None, 4, 4),
        Err(Refusal::QueueFull)
    );
}

#[test]
fn the_same_turn_returns_its_job_even_when_finished_or_the_queue_is_full() {
    for state in [
        State::Queued,
        State::Working,
        State::Succeeded,
        State::Stopped,
    ] {
        let job = status(state);
        assert_eq!(
            admit(&start(), "UHOOT", Some(&job), None, 99, 1),
            Ok(Admit::Duplicate)
        );
    }
}

#[test]
fn a_replayed_turn_never_reveals_a_job_to_another_thread_or_person() {
    let job = status(State::Working);
    let mut other = start();
    other.root = "100.000009";
    assert_eq!(
        admit(&other, "UHOOT", Some(&job), None, 0, 4),
        Err(Refusal::WrongThread)
    );
    let mut other = start();
    other.actor = "U3";
    assert_eq!(
        admit(&other, "UHOOT", Some(&job), None, 0, 4),
        Err(Refusal::NotRequester)
    );
}

#[test]
fn a_busy_thread_returns_its_active_job_even_when_full() {
    let job = status(State::Working);
    assert_eq!(
        admit(&start(), "UHOOT", None, Some(&job), 99, 1),
        Ok(Admit::Busy)
    );
}

#[test]
fn malformed_starts_are_refused() {
    let cases: [fn(&mut Start<'static>); 12] = [
        |s| s.channel = "D1",
        |s| s.channel = "",
        |s| s.root = " ",
        |s| s.actor = "",
        |s| s.actor = "UHOOT",
        |s| s.origin = "",
        |s| s.model = "",
        |s| s.task = "  ",
        |s| s.limits.tool_calls = 0,
        |s| s.limits.spend_micros = -1,
        |s| s.limits.run_time = Duration::ZERO,
        |s| s.limits.run_time = MAX_RUN_TIME + Duration::from_secs(1),
    ];
    for change in cases {
        let mut s = start();
        change(&mut s);
        assert_eq!(validate(&s, "UHOOT"), Err(Refusal::InvalidRequest), "{s:?}");
    }
    let long = "x".repeat(MAX_TASK_BYTES + 1);
    let mut s = start();
    s.task = Box::leak(long.into_boxed_str());
    assert_eq!(validate(&s, "UHOOT"), Err(Refusal::InvalidRequest));
    assert_eq!(validate(&start(), "UHOOT"), Ok(()));
}

#[test]
fn controls_bind_to_the_exact_job_requester_and_thread() {
    let job = status(State::Working);
    assert_eq!(bind(Some(&job), &control(), true), Ok(()));
    assert_eq!(bind(None, &control(), false), Err(Refusal::UnknownJob));
    let mut c = control();
    c.job = Uuid::from_u128(2);
    assert_eq!(bind(Some(&job), &c, false), Err(Refusal::UnknownJob));
    let mut c = control();
    c.root = "100.000009";
    assert_eq!(bind(Some(&job), &c, false), Err(Refusal::WrongThread));
    let mut c = control();
    c.channel = "C9";
    assert_eq!(bind(Some(&job), &c, false), Err(Refusal::WrongThread));
    let mut c = control();
    c.actor = "U3";
    assert_eq!(bind(Some(&job), &c, false), Err(Refusal::NotRequester));
}

#[test]
fn a_finished_job_reports_status_but_takes_no_steer_or_stop() {
    for state in [
        State::Succeeded,
        State::Failed,
        State::Stopped,
        State::Expired,
        State::Interrupted,
    ] {
        let job = status(state);
        assert!(state.is_final());
        assert_eq!(bind(Some(&job), &control(), false), Ok(()));
        assert_eq!(bind(Some(&job), &control(), true), Err(Refusal::Finished));
    }
    for state in [State::Queued, State::Working, State::Blocked] {
        assert!(!state.is_final());
        assert_eq!(bind(Some(&status(state)), &control(), true), Ok(()));
    }
}

#[test]
fn directions_are_trimmed_text_within_the_size_limit() {
    assert_eq!(direction("  use the v2 API  "), Ok("use the v2 API"));
    assert_eq!(direction(""), Err(Refusal::EmptyDirection));
    assert_eq!(direction(" \n\t "), Err(Refusal::EmptyDirection));
    let max = "é".repeat(MAX_DIRECTION_BYTES / 2);
    assert_eq!(direction(&max), Ok(max.as_str()));
    let over = format!("{max}x");
    assert_eq!(direction(&over), Err(Refusal::DirectionTooLong));
}

#[test]
fn late_directions_keep_a_successful_job_going_only_with_budget_left() {
    assert_eq!(settle(Outcome::Succeeded, true, true), Settle::Continue);
    assert_eq!(settle(Outcome::Succeeded, true, false), Settle::Close);
    assert_eq!(settle(Outcome::Succeeded, false, true), Settle::Close);
    assert_eq!(settle(Outcome::Failed, true, true), Settle::Close);
    assert_eq!(settle(Outcome::Expired, true, true), Settle::Close);
}

#[test]
fn states_and_reasons_are_fixed_words() {
    for state in [
        State::Queued,
        State::Working,
        State::Blocked,
        State::Succeeded,
        State::Failed,
        State::Stopped,
        State::Expired,
        State::Interrupted,
    ] {
        assert_eq!(State::try_from(state.as_str().to_string()), Ok(state));
    }
    assert!(State::try_from("running".to_string()).is_err());
    let reasons = [
        Refusal::InvalidRequest,
        Refusal::QueueFull,
        Refusal::UnknownJob,
        Refusal::WrongThread,
        Refusal::NotRequester,
        Refusal::Finished,
        Refusal::EmptyDirection,
        Refusal::DirectionTooLong,
        Refusal::LeaseLost,
        Refusal::DeadlinePassed,
        Refusal::ToolCallLimit,
    ]
    .map(Refusal::reason);
    let unique: std::collections::BTreeSet<_> = reasons.iter().collect();
    assert_eq!(unique.len(), reasons.len());
    assert!(
        reasons
            .iter()
            .all(|r| r.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
    );
}

#[test]
fn a_stop_signal_reaches_only_the_current_lease() {
    let job = Uuid::new_v4();
    let old = subscribe(job, Uuid::new_v4());
    let current_token = Uuid::new_v4();
    let current = subscribe(job, current_token);
    signal(job);
    assert!(*current.borrow());
    // The replaced subscription was dropped from the registry.
    assert!(!*old.borrow());
    signal(Uuid::new_v4());
    SIGNALS.lock().unwrap().remove(&job);
}
