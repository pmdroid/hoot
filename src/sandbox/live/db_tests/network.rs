use super::*;
use crate::sandbox::{ops, provision, readiness, tools::Open};
use std::{collections::BTreeSet, path::Path};

const CHECKS: &str = include_str!("network.sh");
const PACKAGE: &str = r#"{"name":"probe","version":"1.0.0","dependencies":{"cookie":"1.1.1"}}"#;

fn lockfile() -> String {
    let package: Value = serde_json::from_str(PACKAGE).unwrap();
    json!({
        "name":"probe", "version":"1.0.0", "lockfileVersion":3,
        "packages":{"":package, "node_modules/cookie":{
            "version":"1.1.1",
            "resolved":"https://registry.npmjs.org/cookie/-/cookie-1.1.1.tgz",
            "integrity":"sha512-ei8Aos7ja0weRpFzJnEA9UHJ/7XQmqglbRwnf2ATjcB9Wq874VKH9kfjjirM6UhU2/E5fFYadylyhFldcqSidQ=="
        }}
    }).to_string()
}

async fn claim(app: &App, root: &str) -> Result<Job> {
    let job = claimed(app, root).await?;
    sqlx::query("UPDATE queue_runs SET lease_until=least(expires_at,clock_timestamp()+interval '10 minutes') WHERE id=$1")
        .bind(job.id).execute(&app.db).await?;
    Ok(job)
}

async fn scratch(
    sandboxes: &Sandboxes,
    gate: &JobPolicy<'_>,
    args: Value,
    offline: bool,
) -> Arc<Open> {
    let job = gate.job;
    let thread = Thread {
        channel: &job.channel,
        root: &job.root,
    };
    let start = sandboxes.start(gate, Key::of(job), thread, &args).await;
    let result = start.to_json();
    assert_eq!(result["offline"], offline, "{result}");
    let StartOutcome::Started { open, .. } = start else {
        panic!("{result}")
    };
    open
}

async fn run(open: &Open, gate: &JobPolicy<'_>, command: &str) {
    let answer = shell(open, gate, gate.job, command, false).await;
    assert_eq!(answer["state"], "completed", "{answer}");
    assert_eq!(answer["exit_code"], 0, "{answer}");
}

fn cached_entries(runtime: &Path) -> Result<BTreeSet<std::ffi::OsString>> {
    let entries = runtime.join(provision::CACHE_DIR).join("entries");
    Ok(std::fs::read_dir(entries)?
        .map(|entry| entry.map(|e| e.file_name()))
        .collect::<std::io::Result<_>>()?)
}

async fn revoke(open: &Open, gate: &JobPolicy<'_>) -> Result<()> {
    let command = r#"python3 -u - <<'PY'
import http.client
tunnel = http.client.HTTPSConnection('127.0.0.1', 18080, timeout=10)
tunnel.set_tunnel('registry.npmjs.org', 443)
tunnel.connect()
print('connected')
try:
    assert tunnel.sock.recv(1) == b''
except ConnectionResetError:
    pass
PY"#;
    let started = shell(open, gate, gate.job, command, true).await;
    assert_eq!(started["state"], "running", "{started}");
    let args = ShellOutputArgs {
        process_id: started["process_id"].as_str().unwrap().into(),
        wait_ms: Some(6000),
        cursor: None,
    };
    let owner = gate.job.id.to_string();
    let output = || {
        open.processes.output(
            &open.session,
            gate,
            &owner,
            &args,
            Duration::from_secs(10),
            std::future::pending(),
        )
    };
    let ready = output().await;
    assert_eq!(ready.state, ShellState::Running, "{ready:?}");
    assert_eq!(ready.stdout.text.trim(), "connected", "{ready:?}");
    sqlx::query("UPDATE channel_settings SET network_block_all=true WHERE channel='C1'")
        .execute(&gate.app.db)
        .await?;
    let done = output().await;
    assert_eq!(
        done.state,
        ShellState::Completed { exit_code: 0 },
        "{done:?}"
    );
    Ok(())
}

async fn offline_repository(app: &App, qemu: Arc<Qemu>, host: &provision::Host) -> Result<()> {
    let job = claim(app, "967.000001").await?;
    let (seeded, provider) = seed::seed_fixture(
        job.id,
        &[
            ("probe/mise.toml", b"[tools]\nnode='26.9.0'\nbun='1.4.4'\n"),
            ("probe/package.json", PACKAGE.as_bytes()),
            ("probe/package-lock.json", lockfile().as_bytes()),
        ],
    )
    .await;
    let mut binding = Binding::new(&job, qemu.host(), Mode::Scratch, None).unwrap();
    binding.mode = Mode::Repository;
    binding.repository = Some(seeded.binding.target.clone());
    let offered = revision(app).await?;
    let request = provision::Request {
        host,
        repository: Some((&seeded, &provider)),
        tools: &[],
    };
    let vm = lease::Session::open_with(
        app,
        qemu,
        binding,
        offered,
        Timing::default(),
        Some(request),
    )
    .await
    .unwrap();
    let inventory = &vm.provisioned.inventory;
    assert!(inventory.missing.is_empty(), "{inventory:?}");
    assert_eq!(inventory.npm.as_ref().unwrap().packages, 1);
    let env = vm.provisioned.disk.as_ref().unwrap().env();
    let limits = vm.vm().unwrap().client().info().limits;
    let held = Arc::new(AsyncMutex::new(Some(vm)));
    let guest = Leased {
        held: held.clone(),
        env,
        limits,
        repository: None,
    };
    seed::guest::send(&guest, &seeded).await?;
    let command = r#"set -eu
test -z "${HTTPS_PROXY:-}"
test "$(node -v)" = v26.9.0
test "$(bun -v)" = 1.4.4
grep -q ' /opt/hoot/runtimes ext4 ro,' /proc/mounts
npm ci --ignore-scripts --offline
test -f node_modules/cookie/package.json"#;
    let op = OperationId::new("offline-install").unwrap();
    let args = ops::ExecArgs {
        command: command.into(),
        cwd: None,
        timeout_secs: Some(30),
    };
    let result = ops::Session::new(guest)
        .exec(
            &JobPolicy {
                app,
                job: &job,
                offered,
            },
            op,
            &args,
            Duration::from_secs(60),
            std::future::pending(),
        )
        .await;
    assert!(held.lock().await.take().unwrap().close().await);
    assert_eq!(
        result.state,
        ops::ExecState::Exited { code: 0 },
        "{result:?}"
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL, KVM and explicit public HTTPS qualification"]
async fn network_isolation_and_offline_provisioning(db: sqlx::PgPool) -> Result<()> {
    if std::env::var("HOOT_SANDBOX_QUALIFY_HTTPS").as_deref() != Ok("1") {
        return Ok(());
    }
    assert!(qualify::on_kvm());
    let app = enabled(db).await?;
    let manager = qualify::kvm_manager();
    let (qemu, _) = Qemu::start(&app, manager.clone()).await?;
    let mut live = Live::new(
        app.clone(),
        qemu.clone(),
        Timing::default(),
        BTreeMap::new(),
    );
    let settings = readiness::Settings::from_env(|key| std::env::var_os(key));
    live.provisioning = provision::Host::from_env(&settings, |key| match key {
        "HOOT_SANDBOX_TOOL_SOURCES" => Some("node,bun".into()),
        "HOOT_SANDBOX_TOOLS_START" => Some("node@26.9.0 bun@1.4.4".into()),
        "HOOT_SANDBOX_NPM_LOCKS" => Some("repository".into()),
        _ => None,
    })?;
    let live = Arc::new(live);
    let sandboxes = Sandboxes::with(live.clone());
    let listeners = qualify::host_listeners(18080);
    for origin in ["https://registry.npmjs.org", "https://nodejs.org"] {
        sqlx::query("INSERT INTO channel_network_rules(team_id,generation,channel,origin) VALUES('T1',1,'C1',$1)").bind(origin).execute(&app.db).await?;
    }

    let job = claim(&app, "965.000001").await?;
    let gate = JobPolicy {
        app: &app,
        job: &job,
        offered: revision(&app).await?,
    };
    let open = scratch(&sandboxes, &gate, json!({"tools":{"bun":"1.4.3"}}), true).await;
    assert_eq!(open.provisioned.missing[0].reason, "not_allowlisted");
    run(&open, &gate, &format!("mode=offline\n{CHECKS}")).await;
    assert_eq!(sandboxes.stop(Key::of(&job)).await, StopOutcome::Stopped);

    sqlx::query("UPDATE channel_settings SET sandbox_outbound=true,sandbox_revision=sandbox_revision+1 WHERE channel='C1'").execute(&app.db).await?;
    let job = claim(&app, "966.000001").await?;
    let gate = JobPolicy {
        app: &app,
        job: &job,
        offered: revision(&app).await?,
    };
    let open = scratch(
        &sandboxes,
        &gate,
        json!({"tools":{"node":"26.9.0","bun":"1.4.4"}}),
        false,
    )
    .await;
    assert_eq!(qualify::host_listeners(18080), listeners);
    assert_eq!(open.runtimes["node"], "26.9.0");
    let runtime = settings.runtime.as_ref().unwrap();
    let before = cached_entries(runtime)?;
    assert_eq!(open.runtimes["bun"], "1.4.4");
    run(
        &open,
        &gate,
        r#"set -eu
mkdir sample
cd sample
echo '{"dependencies":{"react":"19.3.0","react-dom":"19.3.0","drizzle-orm":"0.45.4","@electric-sql/pglite":"0.5.15","@slack/web-api":"7.8.0","express":"4.21.2","typescript":"5.7.2"}}' > package.json
bun install --ignore-scripts --no-progress
test -f node_modules/react/package.json
test -f node_modules/drizzle-orm/package.json
test -f node_modules/@electric-sql/pglite/package.json"#,
    )
    .await;
    run(
        &open,
        &gate,
        r#"set -eu
mkdir second
cp sample/package.json second/
cd second
npm install --cache /tmp/second-npm --ignore-scripts --no-fund --no-audit --fetch-retries=0
test -f node_modules/express/package.json"#,
    )
    .await;
    run(&open, &gate, &format!("mode=online\n{CHECKS}")).await;
    run(
        &open,
        &gate,
        &format!(
            r#"set -eu
echo '{PACKAGE}' > package.json
echo '{}' > package-lock.json
test ! -d /tmp/guest-npm
npm ci --cache /tmp/guest-npm --ignore-scripts --no-fund --no-audit --fetch-retries=0
test -f node_modules/cookie/package.json"#,
            lockfile()
        ),
    )
    .await;
    assert_eq!(cached_entries(runtime)?, before);
    revoke(&open, &gate).await?;
    assert_eq!(sandboxes.stop(Key::of(&job)).await, StopOutcome::Stopped);

    sqlx::query("UPDATE channel_settings SET network_block_all=false,sandbox_outbound=false,sandbox_revision=sandbox_revision+1 WHERE channel='C1'").execute(&app.db).await?;
    offline_repository(&app, qemu, live.provisioning.as_ref().unwrap()).await?;
    assert!(manager.held()?.is_empty());
    assert_eq!(manager.usage(), Default::default());
    eprintln!(
        "KVM verified offline scratch, HTTPS shell, Chromium, npm, active revocation and offline repository install. No VM artifacts remain."
    );
    Ok(())
}
