//! Temporary directories for local engine and tunnel fixtures.
use std::path::{Path, PathBuf};

/// A fresh directory, removed on drop.
pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new() -> Self {
        Self::create(&std::env::temp_dir(), "ppvpn-engine")
    }

    fn create(root: &Path, prefix: &str) -> Self {
        let dir = root.join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
        #[cfg(unix)]
        let created = {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(&dir)
        };
        #[cfg(not(unix))]
        let created = std::fs::create_dir(&dir);
        created.expect("create test directory");
        Self(dir)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The macOS temporary root plus a UUID and socket name can exceed sun_path.
#[cfg(unix)]
pub(crate) fn socket_dir() -> TempDir {
    TempDir::create(Path::new("/tmp"), "ppvpn-sock")
}
