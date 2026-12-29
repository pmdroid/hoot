use std::{io, path::PathBuf};
use zeroize::Zeroizing;

pub(super) struct Mirror {
    root: PathBuf,
    repository: String,
}

impl Mirror {
    pub async fn open(
        repository: &str,
        upstream: String,
        _token: Option<Zeroizing<String>>,
    ) -> io::Result<Self> {
        let _ = upstream;
        Ok(Self {
            root: std::env::temp_dir().join("hoot-git-missing"),
            repository: repository.into(),
        })
    }

    pub fn router(self) -> axum::Router {
        let _ = (self.root, self.repository);
        axum::Router::new()
    }
}

#[cfg(test)]
mod tests;
