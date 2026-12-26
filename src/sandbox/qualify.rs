//! Qualification of the offline scratch workflow (PAS-4547).
//!
//! One scenario runs through the manager, the guest daemon's client and the
//! `sandbox_exec` and `sandbox_edit` operations, the way a Slack turn will:
//! inline data becomes a CSV in an empty workspace, Python and JavaScript
//! transform and check it, a test fails, an edit fixes the code, the identical
//! command runs again under a new operation ID and passes, the result file is
//! read back, outside traffic fails, a long command is cancelled and the guest
//! is torn down without leaving anything behind.
//!
//! It runs two ways:
//!
//! - **In every test run**, against the fake QEMU in [`super::testing`]. The
//!   fake serves the real `hoot-guestd`, which runs the commands on this host
//!   in a workspace inside the runtime directory, under the same Landlock
//!   confinement a real QEMU gets. The edit step uses a shell command there,
//!   because the fake has no guest image with the edit helper.
//! - **On a KVM host**, with `HOOT_SANDBOX_QUALIFY=1`, against the real guest
//!   image from `HOOT_SANDBOX_IMAGE`, real KVM and the service's delegated
//!   cgroups. `make test-sandbox-qualify` runs it and prints a report with
//!   boot latency, peak memory, cancellation time and orphan counts. See
//!   docs/sandbox.md.
//!
//! The queue, the lease and Slack delivery around the same kind of turn are
//! checked against PostgreSQL in
//! `lease::db_tests::a_scratch_turn_runs_from_queue_to_delivery_in_a_guest`.
//! A background Implementer job on the same host is qualified in
//! `pilot::implementer::kvm`, which chooses its host with [`on_kvm`] and
//! [`kvm_manager`].
use std::{
    env,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use hoot_sandbox_protocol::{
    CommandSpec, GuestLimits, JobId, OperationId, PORT_NAME, PollResult,
    client::{ClientError, GuestClient},
    edit::{EditChange, EditPatch, Hunk},
};

use super::{
    cgroup::Tree,
    manager::{Config, Guest, Manager, Refusal},
    ops::{self, ExecArgs, ExecReport, ExecState, Gate, GuestRun},
    policy::{Action, Decision},
    readiness, testing,
};

/// Every action is allowed. The policy has its own tests; this suite checks
/// what happens below it.
struct Allow;

#[async_trait]
impl Gate for Allow {
    async fn allow(&self, _action: Action) -> Decision {
        Decision {
            allowed: true,
            reason: "scratch",
        }
    }
}

/// The guest's client, borrowed from the [`Guest`] that owns it.
pub(super) struct Client<'a>(pub(super) &'a GuestClient);

#[async_trait]
impl ops::Guest for Client<'_> {
    fn limits(&self) -> GuestLimits {
        ops::Guest::limits(self.0)
    }
    async fn start(
        &self,
        op: OperationId,
        rerun_of: Option<OperationId>,
        command: CommandSpec,
    ) -> Result<Box<dyn GuestRun>, ClientError> {
        ops::Guest::start(self.0, op, rerun_of, command).await
    }
    async fn cancel(&self, op: OperationId) -> Result<bool, ClientError> {
        ops::Guest::cancel(self.0, op).await
    }
    async fn start_detached(
        &self,
        op: OperationId,
        rerun_of: Option<OperationId>,
        command: CommandSpec,
    ) -> Result<bool, ClientError> {
        ops::Guest::start_detached(self.0, op, rerun_of, command).await
    }
    async fn poll(
        &self,
        op: OperationId,
        stdout_offset: u64,
        stderr_offset: u64,
        max_bytes: u32,
    ) -> Result<PollResult, ClientError> {
        ops::Guest::poll(self.0, op, stdout_offset, stderr_offset, max_bytes).await
    }
}

/// Where the guests come from.
enum Host {
    /// The fake QEMU. Holding the fixture keeps its directories alive.
    Fake(#[allow(dead_code)] Box<testing::Fixture>),
    /// A real KVM host.
    Kvm,
}

impl Host {
    fn kvm(&self) -> bool {
        matches!(self, Self::Kvm)
    }
}

/// Whether this run qualifies a real KVM host (`HOOT_SANDBOX_QUALIFY=1`)
/// rather than the fake QEMU. The Implementer's KVM run
/// (`pilot::implementer::kvm`) chooses its host the same way.
pub(crate) fn on_kvm() -> bool {
    env::var("HOOT_SANDBOX_QUALIFY").as_deref() == Ok("1")
}

/// The KVM host's manager, from the same environment Hoot reads: the pinned
/// image from `HOOT_SANDBOX_IMAGE`, the runtime base and the service's own
/// delegated cgroup tree.
pub(crate) fn kvm_manager() -> Arc<Manager> {
    let get = |name: &str| env::var_os(name);
    let settings = readiness::Settings::from_env(get);
    let report = readiness::check(&settings);
    assert!(
        report.ready(),
        "this host cannot run sandboxes:\n{}",
        report
            .checks
            .iter()
            .map(|check| format!("  {}: {:?} {}", check.name, check.status, check.detail))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let config = Config::from_env(&settings, |name| env::var_os(name)).unwrap();
    let tree = Tree::delegate(Path::new("/sys/fs/cgroup"), Path::new("/proc/self/cgroup")).unwrap();
    Manager::new(config, tree).unwrap()
}

fn host() -> Option<(Host, Arc<Manager>)> {
    if on_kvm() {
        return Some((Host::Kvm, kvm_manager()));
    }
    let mut fixture = testing::fixture("ok")?;
    // The fake runs commands on this host, so its QEMU confinement must let
    // it execute the host's Node.js wherever that is installed.
    if let Some(node) = env::var_os("PATH")
        .iter()
        .flat_map(env::split_paths)
        .map(|dir| dir.join("node"))
        .find(|path| path.is_file())
        .and_then(|path| std::fs::canonicalize(path).ok())
        && let Some(prefix) = node.parent().and_then(Path::parent)
    {
        fixture.config.extra_read_exec.push(prefix.to_owned());
    }
    // Node.js reads OpenSSL's configuration at start.
    if Path::new("/etc/ssl/openssl.cnf").exists() {
        fixture
            .config
            .extra_read_exec
            .push("/etc/ssl/openssl.cnf".into());
    }
    // Four guests at once, like the contention test on a pilot host.
    fixture.config.capacity = super::manager::Capacity::for_vms(4, &fixture.config.limits);
    let manager = testing::manager(&fixture);
    Some((Host::Fake(Box::new(fixture)), manager))
}

fn op(name: &str) -> OperationId {
    OperationId::new(format!("{name}-{}", uuid::Uuid::new_v4().simple())).unwrap()
}

fn exec(command: &str) -> ExecArgs {
    ExecArgs {
        command: command.into(),
        cwd: None,
        timeout_secs: Some(60),
    }
}

fn exited(report: &ExecReport) -> i32 {
    match report.state {
        ExecState::Exited { code } => code,
        ref other => panic!("command did not exit: {other:?} {report:?}"),
    }
}

const BUDGET: Duration = Duration::from_secs(110);

/// Inline data as a requester would paste it in Slack.
const INLINE: &str = "region,units,price\nnorth,3,2.50\nsouth,5,1.25\nnorth,2,2.50\n";

/// What one guest's scenario measured.
#[derive(Debug, Default)]
struct Measured {
    boot: Duration,
    cancel: Duration,
}

/// Compare listening socket inodes without opening the port or contacting
/// any unrelated development server that might already be using it.
pub(super) fn host_listeners(port: u16) -> std::collections::BTreeSet<String> {
    let suffix = format!(":{port:04X}");
    let mut listeners = std::collections::BTreeSet::new();
    for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
        if path.ends_with('6') && !Path::new(path).exists() {
            continue;
        }
        for line in std::fs::read_to_string(path).unwrap().lines().skip(1) {
            let fields: Vec<_> = line.split_whitespace().collect();
            if fields[3] == "0A" && fields[1].ends_with(&suffix) {
                listeners.insert(fields[9].to_owned());
            }
        }
    }
    listeners
}

async fn scenario(host: &Host, guest: &Guest) -> Measured {
    let session = ops::Session::new(Client(guest.client()));
    let gate = Allow;
    let never = std::future::pending::<()>;

    // The workspace is empty: no previous disk, no repository metadata.
    let listing = session
        .exec(
            &gate,
            op("ls"),
            &exec("ls -A -I lost+found"),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(exited(&listing), 0);
    assert_eq!(listing.stdout.text.trim(), "", "the workspace is not empty");

    // The fake runs on the host under Landlock, which denies all TCP.
    // A real VM has its own loopback, with control over root-only serial.
    if host.kvm() {
        let check = exec(&format!(
            r#"test "$(ls /sys/class/net)" = lo || exit 1
test -c /dev/virtio-ports/{PORT_NAME} || exit 1
for p in /dev/virtio-ports/*; do
    test ! -r "$p" && test ! -w "$p" || exit 1
done"#
        ));
        let isolation = session
            .exec(&gate, op("isolation"), &check, BUDGET, never())
            .await;
        assert_eq!(exited(&isolation), 0, "{isolation:?}");
        let before = host_listeners(3000);
        super::shell::check_loopback(&session, 3000, || {
            assert_eq!(host_listeners(3000), before, "server leaked onto host");
        })
        .await;
    }

    // Inline data becomes a CSV, Python totals it, JavaScript checks it.
    let write = session
        .exec(
            &gate,
            op("write"),
            &exec(&format!("cat > sales.csv <<'EOF'\n{INLINE}EOF")),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(exited(&write), 0);
    let python = r#"python3 - <<'EOF'
import csv, json
totals = {}
with open("sales.csv") as f:
    for row in csv.DictReader(f):
        totals[row["region"]] = totals.get(row["region"], 0) + int(row["units"]) * float(row["price"])
with open("totals.csv", "w") as out:
    out.write("region,revenue\n")
    for region in sorted(totals):
        out.write(f"{region},{totals[region]:.2f}\n")
print(json.dumps(totals, sort_keys=True))
EOF"#;
    let totals = session
        .exec(&gate, op("python"), &exec(python), BUDGET, never())
        .await;
    assert_eq!(exited(&totals), 0, "{totals:?}");
    assert_eq!(
        totals.stdout.text.trim(),
        r#"{"north": 12.5, "south": 6.25}"#
    );
    let node = r#"node -e 'const rows = require("fs").readFileSync("totals.csv", "utf8").trim().split("\n").slice(1); console.log(rows.map(r => r.split(",")[1]).reduce((a, b) => a + Number(b), 0))'"#;
    let has_node = session
        .exec(
            &gate,
            op("has-node"),
            &exec("command -v node"),
            BUDGET,
            never(),
        )
        .await;
    // The guest image always has Node.js; a test host might not.
    if host.kvm() || exited(&has_node) == 0 {
        let checked = session
            .exec(&gate, op("node"), &exec(node), BUDGET, never())
            .await;
        assert_eq!(exited(&checked), 0, "{checked:?}");
        assert_eq!(checked.stdout.text.trim(), "18.75");
    } else {
        eprintln!("Node.js is not installed on this test host: its step is skipped");
    }

    // A test fails, an edit fixes the code, the identical command passes.
    let setup = session
        .exec(
            &gate,
            op("fixture"),
            &exec(
                "cat > revenue.py <<'EOF'\ndef revenue(units, price):\n    return units + price\nEOF\n\
                 cat > test_revenue.py <<'EOF'\nimport unittest\nfrom revenue import revenue\n\n\
                 class Revenue(unittest.TestCase):\n    def test_multiplies(self):\n        \
                 self.assertEqual(revenue(3, 2.5), 7.5)\n\nunittest.main()\nEOF",
            ),
            BUDGET,
            never(),
        )
        .await;
    assert_eq!(exited(&setup), 0);
    // -B: an edit that keeps the file size within the same second would
    // otherwise run the stale bytecode.
    let test = exec("python3 -B test_revenue.py");
    let first = op("test");
    let failing = session
        .exec(&gate, first.clone(), &test, BUDGET, never())
        .await;
    assert_ne!(exited(&failing), 0, "the buggy code passed");
    if host.kvm() {
        let patch = EditPatch {
            changes: vec![EditChange::Update {
                path: "revenue.py".into(),
                hunks: vec![Hunk {
                    old: "    return units + price\n".into(),
                    new: "    return units * price\n".into(),
                }],
                move_to: None,
            }],
        };
        let edit = session.edit(&gate, op("edit"), &patch, BUDGET).await;
        assert!(
            matches!(edit.state, ops::EditState::Applied { .. }),
            "{edit:?}"
        );
    } else {
        let fix = session
            .exec(
                &gate,
                op("fix"),
                &exec("sed -i 's/units + price/units * price/' revenue.py"),
                BUDGET,
                never(),
            )
            .await;
        assert_eq!(exited(&fix), 0);
    }
    let passing = session
        .exec(&gate, op("test"), &test, BUDGET, never())
        .await;
    assert_eq!(exited(&passing), 0, "{passing:?}");
    assert_eq!(passing.rerun_of.as_deref(), Some(first.as_str()));
    assert!(!passing.replay);
    // The first operation ID only replays its own, failing, result.
    let replayed = session.exec(&gate, first, &test, BUDGET, never()).await;
    assert!(replayed.replay);
    assert_eq!(exited(&replayed), exited(&failing));

    // The requested file comes back as text.
    let file = session
        .exec(&gate, op("read"), &exec("cat totals.csv"), BUDGET, never())
        .await;
    assert_eq!(
        file.stdout.text,
        "region,revenue\nnorth,12.50\nsouth,6.25\n"
    );

    // Nothing reaches outside: no NIC in a guest, no TCP for a confined QEMU.
    let outside = session
        .exec(
            &gate,
            op("net"),
            &exec("python3 -c \"import socket; socket.create_connection(('192.0.2.1', 443), 3)\""),
            BUDGET,
            never(),
        )
        .await;
    assert_ne!(exited(&outside), 0, "outside traffic got through");

    // A long command stops when the turn is cancelled.
    let begun = Instant::now();
    let cancelled = session
        .exec(
            &gate,
            op("sleep"),
            &exec("sleep 60"),
            BUDGET,
            tokio::time::sleep(Duration::from_secs(1)),
        )
        .await;
    let cancel = begun.elapsed().saturating_sub(Duration::from_secs(1));
    assert_eq!(cancelled.state, ExecState::Cancelled);
    assert!(cancel < Duration::from_secs(10), "cancel took {cancel:?}");

    Measured {
        boot: guest.boot_time(),
        cancel,
    }
}

#[tokio::test]
async fn scratch_workflow_runs_end_to_end_and_leaves_nothing() {
    let Some((host, manager)) = host() else {
        return;
    };
    let guest = manager
        .boot(
            manager.reserve().unwrap(),
            "qualify-1",
            JobId::new("qualify").unwrap(),
        )
        .await
        .unwrap();
    let measured = scenario(&host, &guest).await;
    guest.stop().await.unwrap();
    drop(guest);
    assert!(manager.held().unwrap().is_empty(), "orphans left behind");
    assert_eq!(manager.usage(), Default::default());
    if host.kvm() {
        eprintln!(
            "\nscratch qualification: boot {:?}, cancel {:?}, orphans 0",
            measured.boot, measured.cancel
        );
    }
}

/// Four guests at once, each with its own workspace, then a fifth is
/// refused while all slots are taken.
#[tokio::test]
async fn four_guests_run_side_by_side_without_seeing_each_other() {
    let Some((host, manager)) = host() else {
        return;
    };
    let vms = if host.kvm() {
        env::var("HOOT_SANDBOX_QUALIFY_VMS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(4)
    } else {
        4
    };
    let mut guests = vec![];
    for i in 0..vms {
        let guest = manager
            .boot(
                manager.reserve().unwrap(),
                &format!("qualify-c{i}"),
                JobId::new(format!("qualify-{i}")).unwrap(),
            )
            .await
            .unwrap();
        guests.push(guest);
    }
    if manager.reserve().is_ok() {
        panic!("a guest was admitted past the host's capacity");
    } else {
        assert!(matches!(
            manager.reserve().unwrap_err(),
            Refusal::TooManyGuests { .. } | Refusal::Memory { .. } | Refusal::Storage { .. }
        ));
    }
    let gate = Allow;
    // Each guest writes its own marker and sees no other.
    let results = futures_util::future::join_all(guests.iter().enumerate().map(|(i, guest)| {
        let gate = &gate;
        async move {
            let session = ops::Session::new(Client(guest.client()));
            // In the fake, other guests' workspaces are siblings two levels
            // up; in a VM, nothing outside /workspace holds one.
            let command = exec(&format!(
                "echo {i} > mine && ls -I lost+found && for f in ../../*/workspace/mine; do \
                 [ -e \"$f\" ] && ! [ \"$f\" -ef mine ] && cat \"$f\"; done 2> /dev/null; true"
            ));
            session
                .exec(
                    gate,
                    op("mark"),
                    &command,
                    BUDGET,
                    std::future::pending::<()>(),
                )
                .await
        }
    }))
    .await;
    for report in &results {
        assert_eq!(exited(report), 0, "{report:?}");
        assert_eq!(
            report.stdout.text.trim(),
            "mine",
            "a guest saw another's files"
        );
    }
    let boots: Vec<_> = guests.iter().map(Guest::boot_time).collect();
    let begun = Instant::now();
    for guest in &guests {
        guest.stop().await.unwrap();
    }
    let teardown = begun.elapsed();
    drop(guests);
    assert!(manager.held().unwrap().is_empty(), "orphans left behind");
    assert_eq!(manager.usage(), Default::default());
    if host.kvm() {
        eprintln!(
            "\nscratch contention: {vms} guests, boots {boots:?}, teardown of all {teardown:?}, orphans 0"
        );
    }
}
