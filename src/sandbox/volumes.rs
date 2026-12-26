//! Opt-in, thread-shared scratch disks. Only the claimed Slack message can
//! choose persistence. The VM, home and process table are always disposable.
use super::policy::{self, Mode};
use crate::{App, Job};
use anyhow::{Result, ensure};
use sqlx::PgPool;
use std::{
    fs,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::PathBuf,
    time::Duration,
};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Request {
    Create,
    Resume,
    Reset,
}

pub(crate) fn request(job: &Job) -> Option<Request> {
    if !job.mention
        || job.scheduled
        || job.watch_parent.is_some()
        || job.edit_of.is_some()
        || job.choice_resume.is_some()
        || job.mcp_ticket.is_some()
    {
        return None;
    }
    parse(&job.text)
}

fn parse(text: &str) -> Option<Request> {
    let text = text.trim();
    if text == "[reset workspace]" {
        return Some(Request::Reset);
    }
    for (prefix, action) in [
        ("[share workspace]", Request::Create),
        ("[resume workspace]", Request::Resume),
    ] {
        if text
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
        {
            return Some(action);
        }
    }
    None
}

pub(crate) async fn reset(app: &App, job: &Job) -> Result<String> {
    ensure!(
        request(job) == Some(Request::Reset),
        "explicit reset required"
    );
    let Some(setting) =
        policy::setting(&app.db, &job.team_id, job.generation, &job.channel).await?
    else {
        return Ok("Sandbox unavailable.".into());
    };
    if !policy::open(app, job, Mode::Scratch, setting.revision)
        .await
        .allowed
    {
        return Ok("Sandbox access denied.".into());
    }
    let changed = sqlx::query(
        "UPDATE sandbox_volumes v SET state='deleting' FROM queue_runs r
         WHERE r.id=$1 AND r.token=$2 AND r.stage='read' AND r.lease_until>clock_timestamp()
           AND r.expires_at>clock_timestamp() AND r.mention AND r.text=$3
           AND (v.team_id,v.generation,v.channel,v.root)=(r.team_id,r.generation,r.channel,r.root)
           AND v.state<>'deleting' AND v.mode='scratch'",
    )
    .bind(job.id)
    .bind(job.token)
    .bind(&job.text)
    .execute(&app.db)
    .await?;
    Ok(if changed.rows_affected() == 0 {
        "No shared scratch workspace was reset."
    } else {
        "I revoked access to this thread’s shared workspace. Hoot removes its files after the VM stops."
    }.into())
}

pub(crate) async fn notice(db: &PgPool, job: &Job, answer: String) -> Result<String> {
    if !matches!(request(job), Some(Request::Create | Request::Resume)) {
        return Ok(answer);
    }
    let used: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM sandbox_vms m JOIN sandbox_current_volumes v ON v.id=m.volume_id
            WHERE m.run_id=$1 AND m.volume_opened AND v.state='ready')",
    )
    .bind(job.id)
    .fetch_one(db)
    .await?;
    if !used {
        return Ok(format!(
            "{answer}\n\n_Hoot could not confirm a shared workspace for this request._"
        ));
    }
    Ok(format!(
        "{answer}\n\n_Workspace files are shared with authorized participants in this thread for up to 24 hours. Processes stop with the VM. Mention me with `[resume workspace]` or `[reset workspace]`._"
    ))
}

/// The private runtime base also holds the saved files. Only a hard link to
/// the selected disk is visible inside a guest's Landlock allowlist.
pub(super) struct Store {
    pub base: PathBuf,
    pub qemu_img: PathBuf,
    pub image: String,
    pub size: i64,
    pub budget: i64,
    pub host: String,
    pub db: PgPool,
}

impl Store {
    fn path(&self, id: Uuid) -> PathBuf {
        self.base.join(format!("volume-{id}.qcow2"))
    }

    // Serialize host reservations and eviction. The DB's per-thread VM
    // index already excludes competing starts, even on different hosts.
    async fn lock(&self) -> Result<sqlx::Transaction<'_, sqlx::Postgres>> {
        let mut tx = self.db.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,4549))")
            .bind(&self.host)
            .execute(&mut *tx)
            .await?;
        Ok(tx)
    }

    pub async fn attach(&self, vm: Uuid, action: Request) -> Result<PathBuf> {
        ensure!(
            self.size > 0 && self.budget >= self.size,
            "saved workspaces unavailable"
        );
        let program = super::readiness::resolve(&self.qemu_img)
            .ok_or_else(|| anyhow::anyhow!("qemu-img is unavailable"))?;
        if action == Request::Create {
            self.sweep().await?;
        }
        let mut evicted = false;
        let (mut tx, id) = loop {
            let mut tx = self.lock().await?;
            // Check the persisted user request before making room. An
            // untrusted or stale caller cannot cause a different eviction.
            let text: String = sqlx::query_scalar(
                "SELECT r.text FROM sandbox_vms m JOIN queue_runs r ON m.run_id=r.id
                 JOIN sandbox_runs s ON s.run_id=r.id
                 JOIN channel_settings c ON (c.team_id,c.generation,c.channel,c.scope_revision,c.sandbox_revision)=
                     (s.team_id,s.generation,s.channel,s.scope_revision,s.sandbox_revision)
                 JOIN workspace w ON (w.team_id,w.generation)=(c.team_id,c.generation)
                 WHERE m.vm_id=$1 AND m.host=$2 AND m.state='starting' AND m.volume_id IS NULL
                   AND r.token=m.token AND r.mention AND r.stage='read' AND w.active AND c.active AND c.sandbox
                   AND r.lease_until>clock_timestamp() AND r.expires_at>clock_timestamp()")
                .bind(vm).bind(&self.host).fetch_one(&mut *tx).await?;
            ensure!(parse(&text) == Some(action), "workspace request mismatch");
            let id: Uuid = match action {
                Request::Create => {
                    let exists: bool = sqlx::query_scalar(
                        "SELECT EXISTS(SELECT FROM sandbox_volumes v JOIN sandbox_vms m
                         USING(team_id,generation,channel,root,mode)
                         WHERE m.vm_id=$1 AND v.state<>'deleting')")
                        .bind(vm).fetch_one(&mut *tx).await?;
                    ensure!(!exists, "workspace already exists");
                    if self.make_room(&mut tx).await? {
                        ensure!(!evicted, "workspace storage full");
                        tx.commit().await?;
                        self.sweep().await?;
                        evicted = true;
                        continue;
                    }
                    sqlx::query_scalar(
                        "INSERT INTO sandbox_volumes(id,host,team_id,generation,channel,root,mode,
                            history_version,scope_revision,sandbox_revision,image_digest,reserved_bytes,state)
                         SELECT gen_random_uuid(),m.host,m.team_id,m.generation,m.channel,m.root,m.mode,
                            t.history_version,s.scope_revision,s.sandbox_revision,$3,$4,'creating'
                         FROM sandbox_vms m JOIN sandbox_runs s ON s.run_id=m.run_id
                         JOIN queue_threads t ON (t.team_id,t.generation,t.channel,t.root,t.scope_revision)=
                            (m.team_id,m.generation,m.channel,m.root,s.scope_revision)
                         WHERE m.vm_id=$1 AND m.host=$2 AND m.state='starting' AND m.mode='scratch'
                         RETURNING id")
                        .bind(vm).bind(&self.host).bind(&self.image).bind(self.size)
                        .fetch_one(&mut *tx).await?
                }
                Request::Resume => {
                    sqlx::query_scalar(
                        "SELECT v.id FROM sandbox_current_volumes v
                         JOIN sandbox_vms m USING(team_id,generation,channel,root,mode,host)
                         JOIN sandbox_runs s ON s.run_id=m.run_id
                         WHERE m.vm_id=$1 AND m.host=$2 AND m.state='starting' AND v.state='ready'
                           AND v.image_digest=$3 AND v.reserved_bytes=$4
                           AND s.scope_revision=v.scope_revision AND s.sandbox_revision=v.sandbox_revision")
                        .bind(vm).bind(&self.host).bind(&self.image).bind(self.size)
                        .fetch_one(&mut *tx).await?
                }
                Request::Reset => anyhow::bail!("reset cannot boot"),
            };
            break (tx, id);
        };
        let updated = sqlx::query(
            "UPDATE sandbox_vms m SET volume_id=$2 FROM queue_runs r
             WHERE m.vm_id=$1 AND m.state='starting' AND m.volume_id IS NULL
               AND r.id=m.run_id AND r.token=m.token AND r.mention AND r.stage='read'
               AND r.lease_until>clock_timestamp() AND r.expires_at>clock_timestamp()
               AND EXISTS(SELECT FROM sandbox_current_volumes WHERE id=$2)",
        )
        .bind(vm)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        ensure!(updated.rows_affected() == 1, "workspace unavailable");
        tx.commit().await?;

        let path = self.path(id);
        if action == Request::Create {
            // Reserve the name exclusively, never truncate an existing disk.
            fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&path)?;
            let mut cmd = tokio::process::Command::new(program);
            cmd.env_clear();
            cmd.args(["create", "-q", "-f", "qcow2"])
                .arg(&path)
                .arg(self.size.to_string())
                .kill_on_drop(true)
                .stdin(std::process::Stdio::null());
            let result = tokio::time::timeout(Duration::from_secs(5), cmd.status()).await??;
            ensure!(result.success(), "cannot create workspace disk");
        }
        let meta = fs::symlink_metadata(&path)?;
        ensure!(
            meta.is_file()
                && meta.nlink() == 1
                && meta.uid() == unsafe { libc::geteuid() }
                && meta.mode() & 0o077 == 0
                && meta.len() > 0,
            "invalid workspace disk"
        );
        Ok(path)
    }

    async fn make_room(&self, tx: &mut sqlx::PgConnection) -> Result<bool> {
        let reserved: i64 = sqlx::query_scalar(
            "SELECT coalesce(sum(reserved_bytes),0)::bigint FROM sandbox_volumes WHERE host=$1",
        )
        .bind(&self.host)
        .fetch_one(&mut *tx)
        .await?;
        if reserved <= self.budget - self.size {
            return Ok(false);
        }
        let candidates: Vec<(Uuid, i64)> = sqlx::query_as(
            "SELECT id,reserved_bytes FROM sandbox_volumes v WHERE host=$1 AND state='ready'
               AND NOT EXISTS(SELECT FROM sandbox_vms WHERE volume_id=v.id AND state<>'stopped')
             ORDER BY last_activity,id FOR UPDATE",
        )
        .bind(&self.host)
        .fetch_all(&mut *tx)
        .await?;
        let mut needed = reserved - (self.budget - self.size);
        let mut ids = Vec::new();
        for (id, bytes) in candidates {
            ids.push(id);
            needed -= bytes;
            if needed <= 0 {
                break;
            }
        }
        ensure!(needed <= 0, "workspace storage full");
        sqlx::query("UPDATE sandbox_volumes SET state='deleting' WHERE id=ANY($1)")
            .bind(&ids)
            .execute(&mut *tx)
            .await?;
        Ok(true)
    }

    /// First fence expired or revoked disks. Only unlink after the VM row
    /// proves its writer gone. A crash on either side of unlink is retryable.
    pub async fn sweep(&self) -> Result<Usage> {
        let mut tx = self.lock().await?;
        sqlx::query(
            "UPDATE sandbox_volumes v SET state='deleting'
             WHERE host=$1 AND state<>'deleting' AND
             (NOT EXISTS(SELECT FROM sandbox_current_volumes WHERE id=v.id)
              OR (state='creating' AND NOT EXISTS(
                  SELECT FROM sandbox_vms WHERE volume_id=v.id AND state<>'stopped')))",
        )
        .bind(&self.host)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        let mut tx = self.lock().await?;
        let rows: Vec<(Uuid, i64, bool, bool)> = sqlx::query_as(
            "SELECT id,reserved_bytes,state='deleting',EXISTS(
                SELECT FROM sandbox_vms WHERE volume_id=v.id AND state<>'stopped')
             FROM sandbox_volumes v WHERE host=$1 FOR UPDATE",
        )
        .bind(&self.host)
        .fetch_all(&mut *tx)
        .await?;
        let mut usage = Usage::default();
        for (id, bytes, deleting, held) in rows {
            let path = self.path(id);
            if deleting && !held {
                match fs::remove_file(&path) {
                    Ok(()) => (),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                    Err(_) => {
                        usage.pending_bytes += bytes;
                        usage.reserved_bytes += bytes;
                        usage.allocated_bytes += allocated(&path);
                        continue;
                    }
                }
                sqlx::query("DELETE FROM sandbox_volumes WHERE id=$1 AND state='deleting'")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                continue;
            }
            if deleting {
                usage.pending_bytes += bytes;
            }
            usage.reserved_bytes += bytes;
            usage.allocated_bytes += allocated(&path);
        }
        tx.commit().await?;
        Ok(usage)
    }

    pub async fn maintain(&self) {
        match self.sweep().await {
            Ok(usage) => tracing::info!(
                event = "sandbox.storage",
                allocated_bytes = usage.allocated_bytes,
                reserved_bytes = usage.reserved_bytes,
                pending_bytes = usage.pending_bytes,
                "thread workspace storage"
            ),
            Err(e) => {
                tracing::warn!(event="sandbox.storage",error=%e,"workspace cleanup will retry")
            }
        }
    }
}

fn allocated(path: &std::path::Path) -> u64 {
    fs::symlink_metadata(path)
        .map(|m| m.blocks() * 512)
        .unwrap_or_default()
}

#[derive(Debug, Default)]
pub(super) struct Usage {
    pub reserved_bytes: i64,
    pub allocated_bytes: u64,
    pub pending_bytes: i64,
}

/// Never deliver data from a workspace that has since been reset, evicted
/// or revoked. Disposable starts and failed allocations hold no saved data.
pub(super) async fn deliverable(db: &PgPool, run: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT NOT EXISTS(SELECT FROM sandbox_vms m
          WHERE m.run_id=$1 AND m.volume_opened
            AND NOT EXISTS(SELECT FROM sandbox_current_volumes v WHERE v.id=m.volume_id AND v.state='ready'))")
        .bind(run).fetch_one(db).await
}

/// The watchdog reads the clock without extending idle time. Only a tool
/// operation refreshes activity. Creation time never changes.
pub(super) async fn current(db: &PgPool, vm: Uuid, activity: bool) -> bool {
    let query = if activity {
        "UPDATE sandbox_volumes SET last_activity=clock_timestamp() WHERE id IN (
            SELECT v.id FROM sandbox_current_volumes v JOIN sandbox_vms m ON v.id=m.volume_id
            WHERE m.vm_id=$1 AND m.state='running' AND v.state='ready'
              AND v.last_activity>clock_timestamp()-interval '3 minutes')
            AND state='ready' RETURNING true"
    } else {
        "SELECT true FROM sandbox_current_volumes v JOIN sandbox_vms m ON v.id=m.volume_id
         WHERE m.vm_id=$1 AND m.state='running' AND v.state='ready'
           AND v.last_activity>clock_timestamp()-interval '3 minutes'"
    };
    matches!(
        sqlx::query_scalar(query).bind(vm).fetch_optional(db).await,
        Ok(Some(true))
    )
}

pub(super) async fn ready(db: &PgPool, vm: Uuid) -> bool {
    let result = sqlx::query(
        "WITH opened AS (UPDATE sandbox_volumes SET state='ready', last_activity=clock_timestamp()
         WHERE state<>'deleting' AND id IN
             (SELECT v.id FROM sandbox_current_volumes v JOIN sandbox_vms m ON v.id=m.volume_id
              WHERE m.vm_id=$1 AND m.state='running') RETURNING id)
         UPDATE sandbox_vms SET volume_opened=true WHERE vm_id=$1 AND volume_id IN (SELECT id FROM opened)",
    )
    .bind(vm)
    .execute(db)
    .await;
    result.is_ok_and(|r| r.rows_affected() == 1)
}
