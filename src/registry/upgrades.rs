//! Each release approves direct replacements of the bundled plugins. An
//! installation on a build that the shipped `from` lists no longer name must
//! upgrade through an earlier release first. Never infer trust from a
//! matching schema or plugin name.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Upgrade {
    current: String,
    from: Vec<String>,
}

impl Upgrade {
    pub(super) fn allows(&self, previous: &str, target: &str) -> bool {
        self.current == target && self.from.iter().any(|old| old == previous)
    }
}

fn shipped() -> Result<BTreeMap<String, Upgrade>> {
    Ok(serde_json::from_str(include_str!("upgrades.json"))?)
}

pub(super) fn reviewed() -> Result<BTreeMap<String, Upgrade>> {
    let policies = shipped()?;
    #[cfg(test)]
    let policies = tests::with_retired_fixtures(policies);
    Ok(policies)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// Builds that the shipped policy no longer accepts. Tests approve them so
    /// the reviewed upgrade path stays covered while `from` lists are empty.
    fn retired_fixtures() -> [(&'static str, String); 3] {
        [
            (
                "datadog",
                hash(include_bytes!(
                    "../../plugins/datadog/fixtures/embedded-2dbed5c.json"
                )),
            ),
            (
                "github",
                hash(include_bytes!("../../tests/fixtures/github-8ed7874.json")),
            ),
            (
                "sentry",
                hash(include_bytes!("../../tests/fixtures/sentry-8ed7874.json")),
            ),
        ]
    }

    pub(super) fn with_retired_fixtures(
        mut policies: BTreeMap<String, Upgrade>,
    ) -> BTreeMap<String, Upgrade> {
        for (id, digest) in retired_fixtures() {
            if let Some(policy) = policies.get_mut(id) {
                policy.from.push(digest);
            }
        }
        policies
    }

    #[test]
    fn shipped_policy_refuses_retired_builds() -> Result<()> {
        let shipped = shipped()?;
        for (id, digest) in retired_fixtures() {
            let policy = &shipped[id];
            assert!(!policy.from.contains(&digest), "{id} still lists {digest}");
            assert!(!policy.allows(&digest, &policy.current));
        }
        Ok(())
    }

    #[test]
    fn embedded_upgrade_targets_match_compiled_bundles() -> Result<()> {
        let policies = reviewed()?;
        let actual: BTreeMap<_, _> = DEFAULTS
            .iter()
            .map(|(id, payload)| (id, hash(payload)))
            .collect();
        let expected: BTreeMap<_, _> = policies
            .iter()
            .map(|(id, p)| (id, p.current.clone()))
            .collect();
        assert_eq!(
            actual, expected,
            "Review changed bundles and move previous current digests into from in src/registry/upgrades.json"
        );
        let mut seen = BTreeSet::new();
        for (id, policy) in &policies {
            for digest in policy.from.iter().chain([&policy.current]) {
                assert_eq!(digest.len(), 64, "invalid digest for {id}");
                assert!(
                    digest
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                );
                assert!(seen.insert(digest), "duplicate embedded digest for {id}");
            }
            assert!(!policy.allows(&policy.current, &policy.current));
            assert!(!policy.allows("unknown", &policy.current));
            for old in &policy.from {
                assert!(policy.allows(old, &policy.current));
                assert!(!policy.allows(old, "unreviewed"));
            }
        }
        Ok(())
    }
}
