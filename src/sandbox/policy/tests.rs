//! Offline checks of the sandbox rule. `db_tests.rs` covers the same rule
//! against PostgreSQL, the migration and the audit log.
use super::*;

const RUN: Uuid = Uuid::from_u128(1);
const TOKEN: Uuid = Uuid::from_u128(2);

/// A leased read in C1, sandbox on at revision 3, opened under it.
fn live() -> Live {
    Live {
        team_id: "T1".into(),
        generation: 1,
        channel: "C1".into(),
        root: "100.000001".into(),
        actor: "U2".into(),
        run_scope: 5,
        token: Some(TOKEN),
        stage: "read".into(),
        leased: true,
        workspace_active: Some(true),
        channel_active: Some(true),
        channel_scope: Some(5),
        sandbox: Some(true),
        sandbox_revision: Some(3),
        opened_scope: Some(5),
        opened_sandbox: Some(3),
    }
}

fn request(action: Action) -> Request<'static> {
    Request {
        team_id: "T1",
        generation: 1,
        channel: "C1",
        root: "100.000001",
        actor: "U2",
        run_id: RUN,
        token: TOKEN,
        scope_revision: 5,
        action,
        mode: Mode::Scratch,
        repository: None,
        offered: 3,
    }
}

/// One change to a request.
type Mutate = fn(&mut Request<'static>);

fn reason(live: &Live, request: &Request<'_>) -> &'static str {
    let d = decide("T1", 1, live, request);
    assert_eq!(d.allowed, d.reason == "scratch", "{d:?}");
    d.reason
}

const ACTIONS: [Action; 7] = [
    Action::Open,
    Action::Exec,
    Action::Edit,
    Action::Read,
    Action::Poll,
    Action::Fetch,
    Action::Deliver,
];

#[test]
fn scratch_is_allowed_on_every_action_with_a_live_lease_and_policy() {
    for action in ACTIONS {
        assert_eq!(reason(&live(), &request(action)), "scratch", "{action:?}");
    }
    // Delivery may come from a later send lease, after the VM is gone.
    let send = Live {
        stage: "send".into(),
        ..live()
    };
    assert_eq!(reason(&send, &request(Action::Deliver)), "scratch");
    for action in [
        Action::Open,
        Action::Exec,
        Action::Edit,
        Action::Read,
        Action::Poll,
        Action::Fetch,
    ] {
        assert_eq!(reason(&send, &request(action)), "lease", "{action:?}");
    }
}

#[test]
fn sandbox_is_off_by_default_and_needs_its_own_setting() {
    // A channel row before any change: sandbox false, revision 0. Nothing in
    // the live state describes Quick Checks, Mockups or repository reads, so
    // none of them can turn the sandbox on.
    let fresh = Live {
        sandbox: Some(false),
        sandbox_revision: Some(0),
        opened_scope: None,
        opened_sandbox: None,
        ..live()
    };
    let mut open = request(Action::Open);
    open.offered = 0;
    assert_eq!(reason(&fresh, &open), "sandbox_off");
    // An unknown channel has no setting at all.
    let unknown = Live {
        sandbox: None,
        sandbox_revision: None,
        channel_active: None,
        channel_scope: None,
        ..live()
    };
    assert_eq!(reason(&unknown, &open), "paused");
}

#[test]
fn every_field_of_the_request_must_match_the_live_run() {
    let cases: [(&str, Mutate); 8] = [
        ("stale_scope", |r| r.team_id = "T2"),
        ("stale_scope", |r| r.generation = 2),
        ("stale_scope", |r| r.scope_revision = 4),
        ("audience", |r| r.channel = "C2"),
        ("audience", |r| r.root = "100.000002"),
        ("audience", |r| r.actor = "U3"),
        ("lease", |r| r.token = Uuid::from_u128(9)),
        ("audience", |r| r.actor = ""),
    ];
    for action in ACTIONS {
        for (want, change) in cases {
            let mut r = request(action);
            change(&mut r);
            assert_eq!(reason(&live(), &r), want, "{action:?}");
        }
    }
    // A DM or an empty thread is never a shared channel.
    let dm = Live {
        channel: "D1".into(),
        ..live()
    };
    let mut r = request(Action::Open);
    r.channel = "D1";
    assert_eq!(reason(&dm, &r), "audience");
    // Another installation's run is stale even if it names itself.
    let other = Live {
        team_id: "T2".into(),
        ..live()
    };
    let mut r = request(Action::Exec);
    r.team_id = "T2";
    assert_eq!(reason(&other, &r), "stale_scope");
}

#[test]
fn a_lost_or_expired_lease_denies_before_anything_else() {
    for action in ACTIONS {
        let expired = Live {
            leased: false,
            ..live()
        };
        assert_eq!(reason(&expired, &request(action)), "lease");
        let released = Live {
            token: None,
            ..live()
        };
        assert_eq!(reason(&released, &request(action)), "lease");
        let sent = Live {
            stage: "sent".into(),
            ..live()
        };
        assert_eq!(reason(&sent, &request(action)), "lease");
        // A missing run reads as the default state.
        assert_eq!(reason(&Live::default(), &request(action)), "lease");
    }
}

#[test]
fn pausing_the_channel_or_the_workspace_stops_every_action() {
    for action in ACTIONS {
        let channel = Live {
            channel_active: Some(false),
            ..live()
        };
        assert_eq!(reason(&channel, &request(action)), "paused");
        let workspace = Live {
            workspace_active: Some(false),
            ..live()
        };
        assert_eq!(reason(&workspace, &request(action)), "paused");
    }
}

#[test]
fn a_new_scope_or_sandbox_revision_invalidates_open_runs_and_results() {
    for action in ACTIONS {
        // The channel moved to a new scope after admission.
        let rescoped = Live {
            channel_scope: Some(6),
            ..live()
        };
        assert_eq!(reason(&rescoped, &request(action)), "stale_scope");
        // Turned off.
        let off = Live {
            sandbox: Some(false),
            sandbox_revision: Some(4),
            ..live()
        };
        assert_eq!(reason(&off, &request(action)), "sandbox_off");
        // Turned off and on again: on, but at a newer revision.
        let again = Live {
            sandbox_revision: Some(5),
            ..live()
        };
        assert_eq!(reason(&again, &request(action)), "stale_sandbox");
    }
    // A run offered the sandbox at an older revision cannot open it.
    let mut open = request(Action::Open);
    open.offered = 2;
    assert_eq!(reason(&live(), &open), "stale_sandbox");
    // Open uses the offered revision, never one recorded earlier.
    let recorded_old = Live {
        opened_sandbox: Some(1),
        ..live()
    };
    assert_eq!(reason(&recorded_old, &request(Action::Open)), "scratch");
    // A scope recorded at open that no longer matches denies later actions.
    let opened_elsewhere = Live {
        opened_scope: Some(4),
        ..live()
    };
    assert_eq!(
        reason(&opened_elsewhere, &request(Action::Deliver)),
        "stale_scope"
    );
}

#[test]
fn actions_and_delivery_need_a_recorded_open() {
    let unopened = Live {
        opened_scope: None,
        opened_sandbox: None,
        ..live()
    };
    assert_eq!(reason(&unopened, &request(Action::Open)), "scratch");
    for action in [
        Action::Exec,
        Action::Edit,
        Action::Read,
        Action::Poll,
        Action::Fetch,
        Action::Deliver,
    ] {
        assert_eq!(reason(&unopened, &request(action)), "not_open");
    }
}

#[test]
fn a_repository_is_refused_without_falling_back_to_scratch() {
    let mut r = request(Action::Open);
    r.mode = Mode::Repository;
    assert_eq!(reason(&live(), &r), "repository_unavailable");
    // Even with the sandbox off, the answer is about the repository, so a
    // caller can never read it as permission for scratch.
    let off = Live {
        sandbox: Some(false),
        ..live()
    };
    assert_eq!(reason(&off, &r), "repository_unavailable");
    for action in ACTIONS {
        let mut r = request(action);
        r.mode = Mode::Repository;
        assert!(!decide("T1", 1, &live(), &r).allowed);
    }
}

#[tokio::test]
async fn unavailable_policy_storage_denies() {
    let app = crate::fixtures::offline_app();
    let job = crate::fixtures::job("100.000001");
    assert_eq!(
        open(&app, &job, Mode::Scratch, 1).await,
        Decision::deny("unavailable")
    );
    assert_eq!(
        recheck(&app, &job, Action::Deliver).await,
        Decision::deny("unavailable")
    );
    // The bot itself never gets a sandbox, and that needs no database.
    let mut bot = job.clone();
    bot.actor = app.config.bot_user_id.clone();
    assert_eq!(
        open(&app, &bot, Mode::Scratch, 1).await,
        Decision::deny("audience")
    );
}

#[test]
fn an_implementer_job_opens_only_under_the_revision_it_was_admitted_with() {
    let open = request(Action::Open);
    let allowed = decide_for(Lessee::Implementer, "T1", 1, &live(), &open);
    assert!(allowed.allowed, "{allowed:?}");
    // The job was admitted under revision 2; the live sandbox and the offer
    // say 3. A chat run would record 3; the job's own row still says 2.
    let admitted_earlier = Live {
        opened_sandbox: Some(2),
        ..live()
    };
    assert_eq!(
        decide_for(Lessee::Implementer, "T1", 1, &admitted_earlier, &open).reason,
        "stale_sandbox"
    );
    assert_eq!(
        decide_for(Lessee::Run, "T1", 1, &admitted_earlier, &open).reason,
        "scratch"
    );
    // A repository stays denied for both.
    let repository = Request {
        mode: Mode::Repository,
        ..request(Action::Open)
    };
    for lessee in [Lessee::Run, Lessee::Implementer] {
        assert_eq!(
            decide_for(lessee, "T1", 1, &live(), &repository).reason,
            "repository_unavailable"
        );
    }
}

#[test]
fn a_bound_repository_still_requires_the_same_live_sandbox_grant() {
    let target = crate::sandbox::seed::Target {
        repository: "owner/name".into(),
        provider: "github".into(),
        connection: "shared".into(),
        connection_revision: 2,
        connection_digest: "a".repeat(64),
        policy_revision: 3,
    };
    for action in ACTIONS {
        let req = Request {
            mode: Mode::Repository,
            repository: Some(&target),
            ..request(action)
        };
        for lessee in [Lessee::Run, Lessee::Implementer] {
            assert!(decide_for(lessee, "T1", 1, &live(), &req).allowed);
            let off = Live {
                sandbox: Some(false),
                ..live()
            };
            assert!(!decide_for(lessee, "T1", 1, &off, &req).allowed);
            let stale = Live {
                sandbox_revision: Some(4),
                ..live()
            };
            assert!(!decide_for(lessee, "T1", 1, &stale, &req).allowed);
        }
    }
}
