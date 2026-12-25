//! A fake source and authorization for the cache's tests and the suites
//! built on it.
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;

use super::{Artifact, Authorize, Fetch, FetchError, Sink};

/// Serves bytes by URL, counts downloads and records the most that ran at
/// once.
#[derive(Default)]
pub(crate) struct Source {
    files: Mutex<HashMap<String, Vec<u8>>>,
    denied: Mutex<Vec<String>>,
    pub(crate) fetches: AtomicUsize,
    running: AtomicUsize,
    pub(crate) peak: AtomicUsize,
    pub(crate) delay: Mutex<Duration>,
}

impl Source {
    pub(crate) fn serve(&self, url: &str, bytes: impl Into<Vec<u8>>) {
        self.files
            .lock()
            .unwrap()
            .insert(url.to_owned(), bytes.into());
    }

    pub(crate) fn deny(&self, url: &str) {
        self.denied.lock().unwrap().push(url.to_owned());
    }

    pub(crate) fn fetches(&self) -> usize {
        self.fetches.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Fetch for Source {
    async fn fetch(&self, artifact: &Artifact, sink: &mut Sink) -> Result<(), FetchError> {
        let url = artifact.url.as_ref().ok_or(FetchError::Denied)?.to_string();
        if self.denied.lock().unwrap().contains(&url) {
            return Err(FetchError::Denied);
        }
        self.fetches.fetch_add(1, Ordering::SeqCst);
        let running = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(running, Ordering::SeqCst);
        let delay = *self.delay.lock().unwrap();
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let body = self.files.lock().unwrap().get(&url).cloned();
        self.running.fetch_sub(1, Ordering::SeqCst);
        let body = body.ok_or(FetchError::NotFound)?;
        for chunk in body.chunks(4096) {
            sink.write(chunk)?;
        }
        Ok(())
    }
}

/// Allows everything until revoked, or only some names.
pub(crate) struct Policy {
    pub(crate) allowed: AtomicBool,
    pub(crate) deny_names: Mutex<Vec<String>>,
}

impl Policy {
    pub(crate) fn open() -> Arc<Self> {
        Arc::new(Self {
            allowed: AtomicBool::new(true),
            deny_names: Mutex::default(),
        })
    }

    pub(crate) fn revoke(&self) {
        self.allowed.store(false, Ordering::SeqCst);
    }
}

#[async_trait]
impl Authorize for Policy {
    async fn allows(&self, artifact: &Artifact) -> bool {
        self.allowed.load(Ordering::SeqCst)
            && !self.deny_names.lock().unwrap().contains(&artifact.name)
    }
}
