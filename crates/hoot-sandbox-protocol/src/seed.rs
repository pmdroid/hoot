//! Seeding a fresh workspace with a repository the host already checked.
//!
//! Like an edit, seeding is a command: the host runs `hoot-guestd seed` as
//! the workload account with one [`SeedStep`] in its arguments, and the
//! helper prints one [`SeedOutcome`] as JSON. A step therefore gets the same
//! operation IDs, replays and ordering as any other command.
//!
//! The host sends the gzip of its normalized tar in [`SeedStep::Append`]
//! chunks, each at the next offset of a staging file outside the workspace.
//! [`SeedStep::Finish`] checks the staged size and SHA-256 against what the
//! host says it sent, unpacks into the workspace, which must be empty, and
//! records a Git baseline commit. The helper accepts only regular files and
//! relative symbolic links that stay in the tree, never writes through a
//! link, and empties the workspace again when anything fails.
//!
//! The guest's answer is untrusted on the host. The host keeps its own
//! manifest of the tree, and that, not the guest's Git, is the baseline that
//! verification compares against.

use serde::{Deserialize, Serialize};

/// The argument that selects the seed helper of `hoot-guestd`.
pub const SEED_COMMAND: &str = "seed";

/// The most raw bytes one [`SeedStep::Append`] carries. Base64 and JSON keep
/// a chunk well inside [`crate::MAX_COMMAND_BYTES`].
pub const MAX_SEED_CHUNK_BYTES: usize = 20 * 1024;
/// The largest staged archive, compressed.
pub const MAX_SEED_ARCHIVE_BYTES: u64 = 24 * 1024 * 1024;
/// The most file content one archive may unpack to.
pub const MAX_SEED_EXPANDED_BYTES: u64 = 192 * 1024 * 1024;
/// The most entries one archive may hold.
pub const MAX_SEED_ENTRIES: usize = 25_000;
/// The largest single file.
pub const MAX_SEED_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// One seed step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case", deny_unknown_fields)]
pub enum SeedStep {
    /// Writes `data` (base64) at `offset` of the staging file. The offset
    /// must be the staged size so far, so chunks arrive in order and once.
    Append { offset: u64, data: String },
    /// Checks the staged archive and unpacks it.
    Finish {
        size: u64,
        /// Hex SHA-256 of the staged archive.
        sha256: String,
        /// The pinned commit, recorded in the baseline commit's message.
        commit: String,
    },
}

impl SeedStep {
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Append { offset, data } => {
                if data.is_empty() || data.len() > MAX_SEED_CHUNK_BYTES.div_ceil(3) * 4 {
                    return Err("the chunk is empty or too large".into());
                }
                if *offset >= MAX_SEED_ARCHIVE_BYTES {
                    return Err("the archive is too large".into());
                }
            }
            Self::Finish {
                size,
                sha256,
                commit,
            } => {
                if *size == 0 || *size > MAX_SEED_ARCHIVE_BYTES {
                    return Err("the archive size is out of range".into());
                }
                if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err("the archive digest is not a SHA-256".into());
                }
                if !matches!(commit.len(), 40 | 64)
                    || !commit.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err("the commit is not a full SHA".into());
                }
            }
        }
        Ok(())
    }
}

/// What the helper prints. Untrusted on the host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub enum SeedOutcome {
    /// The chunk was staged. `size` is the staged size now.
    Appended { size: u64 },
    /// The workspace holds the tree and a baseline commit.
    Seeded {
        files: u64,
        links: u64,
        /// The baseline commit the guest's Git recorded.
        baseline: String,
    },
    /// Nothing was seeded, and the workspace was left empty.
    Refused { reason: String },
}

/// The most bytes of outcome JSON the host reads.
pub const MAX_SEED_OUTCOME_BYTES: usize = 4 * 1024;

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;

    #[test]
    fn a_full_chunk_fits_one_command() {
        let data =
            base64::engine::general_purpose::STANDARD.encode(vec![0xffu8; MAX_SEED_CHUNK_BYTES]);
        let step = SeedStep::Append { offset: 0, data };
        step.validate().unwrap();
        let encoded = serde_json::to_string(&step).unwrap();
        assert!(encoded.len() + 200 < crate::MAX_COMMAND_BYTES);
    }

    #[test]
    fn malformed_steps_are_refused() {
        for step in [
            SeedStep::Append {
                offset: 0,
                data: String::new(),
            },
            SeedStep::Append {
                offset: MAX_SEED_ARCHIVE_BYTES,
                data: "AA==".into(),
            },
            SeedStep::Finish {
                size: 0,
                sha256: "0".repeat(64),
                commit: "a".repeat(40),
            },
            SeedStep::Finish {
                size: 10,
                sha256: "z".repeat(64),
                commit: "a".repeat(40),
            },
            SeedStep::Finish {
                size: 10,
                sha256: "0".repeat(64),
                commit: "main".into(),
            },
        ] {
            assert!(step.validate().is_err(), "{step:?}");
        }
        let json = r#"{"step":"finish","size":1,"sha256":"x","commit":"y","extra":1}"#;
        assert!(serde_json::from_str::<SeedStep>(json).is_err());
    }
}
