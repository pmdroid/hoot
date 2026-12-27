//! Offline admission checks for reviewed, pinned archives. No extraction,
//! registration in the live catalog, credential access or permission grants.
use super::{MAX_INSTRUCTIONS, RawManifest, VERSION, prose, schema, tool_name, validate_tool};
use crate::{
    broker::manifest::{self, Access},
    settings::setup::manifest::Registry,
};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::Read,
    path::Path,
};

pub(crate) const LIMIT: usize = 2 * 1024 * 1024;
fn hash(data: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(data))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Archive {
    #[serde(rename = "manifest.json")]
    manifest: Manifest,
    #[serde(rename = "plugin.js")]
    source: String,
    #[serde(rename = "icon.rgba")]
    icon: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format: u32,
    runtime: String,
    sdk: String,
    id: String,
    version: String,
    entry: String,
    hashes: BTreeMap<String, String>,
    tools: Value,
    setup: Value,
    access: Value,
    skills: Skills,
}

// Field order is part of the SDK's buildSkills revision.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Skills {
    version: u32,
    plugin: String,
    tool_revision: String,
    skills: Vec<Skill>,
    #[serde(skip_serializing)]
    revision: String,
    #[serde(skip_serializing)]
    bodies: BTreeMap<String, String>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Skill {
    id: String,
    name: String,
    description: String,
    instructions: String,
    default: bool,
    tools: Vec<Tool>,
    bytes: usize,
    sha256: String,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Tool {
    name: String,
    access: String,
}

impl Skills {
    fn check(&self, id: &str, tools: &BTreeMap<String, String>, revision: &str) -> Result<()> {
        ensure!(
            self.version == 1
                && self.plugin == id
                && self.tool_revision == revision
                && self.revision == hash(serde_json::to_vec(self)?),
            "skill revision"
        );
        if tools.is_empty() {
            ensure!(
                self.skills.is_empty() && self.bodies.is_empty(),
                "origin-only archives cannot declare skills"
            );
            return Ok(());
        }
        ensure!(
            (1..=16).contains(&self.skills.len())
                && self.bodies.len() == self.skills.len()
                && self.skills.iter().filter(|s| s.default).count() == 1,
            "skill count"
        );
        let mut files = HashSet::new();
        let mut names = HashSet::new();
        let mut total = 0;
        for s in &self.skills {
            ensure!(
                tool_name(&s.name)
                    && s.name.len() <= 48
                    && s.id == format!("{id}/{}", s.name)
                    && names.insert(&s.name)
                    && !s.description.trim().is_empty()
                    && s.description.encode_utf16().count() <= 256
                    && !s.description.contains(char::is_control),
                "skill identity"
            );
            let path = &s.instructions;
            ensure!(
                files.insert(path)
                    && if s.default {
                        path == "./SKILL.md"
                    } else {
                        path.strip_prefix("./skills/")
                            .and_then(|v| v.strip_suffix(".md"))
                            .is_some_and(|v| tool_name(&v.replace('-', "_")))
                    },
                "skill path"
            );
            let body = self.bodies.get(&s.id).context("missing guide")?;
            total += body.len();
            ensure!(
                !body.trim().is_empty()
                    && !body.contains('\0')
                    && body.len() == s.bytes
                    && s.bytes <= 32768
                    && total <= 131072
                    && hash(body) == s.sha256,
                "skill content"
            );
            let mut seen = HashSet::new();
            ensure!(
                (1..=64).contains(&s.tools.len())
                    && s.tools
                        .iter()
                        .all(|t| seen.insert(&t.name) && tools.get(&t.name) == Some(&t.access)),
                "skill references"
            );
        }
        Ok(())
    }
}

fn release(v: &str) -> bool {
    v.split('.').count() == 3
        && v.split('.')
            .all(|n| n.parse::<u32>().is_ok_and(|i| i.to_string() == n))
}
impl Manifest {
    fn check(&self) -> Result<()> {
        ensure!(
            self.format == 1
                && self.runtime == ">=1 <2"
                && release(&self.version)
                && release(&self.sdk)
                && self.sdk.starts_with("0.1.")
                && self.entry == "plugin.js",
            "incompatible bundle"
        );
        let access = manifest::parse(&self.access.to_string())?;
        ensure!(access.plugins.len() == 1, "expected one access declaration");
        let network = &access.plugins[0];
        network.check()?;
        ensure!(network.plugin == self.id, "access identity");
        let registry = Registry::load(&self.setup.to_string(), &[])?;
        ensure!(registry.entries().len() == 1, "expected one setup");
        let setup = registry.entry(&self.id).context("setup identity")?;
        let origin_only = matches!(network.credential, manifest::Credential::OriginOnly { .. });
        if origin_only {
            ensure!(
                setup.auth.is_empty()
                    && setup.fields.is_empty()
                    && setup.sources.is_empty()
                    && setup.actions.is_empty()
                    && setup
                        .notification_setup
                        .as_ref()
                        .is_some_and(|n| n.origin_operation.is_none())
                    && setup.raw["notification_setup"]["action_credentials_label"].is_null(),
                "origin-only archives require notification setup without actions or credentials"
            );
        } else if let Some(notification) = &setup.notification_setup {
            ensure!(
                notification.origin_operation.is_some(),
                "missing notification origin operation"
            );
        }
        for name in &network.route_fields {
            use crate::settings::setup::manifest::Kind;
            ensure!(
                setup.field(name).is_some_and(|f| f.required
                    && f.visible_when.is_none()
                    && matches!(
                        f.kind,
                        Kind::Text {
                            multiline: false,
                            ..
                        }
                    )),
                "route fields require public text settings"
            );
        }
        let credential = &self.access["plugins"][0]["credential"];
        let fields = &credential["fields"];
        if credential.get("registration").is_some() || setup.auth.iter().any(|a| a.oauth.is_some())
        {
            ensure!(
                setup.auth.len() == 1
                    && setup.auth[0]
                        .oauth
                        .as_ref()
                        .is_some_and(|review| review.matches(&network.credential)),
                "registration differs from setup"
            );
        }
        for choice in setup.raw["auth"].as_array().context("missing auth")? {
            ensure!(fields == &choice["fields"], "credential fields");
        }
        for op in setup
            .sources
            .iter()
            .map(|s| s.operation.as_str())
            .chain(setup.test_operation())
        {
            ensure!(
                network
                    .operations
                    .get(op)
                    .is_some_and(|o| o.access == Access::Read),
                "setup operation"
            );
        }
        let text = serde_json::to_string_pretty(&self.tools)? + "\n";
        let raw: RawManifest = serde_json::from_str(&text)?;
        ensure!(
            raw.version == VERSION && raw.providers.len() == 1,
            "tool version"
        );
        let p = &raw.providers[0];
        ensure!(
            p.id == self.id
                && (if origin_only {
                    p.tools.is_empty() && p.instructions.is_none() && p.write_instructions.is_none()
                } else if p.tools.is_empty() {
                    network.repository.is_some()
                        && p.instructions.is_none()
                        && p.write_instructions.is_none()
                } else {
                    true
                })
                && p.operations.iter().eq(network.operations.keys())
                && prose(&p.display_name, 80)
                && !p.display_name.contains('\n')
                && prose(&p.description, 300)
                && p.instructions
                    .iter()
                    .chain(&p.write_instructions)
                    .all(|s| prose(s, MAX_INSTRUCTIONS)),
            "tool provider"
        );
        let mut names = HashSet::new();
        let mut tools = BTreeMap::new();
        for t in &p.tools {
            validate_tool(&self.id, t, &mut names)?;
            schema::Shape::compile(t.output.as_ref().context("missing output")?)?;
            let op = network
                .operations
                .get(&t.operation)
                .context("missing operation")?;
            ensure!(
                matches!(
                    (op.access, t.access.as_str()),
                    (Access::Read, "read") | (Access::Write, "write")
                ),
                "access mismatch"
            );
            tools.insert(t.name.clone(), t.access.clone());
        }
        ensure!(
            p.write_instructions.is_none() || tools.values().any(|a| a == "write"),
            "write instructions"
        );
        for alias in &p.legacy {
            ensure!(
                tool_name(&alias.name)
                    && names.insert(alias.name.clone())
                    && tools.contains_key(&alias.tool),
                "invalid alias"
            );
        }
        self.skills.check(&self.id, &tools, &hash(text))
    }
}

pub(crate) fn decode(bytes: &[u8]) -> Result<Archive> {
    ensure!(bytes.len() <= LIMIT, "archive too large");
    let value: Value = serde_json::from_slice(bytes)?;
    ensure!(
        serde_json::to_vec(&value)? == bytes && value.get("icon.rgba").is_none_or(Value::is_string),
        "noncanonical archive"
    );
    let archive: Archive = serde_json::from_value(value)?;
    let mut hashes = BTreeMap::from([("plugin.js".to_string(), hash(&archive.source))]);
    if let Some(icon) = &archive.icon {
        let data = STANDARD.decode(icon)?;
        ensure!(data.len() == 16384, "invalid icon");
        hashes.insert("icon.rgba".to_string(), hash(data));
    }
    ensure!(
        hashes == archive.manifest.hashes && !archive.source.trim().is_empty(),
        "invalid payload"
    );
    archive.manifest.check()?;
    Ok(archive)
}

pub(crate) fn read(path: &Path, max: usize) -> Result<Vec<u8>> {
    for part in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        ensure!(!fs::symlink_metadata(part)?.is_symlink(), "symlink");
    }
    let stat = fs::metadata(path)?;
    ensure!(stat.is_file() && stat.len() <= max as u64, "invalid file");
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(max as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= max, "file too large");
    Ok(bytes)
}

/// DER prefix of an Ed25519 SubjectPublicKeyInfo. The raw key follows.
pub(crate) const ED25519_SPKI: [u8; 12] = [0x30, 0x2a, 0x30, 5, 6, 3, 0x2b, 0x65, 0x70, 3, 0x21, 0];
/// Length of an Ed25519 public key in DER SubjectPublicKeyInfo form.
pub(crate) const PUBLIC_KEY_LEN: usize = 44;
/// Length of a detached Ed25519 signature.
pub(crate) const SIGNATURE_LEN: usize = 64;

/// The raw key inside an Ed25519 DER SubjectPublicKeyInfo.
pub(crate) fn public_key(der: &[u8]) -> Result<&[u8]> {
    der.strip_prefix(&ED25519_SPKI)
        .filter(|raw| raw.len() == PUBLIC_KEY_LEN - ED25519_SPKI.len())
        .context("expected Ed25519 SPKI")
}

/// Check a detached Ed25519 signature over the exact archive bytes. This is
/// the only signature check: the offline command and the registry both use it.
pub(crate) fn verify(public_key_der: &[u8], bytes: &[u8], signature: &[u8]) -> Result<()> {
    let raw = public_key(public_key_der)?;
    ensure!(signature.len() == SIGNATURE_LEN, "invalid signature");
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, raw)
        .verify(bytes, signature)
        .map_err(|_| anyhow::anyhow!("invalid signature"))
}

/// Trust comes from outside the archive. A pin must identify reviewed code.
pub enum Trust<'a> {
    Digest(&'a str),
    Ed25519 {
        public_key: &'a Path,
        signature: &'a Path,
    },
}
pub async fn check(path: &Path, trust: Trust<'_>) -> Result<String> {
    let bytes = read(path, LIMIT)?;
    let digest = hash(&bytes);
    match trust {
        Trust::Digest(pin) => ensure!(pin == digest, "bundle pin mismatch"),
        Trust::Ed25519 {
            public_key,
            signature,
        } => verify(
            &read(public_key, PUBLIC_KEY_LEN)?,
            &bytes,
            &read(signature, SIGNATURE_LEN)?,
        )?,
    }
    let archive = decode(&bytes)?;
    crate::plugins::check_registration(&archive.source).await?;
    Ok(digest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::signature::tests::Signer;

    const ARCHIVE: &[u8] = include_bytes!("../../registry/queue.hoot");

    #[test]
    fn pagerduty_archive_admits_only_incident_and_rotation_reads() -> Result<()> {
        let bytes = fs::read("extensions/pagerduty/plugin.hoot")?;
        let archive = decode(&bytes)?;
        let manifest = archive.manifest;
        assert_eq!(manifest.id, "pagerduty");
        let access = manifest::parse(&manifest.access.to_string())?;
        let ops = &access.plugins[0].operations;
        assert_eq!(ops.len(), 3);
        for (name, route) in [
            ("incident", "/incidents/{incident_id}"),
            ("incidents", "/incidents"),
            ("oncalls", "/oncalls"),
        ] {
            let op = &ops[name];
            assert_eq!(op.origin, "https://api.pagerduty.com");
            assert_eq!(op.route, route);
            assert_eq!(op.method, "GET");
            assert!(op.access == Access::Read);
        }
        assert_eq!(manifest.skills.skills.len(), 2);
        Ok(())
    }

    #[test]
    fn detached_signature_covers_the_exact_bytes() {
        let (signer, other) = (Signer::new(), Signer::new());
        let signature = signer.sign(ARCHIVE);
        assert!(verify(&signer.der(), ARCHIVE, &signature).is_ok());
        assert!(verify(&other.der(), ARCHIVE, &signature).is_err());
        let mut changed = ARCHIVE.to_vec();
        *changed.last_mut().unwrap() ^= 1;
        assert!(verify(&signer.der(), &changed, &signature).is_err());
        assert!(verify(&signer.der(), ARCHIVE, &signer.sign(&changed)).is_err());
        for bad in [&[][..], &signature[..63], &[&signature[..], &[0]].concat()] {
            assert!(verify(&signer.der(), ARCHIVE, bad).is_err());
        }
        // Only a DER SubjectPublicKeyInfo of an Ed25519 key is a key.
        let der = signer.der();
        let mut other_algorithm = der.clone();
        other_algorithm[8] = 0x71;
        for bad in [
            &[][..],
            &der[ED25519_SPKI.len()..],
            &der[..PUBLIC_KEY_LEN - 1],
            &[&der[..], &[0]].concat(),
            &other_algorithm,
        ] {
            assert!(public_key(bad).is_err());
            assert!(verify(bad, ARCHIVE, &signature).is_err());
        }
    }

    #[tokio::test]
    async fn offline_check_accepts_only_the_signed_archive() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("hoot-bundle-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir)?;
        let signer = Signer::new();
        let write = |name: &str, bytes: &[u8]| -> Result<std::path::PathBuf> {
            let path = dir.join(name);
            fs::write(&path, bytes)?;
            Ok(path)
        };
        let file = write("plugin.hoot", ARCHIVE)?;
        let key = write("public.der", &signer.der())?;
        let signature = write("plugin.hoot.sig", &signer.sign(ARCHIVE))?;
        let wrong_key = write("other.der", &Signer::new().der())?;
        let wrong_signature = write("other.sig", &signer.sign(b"another archive"))?;
        let ed25519 = |public_key, signature| Trust::Ed25519 {
            public_key,
            signature,
        };
        let outcome = (
            check(&file, ed25519(&key, &signature)).await,
            check(&file, ed25519(&wrong_key, &signature)).await,
            check(&file, ed25519(&key, &wrong_signature)).await,
            check(&file, ed25519(&signature, &key)).await,
            check(&file, Trust::Digest(&hash(ARCHIVE))).await,
        );
        fs::remove_dir_all(&dir)?;
        assert_eq!(outcome.0?, hash(ARCHIVE));
        assert!(outcome.1.is_err() && outcome.2.is_err() && outcome.3.is_err());
        assert_eq!(outcome.4?, hash(ARCHIVE));
        Ok(())
    }
}
