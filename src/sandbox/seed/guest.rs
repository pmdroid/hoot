//! Sending a seeded tree into the guest workspace.
//!
//! [`send`] gzips the host's normalized tar, streams it to the guest's
//! `hoot-guestd seed` helper in [`MAX_SEED_CHUNK_BYTES`] chunks, each at the
//! next offset of a staging file outside the workspace, and then asks the
//! helper to check the staged size and SHA-256, unpack it into the empty
//! workspace and record a Git baseline commit. Each step is an ordinary
//! command with its own operation ID.
//!
//! The guest's answers are untrusted. A step that does not answer exactly as
//! expected (the staged size after each chunk, then the number of files and
//! links in the host's manifest) refuses the seed. The caller then stops the
//! VM: its disk was claimed for this seed and is never used again. The
//! guest's baseline commit is reported for the workspace's own Git, but
//! verification always compares against the host's manifest.
//!
//! The sandbox policy is the caller's to check before it calls [`send`]; it
//! still refuses repository sandboxes.
use super::{Refusal, Seeded, tree::Node};
use crate::sandbox::ops::{EDIT_HELPER, GUEST_WORKSPACE, Guest};
use base64::Engine as _;
use hoot_sandbox_protocol::{
    CommandSpec, OperationId, Outcome,
    client::ExecEvent,
    seed::{
        MAX_SEED_ARCHIVE_BYTES, MAX_SEED_CHUNK_BYTES, MAX_SEED_OUTCOME_BYTES, SEED_COMMAND,
        SeedOutcome, SeedStep,
    },
};
use std::io::Write as _;
use std::time::Duration;

/// Where the guest stages the archive. Outside the workspace, on the
/// guest's own temporary file system.
pub const STAGING: &str = "/tmp/hoot-seed.tar.gz";
/// How long one step may take in the guest.
const STEP_TIMEOUT: Duration = Duration::from_secs(120);

/// What the guest reports after a seed. Untrusted beyond the counts that
/// [`send`] checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestBaseline {
    /// The commit the guest's Git recorded for the seeded tree.
    pub baseline: String,
    pub files: u64,
    pub links: u64,
}

/// The gzip the guest receives, and its SHA-256.
pub fn archive(seeded: &Seeded) -> Result<(Vec<u8>, String), Refusal> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder
        .write_all(&seeded.guest_tar)
        .map_err(|_| Refusal::Unreadable)?;
    let gzip = encoder.finish().map_err(|_| Refusal::Unreadable)?;
    if gzip.len() as u64 > MAX_SEED_ARCHIVE_BYTES {
        return Err(Refusal::ArchiveTooLarge);
    }
    let digest = super::tree::sha256(&gzip);
    Ok((gzip, digest))
}

fn command(step: &SeedStep, guest: &dyn Guest) -> Result<CommandSpec, Refusal> {
    let limits = guest.limits();
    let encoded = serde_json::to_string(step).map_err(|_| Refusal::GuestSeedFailed)?;
    Ok(CommandSpec {
        argv: vec![
            EDIT_HELPER.into(),
            SEED_COMMAND.into(),
            "--workspace".into(),
            GUEST_WORKSPACE.into(),
            "--staging".into(),
            STAGING.into(),
            encoded,
        ],
        cwd: None,
        env: vec![],
        timeout_ms: (STEP_TIMEOUT.as_millis() as u64).min(limits.max_timeout_ms),
        output_limit: (MAX_SEED_OUTCOME_BYTES as u32).min(limits.max_output_limit),
    })
}

/// Runs one step and reads the helper's outcome.
async fn step(guest: &dyn Guest, step: &SeedStep) -> Result<SeedOutcome, Refusal> {
    let op = OperationId::new(format!("seed-{}", uuid::Uuid::new_v4().simple()))
        .map_err(|_| Refusal::GuestSeedFailed)?;
    let spec = command(step, guest)?;
    spec.validate(&guest.limits())
        .map_err(|_| Refusal::GuestSeedFailed)?;
    let mut run = guest
        .start(op, None, spec)
        .await
        .map_err(|_| Refusal::GuestSeedFailed)?;
    let mut stdout = Vec::new();
    let finished = loop {
        match run.next().await.map_err(|_| Refusal::GuestSeedFailed)? {
            Some(ExecEvent::Output { stream, data }) => {
                if stream == hoot_sandbox_protocol::StreamKind::Stdout {
                    if stdout.len() + data.len() > MAX_SEED_OUTCOME_BYTES {
                        return Err(Refusal::GuestSeedFailed);
                    }
                    stdout.extend_from_slice(&data);
                }
            }
            Some(ExecEvent::Finished(finished)) => break finished,
            None => return Err(Refusal::GuestSeedFailed),
        }
    };
    if !matches!(finished.outcome, Outcome::Exited { code: 0 | 1 }) {
        return Err(Refusal::GuestSeedFailed);
    }
    serde_json::from_slice(&stdout).map_err(|_| Refusal::GuestSeedFailed)
}

/// Streams `seeded` into the guest's empty workspace. See the module docs.
pub async fn send(guest: &dyn Guest, seeded: &Seeded) -> Result<GuestBaseline, Refusal> {
    let (gzip, digest) = archive(seeded)?;
    let mut offset = 0u64;
    for chunk in gzip.chunks(MAX_SEED_CHUNK_BYTES) {
        let data = base64::engine::general_purpose::STANDARD.encode(chunk);
        let expected = offset + chunk.len() as u64;
        match step(guest, &SeedStep::Append { offset, data }).await? {
            SeedOutcome::Appended { size } if size == expected => offset = expected,
            _ => return Err(Refusal::GuestSeedFailed),
        }
    }
    let (files, links) = seeded
        .tree
        .nodes
        .values()
        .fold((0u64, 0u64), |(files, links), node| match node {
            Node::File { .. } => (files + 1, links),
            Node::Link { .. } => (files, links + 1),
        });
    let finish = SeedStep::Finish {
        size: gzip.len() as u64,
        sha256: digest,
        commit: seeded.binding.commit.clone(),
    };
    match step(guest, &finish).await? {
        SeedOutcome::Seeded {
            files: seeded_files,
            links: seeded_links,
            baseline,
        } if seeded_files == files && seeded_links == links && super::valid_revision(&baseline) => {
            Ok(GuestBaseline {
                baseline: baseline.to_ascii_lowercase(),
                files,
                links,
            })
        }
        _ => Err(Refusal::GuestSeedFailed),
    }
}
