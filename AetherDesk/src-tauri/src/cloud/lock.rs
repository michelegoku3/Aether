//! Inter-process OS file lock (`<AetherData>/state/cloud_sync.lock`).
//!
//! Coordinates the GUI `AetherDesk` instance with headless `--cloud-sync-app`
//! invocations triggered by `AetherDLL` on game exit. Always acquired first in
//! the Cloud Saves lock hierarchy.

use crate::cloud::types::CloudError;
use std::fs::{self, File, OpenOptions};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

pub const CLOUD_LOCK_FILE_NAME: &str = "cloud_sync.lock";
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// RAII guard holding an exclusive OS advisory lock on `cloud_sync.lock`.
pub struct CloudProcessLock {
    file: File,
}

impl CloudProcessLock {
    fn open_lock_file(state_dir: &Path) -> Result<File, CloudError> {
        fs::create_dir_all(state_dir)
            .map_err(|e| CloudError::Io(format!("create {}: {e}", state_dir.display())))?;
        let path = state_dir.join(CLOUD_LOCK_FILE_NAME);
        OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| CloudError::Io(format!("open {}: {e}", path.display())))
    }

    /// Attempts to acquire the inter-process lock without blocking.
    /// Returns `Ok(None)` when another process or handle currently holds it.
    pub fn try_acquire(state_dir: &Path) -> Result<Option<Self>, CloudError> {
        let file = Self::open_lock_file(state_dir)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { file })),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => {
                Err(CloudError::Io(format!("lock cloud_sync.lock: {e}")))
            }
        }
    }

    /// Acquires the inter-process lock, polling up to `timeout`.
    pub fn acquire_with_timeout(state_dir: &Path, timeout: Duration) -> Result<Self, CloudError> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(guard) = Self::try_acquire(state_dir)? {
                return Ok(guard);
            }
            if Instant::now() >= deadline {
                return Err(CloudError::ProcessFailed {
                    tool: "cloud_lock".to_string(),
                    detail: "Timed out waiting for another Cloud Saves sync to finish.".to_string(),
                });
            }
            thread::sleep(POLL_INTERVAL);
        }
    }
}

impl Drop for CloudProcessLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn inter_process_lock_blocks_concurrent_handle_until_dropped() {
        let tmp = TempDir::new().unwrap();

        let first = CloudProcessLock::try_acquire(tmp.path())
            .unwrap()
            .expect("first lock should succeed");

        // Second handle sees contention immediately.
        assert!(CloudProcessLock::try_acquire(tmp.path()).unwrap().is_none());
        assert!(
            CloudProcessLock::acquire_with_timeout(tmp.path(), Duration::from_millis(80)).is_err()
        );

        drop(first);

        // After drop, a new handle acquires cleanly.
        let second = CloudProcessLock::try_acquire(tmp.path())
            .unwrap()
            .expect("lock after drop should succeed");
        drop(second);
    }
}
