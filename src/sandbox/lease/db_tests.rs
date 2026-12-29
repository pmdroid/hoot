//! VM ownership against PostgreSQL: one writer per thread, operations that
//! never run twice, the conditions that stop a VM, restarts and delivery.
use super::*;
use crate::{
    Event,
    fixtures::{self, FakeSlack},
    queue,
    sandbox::policy::{Change, Editor},
};
use anyhow::Result;
use std::collections::BTreeSet;
use std::sync::{Mutex, atomic::AtomicUsize};

const HOST: &str = "host-1";

/// A supervisor that only remembers which VMs it holds.
#[derive(Default)]
struct Fake {
    held: Mutex<BTreeSet<Uuid>>,
    /// Stop and reap fail, as for a guest that cannot be proven gone.
    unprovable: AtomicBool,
    /// A boot never finishes, and its guest stays behind when it is dropped.
    hangs: AtomicBool,
    /// What every VM uses.
    measured: Mutex<Option<crate::sandbox::stats::Measured>>,
}

impl Fake {
    fn holds(&self, vm: Uuid) -> bool {
        self.held.lock().unwrap().contains(&vm)
    }
}

#[async_trait]
impl Supervisor for Fake {
    type Vm = Uuid;

    fn host(&self) -> &str {
        HOST
    }

    async fn start(&self, spec: &Spec) -> anyhow::Result<Uuid> {
        self.held.lock().unwrap().insert(spec.vm);
        if self.hangs.load(Ordering::Relaxed) {
            std::future::pending::<()>().await;
        }
        Ok(spec.vm)
    }

    async fn stop(&self, vm: Uuid) -> anyhow::Result<()> {
        self.reap(vm).await
    }

    async fn held(&self) -> anyhow::Result<Vec<Uuid>> {
        Ok(self.held.lock().unwrap().iter().copied().collect())
    }

    async fn reap(&self, vm: Uuid) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.unprovable.load(Ordering::Relaxed),
            "guest still there"
        );
        self.held.lock().unwrap().remove(&vm);
        Ok(())
    }

    fn measure(&self, _vm: Uuid) -> Option<crate::sandbox::stats::Measured> {
        *self.measured.lock().unwrap()
    }
}

const TIMING: Timing = Timing {
    tick: Duration::from_millis(20),
    lifetime: Duration::from_secs(60),
};

/// An active workspace and channel C1 at scope 5, sandbox off.
async fn setup(db: sqlx::PgPool) -> Result<App> {
    let app = fixtures::app(db).await;
    sqlx::query("UPDATE workspace SET active=true, channel='C1', scope_revision=5")
        .execute(&app.db)
        .await?;
    sqlx::query(
        "INSERT INTO channel_settings(team_id,generation,channel,name,active,scope_revision,reply_mode)
         VALUES ('T1',1,'C1','one',true,5,'mentions')",
    )
    .execute(&app.db)
    .await?;
    Ok(app)
}

async fn revision(app: &App) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT sandbox_revision FROM channel_settings WHERE team_id='T1' AND channel='C1'",
    )
    .fetch_one(&app.db)
    .await?)
}

/// Turn the sandbox on or off. Returns the new revision.
async fn toggle(app: &App, enabled: bool) -> Result<i64> {
    let editor = Editor {
        actor: "UADMIN",
        admin: true,
    };
    let change = Change {
        enabled,
        revision: revision(app).await?,
    };
    policy::change(&app.db, "T1", 1, "C1", editor, change)
        .await
        .map(|s| s.revision)
        .map_err(|e| anyhow::anyhow!("{e:?}"))
}

/// A run in C1 under scope 5, claimed for reading with a live lease.
async fn claim(app: &App, root: &str) -> Result<Job> {
    let mut job = fixtures::job(root);
    job.scope_revision = 5;
    job.stage = Stage::Read;
    job.answer = None;
    sqlx::query(
        "INSERT INTO queue_threads(team_id,generation,channel,root,scope_revision)
         VALUES ($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
    )
    .bind(&job.team_id)
    .bind(job.generation)
    .bind(&job.channel)
    .bind(&job.root)
    .bind(job.scope_revision)
    .execute(&app.db)
    .await?;
    sqlx::query(
        "INSERT INTO queue_runs(id,team_id,generation,channel,root,scope_revision,actor,ts,text,
            cutoff,model_revision,model,tools,org,project,project_id,environment,stage,token,
            lease_until,admitted)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,1,1,'google/flash',true,'','','','','read',$10,
            clock_timestamp()+interval '30 seconds',true)",
    )
    .bind(job.id)
    .bind(&job.team_id)
    .bind(job.generation)
    .bind(&job.channel)
    .bind(&job.root)
    .bind(job.scope_revision)
    .bind(&job.actor)
    .bind(format!("{root}-{}", job.id.simple()))
    .bind(&job.text)
    .bind(job.token)
    .execute(&app.db)
    .await?;
    Ok(job)
}

async fn open(app: &App, fake: &Arc<Fake>, job: &Job) -> Result<Session<Fake>, Refused> {
    open_with(app, fake, job, TIMING).await
}

async fn open_with(
    app: &App,
    fake: &Arc<Fake>,
    job: &Job,
    timing: Timing,
) -> Result<Session<Fake>, Refused> {
    let offered = revision(app).await.unwrap();
    let binding = Binding::new(job, HOST, Mode::Scratch, None).unwrap();
    Session::open(app, fake.clone(), binding, offered, timing).await
}

async fn vm_state(app: &App, vm: Uuid) -> Result<String> {
    Ok(
        sqlx::query_scalar("SELECT state FROM sandbox_vms WHERE vm_id=$1")
            .bind(vm)
            .fetch_one(&app.db)
            .await?,
    )
}

async fn op_state(app: &App, op: Uuid) -> Result<Option<(String, Option<serde_json::Value>)>> {
    Ok(
        sqlx::query_as("SELECT state, result FROM sandbox_operations WHERE op_id=$1")
            .bind(op)
            .fetch_optional(&app.db)
            .await?,
    )
}

/// An operation that counts its dispatches and returns `value`.
fn counted(
    calls: &Arc<AtomicUsize>,
    value: serde_json::Value,
) -> impl for<'a> FnOnce(&'a Uuid) -> BoxFuture<'a, anyhow::Result<serde_json::Value>> {
    let calls = calls.clone();
    move |_vm| {
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(value)
        })
    }
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_vm_lives_inside_its_lease_and_policy(db: sqlx::PgPool) -> Result<()> {
    let app = setup(db).await?;
    let fake = Arc::new(Fake::default());
    let job = claim(&app, "100.000001").await?;
    // The policy decides first: no VM starts while the sandbox is off.
    assert_eq!(
        open(&app, &fake, &job).await.err(),
        Some(Refused::Denied("sandbox_off"))
    );
    assert!(fake.held.lock().unwrap().is_empty());
    toggle(&app, true).await?;
    // The host must be the supervisor's.
    let elsewhere = Binding::new(&job, "host-2", Mode::Scratch, None).unwrap();
    assert_eq!(
        Session::open(&app, fake.clone(), elsewhere, revision(&app).await?, TIMING)
            .await
            .err(),
        Some(Refused::Invalid(Invalid::Identity))
    );

    let mut session = open(&app, &fake, &job).await.unwrap();
    let vm = session.id();
    assert!(fake.holds(vm));
    assert_eq!(vm_state(&app, vm).await?, "running");
    let (run, host, root, mode): (Uuid, String, String, String) =
        sqlx::query_as("SELECT run_id, host, root, mode FROM sandbox_vms WHERE vm_id=$1")
            .bind(vm)
            .fetch_one(&app.db)
            .await?;
    assert_eq!(
        (run, host.as_str(), root.as_str(), mode.as_str()),
        (job.id, HOST, "100.000001", "scratch")
    );

    let calls = Arc::new(AtomicUsize::new(0));
    let op = Uuid::new_v4();
    let result = serde_json::json!({"exit": 0, "stdout": "4\n"});
    assert_eq!(
        session
            .operate(op, Kind::Exec, counted(&calls, result.clone()))
            .await
            .unwrap(),
        Outcome::Done(result.clone())
    );
    // The same operation ID returns its sealed result and never runs again.
    assert_eq!(
        session
            .operate(
                op,
                Kind::Exec,
                counted(&calls, serde_json::json!({"exit": 1}))
            )
            .await
            .unwrap(),
        Outcome::Sealed(result.clone())
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        op_state(&app, op).await?,
        Some(("sealed".into(), Some(result)))
    );
    // A new operation ID runs again, as a deliberate rerun.
    session
        .operate(
            Uuid::new_v4(),
            Kind::Exec,
            counted(&calls, serde_json::json!({"exit": 0})),
        )
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    session.check().await.unwrap();

    assert!(session.close().await);
    assert!(!fake.holds(vm));
    assert_eq!(vm_state(&app, vm).await?, "stopped");
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn only_one_worker_writes_a_thread(db: sqlx::PgPool) -> Result<()> {
    let app = setup(db).await?;
    toggle(&app, true).await?;
    let fake = Arc::new(Fake::default());
    let first = claim(&app, "200.000001").await?;
    let second = claim(&app, "200.000001").await?;
    let other = claim(&app, "201.000001").await?;
    let (a, b) = tokio::join!(open(&app, &fake, &first), open(&app, &fake, &second));
    let (winner, loser, waiting) = match (a, b) {
        (Ok(s), Err(e)) => (s, e, &second),
        (Err(e), Ok(s)) => (s, e, &first),
        (a, b) => panic!("exactly one writer: {:?} {:?}", a.is_ok(), b.is_ok()),
    };
    assert_eq!(loser, Refused::Busy);
    // Another thread is not affected.
    let other = open(&app, &fake, &other).await.unwrap();

    // A stop the supervisor cannot prove keeps the thread held.
    fake.unprovable.store(true, Ordering::Relaxed);
    let held = winner.id();
    assert!(!winner.close().await);
    assert_eq!(vm_state(&app, held).await?, "stopping");
    assert_eq!(open(&app, &fake, waiting).await.err(), Some(Refused::Busy));
    assert_eq!(
        reconcile(&app, &*fake).await?,
        Reconciled {
            reaped: 0,
            failed: 2
        }
    );
    assert_eq!(open(&app, &fake, waiting).await.err(), Some(Refused::Busy));

    // Once the old guest is proven gone, the replacement starts.
    fake.unprovable.store(false, Ordering::Relaxed);
    assert!(other.close().await);
    assert_eq!(
        reconcile(&app, &*fake).await?,
        Reconciled {
            reaped: 1,
            failed: 0
        }
    );
    assert_eq!(vm_state(&app, held).await?, "stopped");
    let replacement = open(&app, &fake, waiting).await.unwrap();
    assert!(replacement.close().await);
    Ok(())
}

#[derive(Clone, Copy, Debug)]
enum Trigger {
    SlackStop,
    LocalCancel,
    ChannelPause,
    HootPause,
    SandboxOff,
    RevisionChanged,
    LeaseLost,
    Deadline,
}

async fn fire(app: &App, job: &Job, trigger: Trigger) -> Result<()> {
    let sql = match trigger {
        Trigger::SlackStop => {
            "UPDATE queue_runs SET stage='cancelled', token=NULL, lease_until=NULL WHERE id=$1"
        }
        Trigger::LeaseLost => "UPDATE queue_runs SET token=gen_random_uuid() WHERE id=$1",
        Trigger::ChannelPause => {
            "UPDATE channel_settings SET active=false WHERE $1::uuid IS NOT NULL"
        }
        Trigger::HootPause => "UPDATE workspace SET active=false WHERE $1::uuid IS NOT NULL",
        Trigger::LocalCancel => {
            job.paused.store(true, Ordering::Release);
            return Ok(());
        }
        Trigger::SandboxOff => {
            toggle(app, false).await?;
            return Ok(());
        }
        Trigger::RevisionChanged => {
            // A real admin save advances the revision while keeping the
            // sandbox enabled. Two separate saves could let the lease tick
            // see the intermediate off state, covered by SandboxOff above.
            toggle(app, true).await?;
            return Ok(());
        }
        Trigger::Deadline => return Ok(()),
    };
    sqlx::query(sql).bind(job.id).execute(&app.db).await?;
    Ok(())
}

async fn restore(app: &App) -> Result<()> {
    sqlx::query("UPDATE channel_settings SET active=true")
        .execute(&app.db)
        .await?;
    sqlx::query("UPDATE workspace SET active=true")
        .execute(&app.db)
        .await?;
    let on: bool = sqlx::query_scalar("SELECT sandbox FROM channel_settings")
        .fetch_one(&app.db)
        .await?;
    if !on {
        toggle(app, true).await?;
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn running_work_stops_on_stop_pause_revocation_lost_lease_and_deadline(
    db: sqlx::PgPool,
) -> Result<()> {
    let app = setup(db).await?;
    toggle(&app, true).await?;
    let fake = Arc::new(Fake::default());
    let cases = [
        (Trigger::SlackStop, Ended::Denied("lease")),
        (Trigger::LocalCancel, Ended::Cancelled),
        (Trigger::ChannelPause, Ended::Denied("paused")),
        (Trigger::HootPause, Ended::Denied("paused")),
        (Trigger::SandboxOff, Ended::Denied("sandbox_off")),
        (Trigger::RevisionChanged, Ended::Denied("stale_sandbox")),
        (Trigger::LeaseLost, Ended::Denied("lease")),
        (Trigger::Deadline, Ended::Deadline),
    ];
    for (n, (trigger, expected)) in cases.into_iter().enumerate() {
        let job = claim(&app, &format!("{}.000001", 300 + n)).await?;
        let timing = match trigger {
            Trigger::Deadline => Timing {
                lifetime: Duration::from_millis(200),
                ..TIMING
            },
            _ => TIMING,
        };
        let mut session = open_with(&app, &fake, &job, timing).await.unwrap();
        let vm = session.id();
        let op = Uuid::new_v4();
        let (app2, job2) = (app.clone(), job.clone());
        let started = std::time::Instant::now();
        let result = session
            .operate(op, Kind::Exec, move |_vm| {
                Box::pin(async move {
                    fire(&app2, &job2, trigger).await?;
                    std::future::pending().await
                })
            })
            .await;
        assert!(
            matches!(result, Err(OpError::Ended(e)) if e == expected),
            "{trigger:?}: {result:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(5), "{trigger:?}");
        assert!(!fake.holds(vm), "{trigger:?}");
        assert_eq!(vm_state(&app, vm).await?, "stopped", "{trigger:?}");
        assert_eq!(
            op_state(&app, op).await?,
            Some(("interrupted".into(), None))
        );
        // Nothing more runs in a stopped VM.
        let calls = Arc::new(AtomicUsize::new(0));
        assert!(matches!(
            session
                .operate(Uuid::new_v4(), Kind::Edit, counted(&calls, serde_json::json!({})))
                .await,
            Err(OpError::Ended(e)) if e == expected
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(session.close().await, "{trigger:?}");
        restore(&app).await?;
    }
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn output_and_commands_from_a_stale_owner_are_refused(db: sqlx::PgPool) -> Result<()> {
    let app = setup(db).await?;
    toggle(&app, true).await?;
    let fake = Arc::new(Fake::default());

    // The lease moves to another worker while the guest still answers. The
    // late output is never sealed.
    let job = claim(&app, "400.000001").await?;
    let mut session = open(&app, &fake, &job).await.unwrap();
    let vm = session.id();
    let op = Uuid::new_v4();
    let (app2, job2) = (app.clone(), job.clone());
    let result = session
        .operate(op, Kind::Edit, move |_vm| {
            Box::pin(async move {
                fire(&app2, &job2, Trigger::LeaseLost).await?;
                Ok(serde_json::json!({"changed": ["a.txt"]}))
            })
        })
        .await;
    assert!(
        matches!(result, Err(OpError::Ended(Ended::Denied("lease")))),
        "{result:?}"
    );
    assert_eq!(
        op_state(&app, op).await?,
        Some(("interrupted".into(), None))
    );
    assert!(!fake.holds(vm));

    // A delayed command after the lease moved never reaches the guest.
    let job = claim(&app, "401.000001").await?;
    let mut session = open(&app, &fake, &job).await.unwrap();
    fire(&app, &job, Trigger::LeaseLost).await?;
    let calls = Arc::new(AtomicUsize::new(0));
    let op = Uuid::new_v4();
    assert!(matches!(
        session
            .operate(op, Kind::Exec, counted(&calls, serde_json::json!({})))
            .await,
        Err(OpError::Ended(Ended::Denied("lease")))
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(op_state(&app, op).await?, None);
    assert_eq!(vm_state(&app, session.id()).await?, "stopped");
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_database_outage_stops_the_vm_and_the_restart_records_it(db: sqlx::PgPool) -> Result<()> {
    let options = (*db.connect_options()).clone();
    let app = setup(db).await?;
    toggle(&app, true).await?;
    let fake = Arc::new(Fake::default());
    let job = claim(&app, "500.000001").await?;
    let mut session = open(&app, &fake, &job).await.unwrap();
    let vm = session.id();
    let op = Uuid::new_v4();
    let app2 = app.clone();
    let result = session
        .operate(op, Kind::Exec, move |_vm| {
            Box::pin(async move {
                app2.db.close().await;
                std::future::pending().await
            })
        })
        .await;
    assert!(
        matches!(result, Err(OpError::Ended(Ended::Denied("unavailable")))),
        "{result:?}"
    );
    // The guest is stopped even though the stop could not be recorded.
    assert!(!fake.holds(vm));
    assert!(!session.close().await);

    let mut restarted = app.clone();
    restarted.db = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await?;
    assert_eq!(vm_state(&restarted, vm).await?, "running");
    assert_eq!(
        op_state(&restarted, op).await?,
        Some(("dispatched".into(), None))
    );
    assert_eq!(
        reconcile(&restarted, &*fake).await?,
        Reconciled {
            reaped: 1,
            failed: 0
        }
    );
    assert_eq!(vm_state(&restarted, vm).await?, "stopped");
    assert_eq!(
        op_state(&restarted, op).await?,
        Some(("interrupted".into(), None))
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_restart_reaps_orphans_and_never_repeats_an_uncertain_operation(
    db: sqlx::PgPool,
) -> Result<()> {
    let app = setup(db).await?;
    toggle(&app, true).await?;
    let fake = Arc::new(Fake::default());
    let job = claim(&app, "600.000001").await?;
    let mut session = open(&app, &fake, &job).await.unwrap();
    let vm = session.id();
    let op = Uuid::new_v4();
    // The worker dies while a shell command is in flight.
    let _ = tokio::time::timeout(
        Duration::from_millis(100),
        session.operate(op, Kind::Exec, |_vm| Box::pin(std::future::pending())),
    )
    .await;
    std::mem::forget(session);
    // Something the database never recorded, such as a disk from a VM whose
    // row was never written.
    let orphan = Uuid::new_v4();
    fake.held.lock().unwrap().insert(orphan);
    assert_eq!(op_state(&app, op).await?, Some(("dispatched".into(), None)));

    assert_eq!(
        reconcile(&app, &*fake).await?,
        Reconciled {
            reaped: 2,
            failed: 0
        }
    );
    assert!(fake.held.lock().unwrap().is_empty());
    assert_eq!(vm_state(&app, vm).await?, "stopped");
    assert_eq!(
        op_state(&app, op).await?,
        Some(("interrupted".into(), None))
    );

    // The run still holds its lease and opens a fresh VM. The uncertain
    // command is never dispatched again.
    let mut session = open(&app, &fake, &job).await.unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    assert_eq!(
        session
            .operate(op, Kind::Exec, counted(&calls, serde_json::json!({})))
            .await
            .unwrap(),
        Outcome::Interrupted
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(session.close().await);

    // Another run cannot claim the operation ID.
    let other = claim(&app, "601.000001").await?;
    let mut session = open(&app, &fake, &other).await.unwrap();
    assert!(matches!(
        session
            .operate(op, Kind::Exec, counted(&calls, serde_json::json!({})))
            .await,
        Err(OpError::Conflict)
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(session.close().await);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_dropped_session_stops_its_vm(db: sqlx::PgPool) -> Result<()> {
    let app = setup(db).await?;
    toggle(&app, true).await?;
    let fake = Arc::new(Fake::default());
    let job = claim(&app, "700.000001").await?;
    let session = open(&app, &fake, &job).await.unwrap();
    let vm = session.id();
    drop(session);
    for _ in 0..100 {
        if vm_state(&app, vm).await? == "stopped" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(vm_state(&app, vm).await?, "stopped");
    assert!(!fake.holds(vm));
    Ok(())
}

/// A real queue run: admitted, claimed, sandbox used and closed, answer
/// sealed and claimed again by a delivery worker with a new token.
async fn sealed(app: &App, fake: &Arc<Fake>, root: &str) -> Result<(Job, Job)> {
    let event = Event {
        team_id: "T1".into(),
        event_id: format!("E{root}"),
        actor: "U1".into(),
        channel: "C1".into(),
        root: root.into(),
        ts: root.into(),
        text: "Question from U1".into(),
        mention: true,
    };
    assert!(queue::admit(app, &event).await?);
    let read = queue::claim(app).await?.expect("a read");
    assert_eq!(read.stage, Stage::Read);
    let mut session = open(app, fake, &read).await.unwrap();
    session
        .operate(Uuid::new_v4(), Kind::Exec, |_vm| {
            Box::pin(async { Ok(serde_json::json!({"exit": 0, "stdout": "42\n"})) })
        })
        .await
        .unwrap();
    assert!(session.close().await);
    queue::complete(app, &read, "The answer is 42.").await?;
    let send = queue::claim(app).await?.expect("a delivery");
    assert_eq!((send.id, send.stage), (read.id, Stage::Send));
    assert_ne!(send.token, read.token);
    Ok((read, send))
}

async fn stage(app: &App, run: Uuid) -> Result<String> {
    Ok(
        sqlx::query_scalar("SELECT stage FROM queue_runs WHERE id=$1")
            .bind(run)
            .fetch_one(&app.db)
            .await?,
    )
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn delivery_is_rechecked_from_its_own_lease_after_teardown(db: sqlx::PgPool) -> Result<()> {
    let mut app = fixtures::app(db).await;
    let slack = Arc::new(FakeSlack::default());
    app.slack = slack.clone();
    sqlx::query(
        "UPDATE workspace SET active=true, reply_mode='threads', channel='C1',
            model='google/flash', tools=true WHERE team_id='T1'",
    )
    .execute(&app.db)
    .await?;
    fixtures::activate_channel(&app).await;
    toggle(&app, true).await?;
    let fake = Arc::new(Fake::default());

    // Revoked after the VM is gone but before the delayed send: the reply,
    // files and visuals are withheld together.
    let (_, send) = sealed(&app, &fake, "800.000001").await?;
    toggle(&app, false).await?;
    assert!(check_delivery(&app, &send).await.is_err());
    crate::worker::process(&app, &send).await?;
    assert!(slack.sent.lock().unwrap().is_empty());
    assert!(slack.shared.lock().unwrap().is_empty());
    assert!(slack.visuals.lock().unwrap().is_empty());
    assert_eq!(stage(&app, send.id).await?, "cancelled");
    toggle(&app, true).await?;

    // Handed over again after the first delivery lease expired: the new
    // delivery worker needs only its own lease and the saved revisions, and
    // the reply goes out once.
    let (read, first) = sealed(&app, &fake, "801.000001").await?;
    sqlx::query(
        "UPDATE queue_runs SET lease_until=clock_timestamp()-interval '1 second' WHERE id=$1",
    )
    .bind(first.id)
    .execute(&app.db)
    .await?;
    let second = queue::claim(&app).await?.expect("the delivery again");
    assert_eq!(second.id, read.id);
    assert_ne!(second.token, first.token);
    check_delivery(&app, &second).await?;
    crate::worker::process(&app, &second).await?;
    let _ = crate::worker::process(&app, &first).await;
    let sent = slack.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].3.contains("The answer is 42."), "{sent:?}");
    assert_eq!(stage(&app, read.id).await?, "sent");
    assert!(queue::claim(&app).await?.is_none());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn qemu_guests_follow_the_lease_and_a_restart_reaps_them(db: sqlx::PgPool) -> Result<()> {
    use crate::sandbox::testing::{empty, fixture, manager};
    let Some(fixture) = fixture("ok") else {
        return Ok(());
    };
    let app = setup(db).await?;
    toggle(&app, true).await?;
    let (qemu, done) = Qemu::start(&app, manager(&fixture)).await?;
    assert_eq!(done, Reconciled::default());
    let open_qemu = |job: Job| {
        let (app, qemu) = (app.clone(), qemu.clone());
        async move {
            let binding = Binding::new(&job, qemu.host(), Mode::Scratch, None).unwrap();
            Session::open(&app, qemu, binding, revision(&app).await.unwrap(), TIMING).await
        }
    };

    // A guest answers inside its lease and is gone after close.
    let job = claim(&app, "900.000001").await?;
    let mut session = open_qemu(job).await.unwrap();
    let vm = session.id();
    assert!(fixture.base.0.join(vm.simple().to_string()).is_dir());
    let pong = session
        .operate(Uuid::new_v4(), Kind::Poll, |guest| {
            Box::pin(async move {
                guest.client().ping().await?;
                Ok(serde_json::json!({"ready": true}))
            })
        })
        .await
        .unwrap();
    assert_eq!(pong, Outcome::Done(serde_json::json!({"ready": true})));
    assert!(session.close().await);
    assert_eq!(vm_state(&app, vm).await?, "stopped");
    assert!(empty(&fixture.base.0));
    assert!(empty(&fixture.cgroups.0));

    // The worker dies holding a guest. The next start reaps it and frees the
    // thread.
    let job = claim(&app, "901.000001").await?;
    let session = std::mem::ManuallyDrop::new(open_qemu(job.clone()).await.unwrap());
    let vm = session.id();
    assert!(!empty(&fixture.base.0));
    let (qemu, done) = Qemu::start(&app, manager(&fixture)).await?;
    assert_eq!(
        done,
        Reconciled {
            reaped: 1,
            failed: 0
        }
    );
    assert_eq!(vm_state(&app, vm).await?, "stopped");
    assert!(empty(&fixture.base.0));
    assert!(empty(&fixture.cgroups.0));
    let binding = Binding::new(&job, qemu.host(), Mode::Scratch, None).unwrap();
    let again = Session::open(&app, qemu, binding, revision(&app).await?, TIMING)
        .await
        .unwrap();
    assert!(again.close().await);
    // The test's fake cgroups cannot kill, so end the fake QEMU here.
    drop(std::mem::ManuallyDrop::into_inner(session));
    Ok(())
}

/// One command in a leased guest, through the same operations layer the
/// model's tools use. Returns the report as JSON.
async fn run_in(
    session: &mut Session<Qemu>,
    op: Uuid,
    command: &'static str,
) -> Result<Outcome, OpError> {
    use crate::sandbox::ops::{self, ExecArgs, Gate};
    use crate::sandbox::policy::{Action, Decision};

    /// The lease session has already asked the policy.
    struct Checked;
    #[async_trait]
    impl Gate for Checked {
        async fn allow(&self, _action: Action) -> Decision {
            Decision {
                allowed: true,
                reason: "leased",
            }
        }
    }

    session
        .operate(op, Kind::Exec, move |guest| {
            Box::pin(async move {
                let ops = ops::Session::new(crate::sandbox::qualify::Client(guest.client()));
                let id = hoot_sandbox_protocol::OperationId::new(op.simple().to_string())?;
                let args = ExecArgs {
                    command: command.into(),
                    cwd: None,
                    timeout_secs: Some(60),
                };
                let report = ops
                    .exec(
                        &Checked,
                        id,
                        &args,
                        Duration::from_secs(90),
                        std::future::pending::<()>(),
                    )
                    .await;
                Ok(serde_json::to_value(&report)?)
            })
        })
        .await
}

fn stdout(outcome: &Outcome) -> String {
    let (Outcome::Done(report) | Outcome::Sealed(report)) = outcome else {
        panic!("no report: {outcome:?}");
    };
    report["stdout"]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// PAS-4547: a Slack turn from admission to delivery with a real guest
/// daemon behind the fake QEMU. The guest computes the answer from inline
/// data, an operation repeated under the same ID is never run twice, the
/// guest is gone before the answer is sealed, and the reply goes out once
/// from its own delivery lease. A second turn loses the sandbox mid-way and
/// its guest is torn down at once.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn a_scratch_turn_runs_from_queue_to_delivery_in_a_guest(db: sqlx::PgPool) -> Result<()> {
    use crate::sandbox::testing::{empty, fixture, manager};
    let Some(fixture) = fixture("ok") else {
        return Ok(());
    };
    let mut app = fixtures::app(db).await;
    let slack = Arc::new(FakeSlack::default());
    app.slack = slack.clone();
    sqlx::query(
        "UPDATE workspace SET active=true, reply_mode='threads', channel='C1',
            model='google/flash', tools=true WHERE team_id='T1'",
    )
    .execute(&app.db)
    .await?;
    fixtures::activate_channel(&app).await;
    toggle(&app, true).await?;
    let (qemu, _) = Qemu::start(&app, manager(&fixture)).await?;
    let event = |root: &str| Event {
        team_id: "T1".into(),
        event_id: format!("E{root}"),
        actor: "U1".into(),
        channel: "C1".into(),
        root: root.into(),
        ts: root.into(),
        text: "Total these sales: north,3,2.50 south,5,1.25 north,2,2.50".into(),
        mention: true,
    };

    // The turn is admitted and claimed for reading; its guest boots empty.
    assert!(queue::admit(&app, &event("950.000001")).await?);
    let read = queue::claim(&app).await?.expect("a read");
    let binding = Binding::new(&read, qemu.host(), Mode::Scratch, None).unwrap();
    let mut session = Session::open(&app, qemu.clone(), binding, revision(&app).await?, TIMING)
        .await
        .unwrap();
    let vm = session.id();
    let listing = run_in(&mut session, Uuid::new_v4(), "ls -A").await.unwrap();
    assert_eq!(stdout(&listing).trim(), "");

    // The inline data becomes a CSV and Python totals it. Each run appends a
    // line to a log, so a second dispatch would show.
    let compute = Uuid::new_v4();
    let script = "printf 'region,units,price\\nnorth,3,2.50\\nsouth,5,1.25\\nnorth,2,2.50\\n' > sales.csv \
        && echo ran >> runs.log \
        && python3 -B -c \"import csv; print(sum(int(r['units'])*float(r['price']) for r in csv.DictReader(open('sales.csv'))))\"";
    let first = run_in(&mut session, compute, script).await.unwrap();
    assert!(matches!(first, Outcome::Done(_)), "{first:?}");
    assert_eq!(stdout(&first).trim(), "18.75");
    let again = run_in(&mut session, compute, script).await.unwrap();
    assert!(matches!(again, Outcome::Sealed(_)), "{again:?}");
    assert_eq!(stdout(&again).trim(), "18.75");
    let runs = run_in(&mut session, Uuid::new_v4(), "wc -l < runs.log")
        .await
        .unwrap();
    assert_eq!(stdout(&runs).trim(), "1", "the sealed operation ran again");
    assert_eq!(
        op_state(&app, compute).await?.map(|(s, _)| s),
        Some("sealed".into())
    );

    // Closing stops the guest and leaves nothing on the host.
    assert!(session.close().await);
    assert_eq!(vm_state(&app, vm).await?, "stopped");
    assert!(empty(&fixture.base.0));
    assert!(empty(&fixture.cgroups.0));

    // The answer is sealed and delivered once, from the delivery lease.
    queue::complete(&app, &read, "The sales total 18.75.").await?;
    let send = queue::claim(&app).await?.expect("a delivery");
    assert_eq!((send.id, send.stage), (read.id, Stage::Send));
    check_delivery(&app, &send).await?;
    crate::worker::process(&app, &send).await?;
    let sent = slack.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].3.contains("18.75"), "{sent:?}");
    assert_eq!(stage(&app, read.id).await?, "sent");

    // A second turn: the sandbox is turned off while its guest is up. The
    // next operation is refused and the guest is torn down at once.
    assert!(queue::admit(&app, &event("951.000001")).await?);
    let read = queue::claim(&app).await?.expect("a read");
    let binding = Binding::new(&read, qemu.host(), Mode::Scratch, None).unwrap();
    let mut session = Session::open(&app, qemu.clone(), binding, revision(&app).await?, TIMING)
        .await
        .unwrap();
    let vm = session.id();
    assert!(!empty(&fixture.base.0));
    toggle(&app, false).await?;
    let refused = run_in(&mut session, Uuid::new_v4(), "echo late").await;
    assert!(
        matches!(refused, Err(OpError::Ended(Ended::Denied(_)))),
        "{refused:?}"
    );
    assert_eq!(vm_state(&app, vm).await?, "stopped");
    assert!(empty(&fixture.base.0));
    assert!(empty(&fixture.cgroups.0));
    drop(session);
    Ok(())
}

mod preview_test;
mod recycle_test;
mod stats_test;
mod volumes_test;

#[sqlx::test(migrations = "./migrations")]
async fn git_requests_are_served_only_while_github_is_allowed(
    db: sqlx::PgPool,
) -> anyhow::Result<()> {
    use super::super::{outbound::Grant, testing::Dir};
    use hoot_sandbox_protocol::outbound;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::UnixListener,
        time::timeout,
    };

    let app = setup(db).await?;
    let revision = toggle(&app, true).await?;
    sqlx::query("UPDATE channel_settings SET sandbox_outbound=true WHERE channel='C1'")
        .execute(&app.db)
        .await?;
    let job = claim(&app, "500.300002").await?;
    let mut session = open(&app, &Arc::new(Fake::default()), &job).await.unwrap();
    let grant = Grant::new(
        app.clone(),
        session.binding.clone(),
        revision,
        None,
        Arc::new((1 << 20).into()),
        Some(axum::Router::new().fallback(|| async { "mirror" })),
    );
    let dir = Dir::new("git-proxy");
    let socket = dir.0.join("https");
    let listener = UnixListener::bind(&socket)?;
    let mut env = Vec::new();
    let (started, link) = tokio::join!(
        grant.connect(socket, session.deadline, &mut session.tunnels, &mut env),
        async {
            let (io, _) = listener.accept().await?;
            outbound::guest(io).await
        }
    );
    assert!(started);
    assert!(env.iter().any(|(name, _)| name == "GIT_CONFIG_KEY_0"));
    let link = link?;
    let request = || async {
        let mut stream = link.open().await.unwrap();
        stream
            .write_all(b"GET http://git.hoot/a/b.git/info/refs HTTP/1.1\r\nHost: git.hoot\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut reply = Vec::new();
        let _ = stream.read_to_end(&mut reply).await;
        String::from_utf8_lossy(&reply).into_owned()
    };
    let limit = Duration::from_secs(4);
    let first = timeout(limit, request()).await?;
    assert!(first.ends_with("mirror"), "reply: {first:?}");
    sqlx::query("INSERT INTO channel_network_rules(team_id,generation,channel,origin) VALUES ('T1',1,'C1','https://other.test')").execute(&app.db).await?;
    assert_eq!(timeout(limit, request()).await?, "");
    session.close().await;
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL"]
async fn outbound_rechecks_each_destination_before_dns_and_drops_the_link(
    db: sqlx::PgPool,
) -> Result<()> {
    use crate::{
        egress::fake_dns,
        sandbox::{outbound::Grant, testing::Dir},
    };
    use hoot_sandbox_protocol::outbound;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::UnixListener,
        time::timeout,
    };

    let app = setup(db).await?;
    let revision = toggle(&app, true).await?;
    sqlx::query("UPDATE channel_settings SET sandbox_outbound=true WHERE channel='C1'")
        .execute(&app.db)
        .await?;
    let job = claim(&app, "500.300001").await?;
    let mut session = open(&app, &Arc::new(Fake::default()), &job).await.unwrap();
    let grant = Grant::new(
        app.clone(),
        session.binding.clone(),
        revision,
        None,
        Arc::new(1024.into()),
        None,
    );
    let dir = Dir::new("outbound");
    let socket = dir.0.join("https");
    let listener = UnixListener::bind(&socket)?;
    let mut env = Vec::new();
    let (started, link) = tokio::join!(
        grant.connect(socket, session.deadline, &mut session.tunnels, &mut env),
        async {
            let (io, _) = listener.accept().await?;
            outbound::guest(io).await
        }
    );
    assert!(started);
    let link = link?;
    let host = "outbound-fixture.test";
    fake_dns::answer(host, &["127.0.0.1"]);
    let request = || async {
        let mut stream = link.open().await.unwrap();
        stream
            .write_all(b"CONNECT outbound-fixture.test:443 HTTP/1.1\r\n\r\n")
            .await
            .unwrap();
        let mut reply = [0; 12];
        stream.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"HTTP/1.1 403");
    };
    let limit = Duration::from_secs(4);
    timeout(limit, request()).await?;
    assert_eq!(fake_dns::lookups(host), 1);
    sqlx::query("INSERT INTO channel_network_rules(team_id,generation,channel,origin) VALUES ('T1',1,'C1','https://other.test')").execute(&app.db).await?;
    timeout(limit, request()).await?;
    sqlx::query("DELETE FROM channel_network_rules WHERE channel='C1'")
        .execute(&app.db)
        .await?;
    job.paused.store(true, Ordering::Release);
    timeout(limit, request()).await?;
    job.paused.store(false, Ordering::Release);
    sqlx::query(
        "UPDATE queue_runs SET lease_until=clock_timestamp()-interval '1 second' WHERE id=$1",
    )
    .bind(job.id)
    .execute(&app.db)
    .await?;
    timeout(limit, request()).await?;
    assert_eq!(fake_dns::lookups(host), 1);
    session.close().await;
    timeout(limit, link.closed()).await?;
    Ok(())
}
