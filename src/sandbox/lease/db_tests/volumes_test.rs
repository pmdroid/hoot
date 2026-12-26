use super::*;
use crate::sandbox::{
    qemu::Runtime,
    testing::Dir,
    volumes::{self, Request, Store},
};

fn store(app: &App, dir: &Dir) -> Store {
    Store {
        base: dir.0.clone(),
        qemu_img: "qemu-img".into(),
        image: "image-a".into(),
        size: 4 << 20,
        budget: 4 << 20,
        host: HOST.into(),
        db: app.db.clone(),
    }
}

async fn start(app: &App, root: &str, actor: &str, text: &str) -> Result<(Job, Uuid)> {
    let mut job = claim(app, root).await?;
    job.actor = actor.into();
    job.text = text.into();
    job.mention = true;
    sqlx::query("UPDATE queue_runs SET mention=true,actor=$2,text=$3 WHERE id=$1")
        .bind(job.id)
        .bind(actor)
        .bind(text)
        .execute(&app.db)
        .await?;
    assert!(
        policy::open(app, &job, Mode::Scratch, revision(app).await?)
            .await
            .allowed
    );
    let id = Uuid::new_v4();
    let binding = Binding::new(&job, HOST, Mode::Scratch, None).unwrap();
    assert!(super::super::claim(app, &binding, id).await?);
    Ok((job, id))
}

async fn booted(app: &App, vm: Uuid) -> Result<()> {
    sqlx::query("UPDATE sandbox_vms SET state='running' WHERE vm_id=$1")
        .bind(vm)
        .execute(&app.db)
        .await?;
    assert!(volumes::ready(&app.db, vm).await);
    Ok(())
}

#[test]
fn only_explicit_attended_requests_share_scratch() {
    let mut job = fixtures::job("100.100");
    for input in [
        "resume",
        "quoted [share workspace]",
        "[resume workspace]suffix",
        "[reset workspace] example",
    ] {
        job.text = input.into();
        assert_eq!(volumes::request(&job), None);
    }
    job.text = "[share workspace] build it".into();
    assert_eq!(volumes::request(&job), Some(Request::Create));
    job.mention = false;
    assert_eq!(volumes::request(&job), None);
    job.mention = true;
    job.scheduled = true;
    assert_eq!(volumes::request(&job), None);
    assert!(matches!(
        Binding::new(&job, HOST, Mode::Repository, Some("org/repo")),
        Err(Invalid::Repository)
    ));
    assert!(matches!(
        Binding::new(&job, HOST, Mode::Scratch, Some("org/repo")),
        Err(Invalid::RepositoryOnScratch)
    ));
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL and qemu-utils"]
async fn cold_reopen_preserves_only_the_authorized_disk(db: sqlx::PgPool) -> Result<()> {
    let app = setup(db).await?;
    toggle(&app, true).await?;
    let dir = Dir::new("saved");
    let mut store = store(&app, &dir);
    let (job, vm) = start(&app, "401.000001", "U1", "[share workspace] build").await?;
    let path = store.attach(vm, Request::Create).await?;
    let first = Runtime::with_disk(&dir.0, "first", 0, Some(&path))?;
    std::fs::write(first.console(), b"private")?;
    let io = |path: std::path::PathBuf, cmd: &str| -> Result<()> {
        let output = std::process::Command::new("qemu-io")
            .args(["-f", "qcow2", "-c", cmd])
            .arg(path)
            .output()?;
        anyhow::ensure!(output.status.success(), "{output:?}");
        Ok(())
    };
    io(first.workspace(), "write -P 0x65 0 512")?;
    booted(&app, vm).await?;
    assert!(
        volumes::notice(&app.db, &job, String::new())
            .await?
            .contains("shared")
    );
    let (other, wrong) = start(&app, "402.000001", "U1", "[resume workspace]").await?;
    assert!(store.attach(wrong, Request::Resume).await.is_err());
    assert_ne!(job.root, other.root);
    first.remove()?;
    mark_stopped(&app, vm).await?;
    let (_, next) = start(&app, &job.root, "U2", "[resume workspace] continue").await?;
    store.image = "image-b".into();
    assert!(store.attach(next, Request::Resume).await.is_err());
    store.image = "image-a".into();
    store.host = "lost-host".into();
    assert!(store.attach(next, Request::Resume).await.is_err());
    store.host = HOST.into();
    let resumed = store.attach(next, Request::Resume).await?;
    assert_eq!(resumed, path);
    let second = Runtime::with_disk(&dir.0, "second", 0, Some(&resumed))?;
    assert!(!second.console().exists());
    io(second.workspace(), "read -P 0x65 0 512")?;
    booted(&app, next).await?;
    assert!(volumes::current(&app.db, next, true).await);
    assert!(volumes::deliverable(&app.db, job.id).await?);
    sqlx::query("UPDATE queue_threads SET history_version=gen_random_uuid() WHERE root=$1")
        .bind(&job.root)
        .execute(&app.db)
        .await?;
    assert!(!volumes::current(&app.db, next, false).await);
    assert!(!volumes::deliverable(&app.db, job.id).await?);
    assert_eq!(store.sweep().await?.pending_bytes, store.size);
    assert!(path.exists());
    second.remove()?;
    mark_stopped(&app, next).await?;
    assert_eq!(store.sweep().await?.reserved_bytes, 0);
    assert!(!path.exists());
    assert_eq!(store.sweep().await?.allocated_bytes, 0);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL and qemu-utils"]
async fn idle_shutdown_expiry_capacity_and_reset_are_fenced(db: sqlx::PgPool) -> Result<()> {
    let app = setup(db).await?;
    toggle(&app, true).await?;
    let dir = Dir::new("reap");
    let store = store(&app, &dir);
    let (_, a) = start(&app, "405.000001", "U1", "[share workspace]").await?;
    let first = store.attach(a, Request::Create).await?;
    booted(&app, a).await?;
    let (_, b) = start(&app, "406.000001", "U1", "[share workspace]").await?;
    assert!(store.attach(b, Request::Create).await.is_err());
    assert!(first.exists());
    sqlx::query(
        "UPDATE sandbox_volumes SET last_activity=clock_timestamp()-interval '181 seconds'",
    )
    .execute(&app.db)
    .await?;
    assert!(!volumes::current(&app.db, a, true).await);
    mark_stopped(&app, a).await?;
    assert_eq!(store.sweep().await?.reserved_bytes, store.size);
    let second = store.attach(b, Request::Create).await?;
    assert!(!first.exists());
    booted(&app, b).await?;
    sqlx::query("UPDATE sandbox_volumes SET created_at=clock_timestamp()-interval '25 hours'")
        .execute(&app.db)
        .await?;
    assert!(!volumes::current(&app.db, b, true).await);
    assert_eq!(store.sweep().await?.pending_bytes, store.size);
    assert!(second.exists());
    mark_stopped(&app, b).await?;
    // Simulate a crash between unlink and removing the row.
    std::fs::remove_file(second)?;
    assert_eq!(store.sweep().await?.reserved_bytes, 0);
    let (_, c) = start(&app, "407.000001", "U1", "[share workspace]").await?;
    let third = store.attach(c, Request::Create).await?;
    booted(&app, c).await?;
    mark_stopped(&app, c).await?;
    let (reset, d) = start(&app, "407.000001", "U1", "[reset workspace]").await?;
    assert!(volumes::reset(&app, &reset).await?.contains("revoked"));
    assert!(store.attach(d, Request::Resume).await.is_err());
    store.sweep().await?;
    assert!(!third.exists());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL and qemu-utils"]
async fn failed_creation_and_deletion_retry_without_disturbing_scratch(
    db: sqlx::PgPool,
) -> Result<()> {
    let app = setup(db).await?;
    toggle(&app, true).await?;
    let dir = Dir::new("recover");
    let store = store(&app, &dir);
    let (_, vm) = start(&app, "408.000001", "U1", "[share workspace]").await?;
    let path = store.attach(vm, Request::Create).await?;
    // A restart must prove the old writer gone before removing an incomplete boot.
    assert_eq!(store.sweep().await?.reserved_bytes, store.size);
    let fake = Arc::new(Fake::default());
    reconcile(&app, &*fake).await?;
    // Simulate an unlink failure. Never recursively remove unrecognized files.
    std::fs::remove_file(&path)?;
    std::fs::create_dir(&path)?;
    assert_eq!(store.sweep().await?.pending_bytes, store.size);
    let scratch = claim(&app, "408.000001").await?;
    assert!(open(&app, &fake, &scratch).await.unwrap().close().await);
    std::fs::remove_dir(&path)?;
    assert_eq!(store.sweep().await?.reserved_bytes, 0);

    let (_, vm) = start(&app, "409.000001", "U1", "[share workspace]").await?;
    let path = store.attach(vm, Request::Create).await?;
    booted(&app, vm).await?;
    toggle(&app, false).await?;
    toggle(&app, true).await?;
    assert!(!volumes::current(&app.db, vm, true).await);
    assert_eq!(store.sweep().await?.pending_bytes, store.size);
    mark_stopped(&app, vm).await?;
    store.sweep().await?;
    assert!(!path.exists());
    Ok(())
}

/// Exercise the real session and manager. The fake serves the guest daemon
/// without mounting disks, so check the file contents only on a KVM host.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL and qemu-utils"]
async fn shared_sessions_boot_fresh_guests_and_release_the_writer(db: sqlx::PgPool) -> Result<()> {
    use crate::sandbox::{manager, qualify, readiness, testing};
    let app = setup(db).await?;
    let offered = toggle(&app, true).await?;
    let fixture;
    let (manager, mut store) = if qualify::on_kvm() {
        let settings = readiness::Settings::from_env(|key| std::env::var_os(key));
        let config = manager::Config::from_env(&settings, |key| std::env::var_os(key)).unwrap();
        let size = config.limits.workspace_bytes as i64;
        (
            qualify::kvm_manager(),
            Store {
                base: config.runtime,
                qemu_img: settings.qemu_img,
                image: settings.image_sha256.unwrap(),
                size,
                budget: size,
                host: this_host(),
                db: app.db.clone(),
            },
        )
    } else {
        let Some(fake) = testing::fixture("ok") else {
            return Ok(());
        };
        fixture = fake;
        (testing::manager(&fixture), store(&app, &fixture.base))
    };
    store.host = this_host();
    let (qemu, _) = Qemu::with_store(&app, manager, Some(store)).await?;
    let mut previous = None;
    for (prefix, command, expected) in [
        (
            "[share workspace]",
            "echo retained > marker && echo created",
            "created",
        ),
        (
            "[resume workspace]",
            if qualify::on_kvm() {
                "cat marker"
            } else {
                "echo attached"
            },
            if qualify::on_kvm() {
                "retained"
            } else {
                "attached"
            },
        ),
    ] {
        let mut job = claim(&app, "410.000001").await?;
        job.text = prefix.into();
        sqlx::query("UPDATE queue_runs SET mention=true,text=$2 WHERE id=$1")
            .bind(job.id)
            .bind(prefix)
            .execute(&app.db)
            .await?;
        let mut binding = Binding::new(&job, qemu.host(), Mode::Scratch, None).unwrap();
        binding.volume = volumes::request(&job);
        let mut session = Session::open(&app, qemu.clone(), binding, offered, TIMING)
            .await
            .unwrap();
        let id = session.id();
        let disk: Uuid = sqlx::query_scalar("SELECT volume_id FROM sandbox_vms WHERE vm_id=$1")
            .bind(id)
            .fetch_one(&app.db)
            .await?;
        if let Some((old, volume)) = previous {
            assert_ne!(id, old);
            assert_eq!(disk, volume);
        }
        previous = Some((id, disk));
        assert_eq!(
            stdout(&run_in(&mut session, Uuid::new_v4(), command).await.unwrap()).trim(),
            expected
        );
        assert!(session.close().await);
        assert_eq!(vm_state(&app, id).await?, "stopped");
    }
    toggle(&app, false).await?;
    assert_eq!(
        qemu.store.as_ref().unwrap().sweep().await?.reserved_bytes,
        0
    );
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL and qemu-utils"]
async fn automatic_resume_is_bound_to_requester_and_thread(db: sqlx::PgPool) -> Result<()> {
    let app = setup(db).await?;
    toggle(&app, true).await?;
    let dir = Dir::new("owned");
    let store = store(&app, &dir);
    let (first, vm) = start(&app, "501.000001", "U1", "build it").await?;
    assert_eq!(
        volumes::automatic(&app, &first, HOST).await?,
        Some(Request::OwnedCreate)
    );
    let path = store.attach(vm, Request::OwnedCreate).await?;
    booted(&app, vm).await?;
    mark_stopped(&app, vm).await?;
    let status = volumes::status(&app, &first).await.unwrap();
    assert_eq!(status["resumed"], false);
    assert!(
        status["resume"]
            .as_str()
            .unwrap()
            .contains("sandbox_resume")
    );
    assert_eq!(status["shared_in_thread"], false);
    let (other, wrong) = start(&app, &first.root, "U2", "continue").await?;
    assert_eq!(
        volumes::automatic(&app, &other, HOST).await?,
        Some(Request::OwnedCreate)
    );
    assert!(store.attach(wrong, Request::OwnedResume).await.is_err());
    mark_stopped(&app, wrong).await?;
    let (_, wrong) = start(&app, &first.root, "U2", "[resume workspace]").await?;
    assert!(store.attach(wrong, Request::Resume).await.is_err());
    mark_stopped(&app, wrong).await?;
    let (next, vm) = start(&app, &first.root, "U1", "adjust the colors").await?;
    assert_eq!(
        volumes::automatic(&app, &next, HOST).await?,
        Some(Request::OwnedResume)
    );
    assert_eq!(store.attach(vm, Request::OwnedResume).await?, path);
    booted(&app, vm).await?;
    assert_eq!(volumes::status(&app, &next).await.unwrap()["resumed"], true);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires disposable PostgreSQL and qemu-utils"]
async fn saved_files_never_restore_a_previous_outbound_grant(db: sqlx::PgPool) -> Result<()> {
    let app = setup(db).await?;
    let revision = toggle(&app, true).await?;
    sqlx::query("UPDATE channel_settings SET sandbox_outbound=true WHERE channel='C1'")
        .execute(&app.db)
        .await?;
    let dir = Dir::new("offline-resume");
    let store = store(&app, &dir);
    let (job, vm) = start(&app, "502.000001", "U1", "build").await?;
    assert!(policy::outbound_enabled(&app, "C1", revision).await?);
    let file = store.attach(vm, Request::OwnedCreate).await?;
    booted(&app, vm).await?;
    mark_stopped(&app, vm).await?;

    sqlx::query("UPDATE channel_settings SET network_block_all=true WHERE channel='C1'")
        .execute(&app.db)
        .await?;
    let (next, vm) = start(&app, &job.root, "U1", "continue").await?;
    assert_eq!(store.attach(vm, Request::OwnedResume).await?, file);
    booted(&app, vm).await?;
    assert_eq!(volumes::status(&app, &next).await.unwrap()["resumed"], true);
    assert!(!policy::outbound_enabled(&app, "C1", revision).await?);
    mark_stopped(&app, vm).await?;

    toggle(&app, false).await?;
    let current = toggle(&app, true).await?;
    sqlx::query("UPDATE channel_settings SET network_block_all=false WHERE channel='C1'")
        .execute(&app.db)
        .await?;
    assert!(!policy::outbound_enabled(&app, "C1", current).await?);
    let (_, vm) = start(&app, &job.root, "U1", "continue").await?;
    assert!(store.attach(vm, Request::OwnedResume).await.is_err());
    mark_stopped(&app, vm).await?;
    Ok(())
}
