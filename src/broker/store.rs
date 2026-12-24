//! Durable broker state. Production uses PostgreSQL (`settings::grants`):
//! encrypted fields and grants, single-use OAuth state and write receipts, so
//! any replica can finish a consent another started and refreshes serialize
//! across servers. Values here are plaintext only in memory.
use std::collections::BTreeMap;

use anyhow::Result;
use zeroize::Zeroizing;

pub(crate) type Fields = BTreeMap<String, Zeroizing<Vec<u8>>>;

/// A started consent. Stored under a digest of `state`, consumed once.
#[derive(Clone)]
pub(crate) struct Pending {
    pub plugin: String,
    pub connection: String,
    pub session: String,
    pub writes: bool,
    pub verifier: Option<Zeroizing<String>>,
    /// Unix seconds.
    pub expires: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Succeeded,
    /// The service rejected the write before it took effect.
    Failed,
    /// The request may have reached the service. Never retried automatically.
    Uncertain,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Uncertain => "uncertain",
        }
    }
}

pub(crate) struct Receipt<'a> {
    pub id: &'a str,
    pub plugin: &'a str,
    pub connection: &'a str,
    pub operation: &'a str,
    pub digest: &'a str,
}

/// A grant held under an exclusive lock until `replace` or drop.
#[async_trait::async_trait]
pub(crate) trait GrantLock: Send {
    fn current(&self) -> Option<&str>;
    async fn replace(self: Box<Self>, value: &str) -> Result<()>;
}

#[async_trait::async_trait]
pub(crate) trait Store: Send + Sync {
    /// Admin-configured credential fields for a plugin connection.
    async fn settings(&self, plugin: &str, connection: &str) -> Result<serde_json::Value>;
    async fn fields(&self, plugin: &str, connection: &str) -> Result<Option<Fields>>;
    async fn oauth_client(
        &self,
        plugin: &str,
        connection: &str,
    ) -> Result<Option<(Fields, String)>> {
        Ok(self
            .fields(plugin, connection)
            .await?
            .map(|fields| (fields, String::new())))
    }
    async fn put_state(&self, digest: &str, pending: Pending) -> Result<()>;
    /// Atomically remove and return an unexpired state minted for `plugin`
    /// and `session`. A state is never returned twice.
    async fn take_state(
        &self,
        digest: &str,
        plugin: &str,
        session: &str,
        now: i64,
    ) -> Result<Option<Pending>>;
    async fn grant(&self, plugin: &str, connection: &str) -> Result<Option<Zeroizing<String>>>;
    async fn save_grant(&self, plugin: &str, connection: &str, value: &str) -> Result<()> {
        self.save_checked_grant(plugin, connection, value, None)
            .await
    }
    async fn save_checked_grant(
        &self,
        plugin: &str,
        connection: &str,
        value: &str,
        binding: Option<&str>,
    ) -> Result<()>;
    /// Lock the grant row. Other lockers wait until this one is released.
    async fn lock_grant(&self, plugin: &str, connection: &str) -> Result<Box<dyn GrantLock>>;
    /// Record a write before sending it. Fails if the receipt already exists,
    /// so a confirmation can authorize at most one attempt.
    async fn begin_write(&self, receipt: &Receipt<'_>) -> Result<()>;
    async fn finish_write(&self, receipt: &str, outcome: Outcome) -> Result<()>;
}

#[cfg(test)]
pub(crate) mod memory {
    //! In-process store for offline tests. Shared by `Clone` to model several
    //! servers on one database.
    use super::*;
    use anyhow::{Context, ensure};
    use std::{collections::HashMap, sync::Arc};
    use tokio::sync::{Mutex, OwnedMutexGuard};

    type Grants = HashMap<(String, String), Arc<Mutex<Option<String>>>>;
    type Receipts = BTreeMap<String, (String, Option<Outcome>)>;

    #[derive(Clone, Default)]
    pub(crate) struct Memory {
        pub settings: Arc<std::sync::Mutex<HashMap<(String, String), serde_json::Value>>>,
        pub fields: Arc<std::sync::Mutex<HashMap<(String, String), Fields>>>,
        pub states: Arc<std::sync::Mutex<HashMap<String, Pending>>>,
        grants: Arc<std::sync::Mutex<Grants>>,
        pub receipts: Arc<std::sync::Mutex<Receipts>>,
    }

    impl Memory {
        pub fn set_fields(&self, plugin: &str, connection: &str, values: &[(&str, &[u8])]) {
            let fields = values
                .iter()
                .map(|(k, v)| ((*k).to_owned(), Zeroizing::new(v.to_vec())))
                .collect();
            self.fields
                .lock()
                .unwrap()
                .insert((plugin.into(), connection.into()), fields);
        }
        fn slot(&self, plugin: &str, connection: &str) -> Arc<Mutex<Option<String>>> {
            self.grants
                .lock()
                .unwrap()
                .entry((plugin.into(), connection.into()))
                .or_default()
                .clone()
        }
        /// Everything stored, for token exposure checks.
        pub async fn dump(&self) -> String {
            let slots: Vec<_> = self.grants.lock().unwrap().values().cloned().collect();
            let mut out = String::new();
            for slot in slots {
                out.push_str(slot.lock().await.as_deref().unwrap_or(""));
            }
            out
        }
    }

    struct Held(OwnedMutexGuard<Option<String>>);

    #[async_trait::async_trait]
    impl GrantLock for Held {
        fn current(&self) -> Option<&str> {
            self.0.as_deref()
        }
        async fn replace(mut self: Box<Self>, value: &str) -> Result<()> {
            *self.0 = Some(value.into());
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl Store for Memory {
        async fn settings(&self, plugin: &str, connection: &str) -> Result<serde_json::Value> {
            self.settings
                .lock()
                .unwrap()
                .get(&(plugin.into(), connection.into()))
                .cloned()
                .context("missing settings")
        }
        async fn fields(&self, plugin: &str, connection: &str) -> Result<Option<Fields>> {
            Ok(self
                .fields
                .lock()
                .unwrap()
                .get(&(plugin.into(), connection.into()))
                .map(|f| f.iter().map(|(k, v)| (k.clone(), v.clone())).collect()))
        }
        async fn put_state(&self, digest: &str, pending: Pending) -> Result<()> {
            let mut states = self.states.lock().unwrap();
            ensure!(!states.contains_key(digest), "duplicate state");
            states.insert(digest.into(), pending);
            Ok(())
        }
        async fn take_state(
            &self,
            digest: &str,
            plugin: &str,
            session: &str,
            now: i64,
        ) -> Result<Option<Pending>> {
            let mut states = self.states.lock().unwrap();
            let matches = states
                .get(digest)
                .is_some_and(|p| p.plugin == plugin && p.session == session && p.expires > now);
            Ok(if matches { states.remove(digest) } else { None })
        }
        async fn grant(&self, plugin: &str, connection: &str) -> Result<Option<Zeroizing<String>>> {
            Ok(self
                .slot(plugin, connection)
                .lock()
                .await
                .clone()
                .map(Zeroizing::new))
        }
        async fn save_checked_grant(
            &self,
            plugin: &str,
            connection: &str,
            value: &str,
            _binding: Option<&str>,
        ) -> Result<()> {
            *self.slot(plugin, connection).lock().await = Some(value.into());
            Ok(())
        }
        async fn lock_grant(&self, plugin: &str, connection: &str) -> Result<Box<dyn GrantLock>> {
            Ok(Box::new(Held(
                self.slot(plugin, connection).lock_owned().await,
            )))
        }
        async fn begin_write(&self, r: &Receipt<'_>) -> Result<()> {
            let mut receipts = self.receipts.lock().unwrap();
            ensure!(!receipts.contains_key(r.id), "write receipt already used");
            receipts.insert(r.id.into(), (r.digest.into(), None));
            Ok(())
        }
        async fn finish_write(&self, receipt: &str, outcome: Outcome) -> Result<()> {
            let mut receipts = self.receipts.lock().unwrap();
            let entry = receipts.get_mut(receipt).context("unknown receipt")?;
            entry.1 = Some(outcome);
            Ok(())
        }
    }
}
