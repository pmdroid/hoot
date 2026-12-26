//! Offline checks of who may own a VM. `db_tests.rs` covers the lease, the
//! thread, operations, restarts and delivery against PostgreSQL.
use super::*;
use crate::fixtures;

fn read() -> Job {
    let mut job = fixtures::job("100.000001");
    job.stage = Stage::Read;
    job.answer = None;
    job
}

#[test]
fn a_claimed_attended_read_owns_a_scratch_vm() {
    let job = read();
    let binding = Binding::new(&job, "host-1", Mode::Scratch, None).unwrap();
    assert_eq!(binding.run_id, job.id);
    assert_eq!(binding.token, job.token);
    assert_eq!(binding.host, "host-1");
    assert_eq!(
        (binding.channel.as_str(), binding.root.as_str()),
        ("C1", "100.000001")
    );
    assert_eq!(binding.mode, Mode::Scratch);
}

#[test]
fn invalid_mode_and_identity_combinations_are_refused() {
    let job = read();
    let refused = |job: &Job, host: &str, mode, repository| {
        Binding::new(job, host, mode, repository).unwrap_err()
    };
    assert_eq!(
        refused(&job, "h", Mode::Repository, Some("acme/api")),
        Invalid::Repository
    );
    assert_eq!(
        refused(&job, "h", Mode::Repository, None),
        Invalid::Repository
    );
    // Any repository field on scratch is refused, never ignored.
    for repository in ["acme/api", ""] {
        assert_eq!(
            refused(&job, "h", Mode::Scratch, Some(repository)),
            Invalid::RepositoryOnScratch
        );
    }

    let mut send = read();
    send.stage = Stage::Send;
    assert_eq!(refused(&send, "h", Mode::Scratch, None), Invalid::Stage);

    let mut scheduled = read();
    scheduled.scheduled = true;
    assert_eq!(
        refused(&scheduled, "h", Mode::Scratch, None),
        Invalid::Unattended
    );
    let mut watch = read();
    watch.watch_parent = Some(Uuid::new_v4());
    assert_eq!(
        refused(&watch, "h", Mode::Scratch, None),
        Invalid::Unattended
    );

    for host in ["", "two words", "../up", &"h".repeat(65)] {
        assert_eq!(refused(&job, host, Mode::Scratch, None), Invalid::Identity);
    }
    for (channel, root, actor) in [("D1", "1.0", "U2"), ("C1", "", "U2"), ("C1", "1.0", "")] {
        let mut odd = read();
        (odd.channel, odd.root, odd.actor) = (channel.into(), root.into(), actor.into());
        assert_eq!(refused(&odd, "h", Mode::Scratch, None), Invalid::Identity);
    }
}

#[test]
fn the_host_name_is_stable_and_clean() {
    let host = this_host();
    assert!(valid_host(&host), "{host}");
    assert_eq!(host, this_host());
}

#[test]
fn only_a_sealed_result_of_the_same_run_is_returned_again() {
    let run = Uuid::from_u128(1);
    let value = serde_json::json!({"exit": 0});
    assert!(matches!(
        recorded(run, (run, "sealed".into(), Some(value.clone()))),
        Recorded::Sealed(v) if v == value
    ));
    for state in ["dispatched", "interrupted"] {
        assert!(matches!(
            recorded(run, (run, state.into(), None)),
            Recorded::Interrupted
        ));
    }
    assert!(matches!(
        recorded(run, (Uuid::from_u128(2), "sealed".into(), Some(value))),
        Recorded::Foreign
    ));
}

#[tokio::test]
async fn a_host_without_sandbox_settings_starts_without_sandboxes() {
    if std::env::var_os("HOOT_SANDBOX_RUNTIME").is_some() {
        return;
    }
    assert!(prepare(&fixtures::offline_app()).await.is_none());
}

fn implementer() -> JobLease {
    JobLease {
        origin: None,
        job: uuid::Uuid::from_u128(1),
        token: uuid::Uuid::from_u128(2),
        team_id: "T1".into(),
        generation: 1,
        channel: "C1".into(),
        root: "100.000001".into(),
        actor: "U2".into(),
        scope_revision: 3,
        sandbox_revision: 5,
        deadline: chrono::Utc::now() + chrono::Duration::minutes(10),
        stopped: Arc::default(),
    }
}

#[test]
fn an_implementer_job_owns_a_scratch_vm_under_its_own_lease() {
    let job = implementer();
    let binding = Binding::implementer(&job, "host-1", Mode::Scratch, None).unwrap();
    assert_eq!((binding.run_id, binding.token), (job.job, job.token));
    assert_eq!(binding.lessee, Lessee::Implementer);
    assert_eq!(binding.actor, "U2");
    assert_eq!(binding.scope_revision, 3);
    // The job's stop flag is the binding's local stop.
    job.stopped.store(true, Ordering::Release);
    assert!(binding.cancelled.load(Ordering::Acquire));
    // A chat run's binding names the queue lease.
    assert_eq!(
        Binding::new(&read(), "host-1", Mode::Scratch, None)
            .unwrap()
            .lessee,
        Lessee::Run
    );
}

#[test]
fn an_implementer_job_cannot_self_authorize_a_repository_or_a_malformed_thread() {
    let job = implementer();
    let refused = |job: &JobLease, host: &str, mode, repository| {
        Binding::implementer(job, host, mode, repository).unwrap_err()
    };
    assert_eq!(
        refused(&job, "h", Mode::Repository, Some("acme/api")),
        Invalid::Repository
    );
    assert_eq!(
        refused(&job, "h", Mode::Repository, None),
        Invalid::Repository
    );
    assert_eq!(
        refused(&job, "h", Mode::Scratch, Some("acme/api")),
        Invalid::RepositoryOnScratch
    );
    assert_eq!(refused(&job, "", Mode::Scratch, None), Invalid::Identity);
    for broken in [
        JobLease {
            channel: "D1".into(),
            ..implementer()
        },
        JobLease {
            root: String::new(),
            ..implementer()
        },
        JobLease {
            actor: String::new(),
            ..implementer()
        },
    ] {
        assert_eq!(
            refused(&broken, "h", Mode::Scratch, None),
            Invalid::Identity
        );
    }
}

/// Two hours for real work: a background job must not run out of time before
/// its VM does.
#[test]
fn a_vm_and_a_background_job_have_two_hours() {
    let two_hours = Duration::from_secs(2 * 60 * 60);
    assert_eq!(Timing::default().lifetime, two_hours);
    assert_eq!(
        crate::implementer::jobs::Limits::default().run_time,
        two_hours
    );
}
