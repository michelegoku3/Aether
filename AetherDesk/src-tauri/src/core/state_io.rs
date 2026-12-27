//! Durable same-directory publication. No shared `.tmp`, no delete-before-rename.
use crate::core::error::{codes, DeskError};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
static NEXT: AtomicU64 = AtomicU64::new(1);
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or("State path has no parent")?;
    fs::create_dir_all(parent).map_err(|e| format!("State directory: {e}"))?;
    let file_name = path.file_name().ok_or("State path has no filename")?;
    let (temp, mut file) = loop {
        // Build the temp name from the OS string: a lossy name (U+FFFD) could
        // equal another target's temp name and, worse, a real sibling file.
        let mut name = std::ffi::OsString::from(".");
        name.push(file_name);
        name.push(format!(
            ".{}-{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let temp = parent.join(&name);
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => break (temp, file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("State staging: {e}")),
        }
    };
    let result = (|| {
        file.write_all(bytes)
            .and_then(|_| file.sync_all())
            .map_err(|e| format!("State flush: {e}"))?;
        drop(file);
        fs::rename(&temp, path).map_err(|e| format!("State commit {}: {e}", path.display()))?;
        #[cfg(unix)]
        fs::File::open(parent)
            .and_then(|f| f.sync_all())
            .map_err(|e| format!("State directory flush: {e}"))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Copies `from` to `to` through a same-directory staging file and a rename.
///
/// `write_atomic` needs the whole payload in memory; deployed game binaries can
/// be hundreds of megabytes, so this streams them with `fs::copy`. There is no
/// `sync_all`: the target is a replaceable payload, and the rename is what makes
/// the new file visible whole. A failed copy removes its staging file.
pub fn copy_atomic(from: &Path, to: &Path) -> Result<(), String> {
    let parent = to.parent().ok_or("Copy target has no parent")?;
    fs::create_dir_all(parent).map_err(|e| format!("Copy directory: {e}"))?;
    let file_name = to.file_name().ok_or("Copy target has no filename")?;

    let mut temp = parent.join(format!(
        ".{}.{}-{}.tmp",
        file_name.to_string_lossy(),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    // Reserve the name exclusively, then let the copy fill our own file: a
    // concurrent writer can neither take nor publish this staging path.
    loop {
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => {
                drop(file);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                temp = parent.join(format!(
                    ".{}.{}-{}.tmp",
                    file_name.to_string_lossy(),
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
            }
            Err(e) => return Err(format!("Copy staging: {e}")),
        }
    }

    let result = (|| {
        fs::copy(from, &temp)
            .map_err(|e| format!("Copy {} -> {}: {e}", from.display(), to.display()))?;
        fs::rename(&temp, to).map_err(|e| format!("Copy commit {}: {e}", to.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Configuration for a cross-process `.lock` file shared with AetherDLL.
#[derive(Debug, Clone, Copy)]
pub struct ExclusiveLockConfig {
    pub log_category: &'static str,
    pub label: &'static str,
    pub timeout: Duration,
    pub retry_interval: Duration,
    pub stale_after: Duration,
}

#[cfg(windows)]
fn create_exclusive_lock_file(path: &Path) -> std::io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(path)
}

#[cfg(not(windows))]
fn create_exclusive_lock_file(path: &Path) -> std::io::Result<fs::File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

/// Cross-process exclusive lock file (AetherDesk + AetherDLL).
///
/// Acquired by creating `<state_path>` with its extension replaced by `.lock`
/// exclusively; released by closing
/// the handle (Windows `FILE_FLAG_DELETE_ON_CLOSE` deletes it on close; other
/// platforms unlink on drop). Locks older than `stale_after` are broken only
/// when `remove_file` succeeds (on Windows `share_mode(0)` prevents unlinking
/// a live holder).
pub struct ExclusiveFileLock {
    #[cfg(not(windows))]
    lock_path: PathBuf,
    _file: fs::File,
}

impl ExclusiveFileLock {
    pub fn acquire(state_path: &Path, cfg: ExclusiveLockConfig) -> Result<Self, String> {
        let lock_path = state_path.with_extension("lock");
        if let Some(parent) = lock_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let deadline = Instant::now() + cfg.timeout;
        loop {
            match create_exclusive_lock_file(&lock_path) {
                Ok(file) => {
                    return Ok(Self {
                        #[cfg(not(windows))]
                        lock_path,
                        _file: file,
                    });
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::PermissionDenied
                    ) =>
                {
                    let stale = fs::metadata(&lock_path)
                        .and_then(|meta| meta.modified())
                        .ok()
                        .and_then(|modified| modified.elapsed().ok())
                        .map(|age| age > cfg.stale_after)
                        .unwrap_or(false);
                    if stale && fs::remove_file(&lock_path).is_ok() {
                        crate::desk_log_warn!(
                            cfg.log_category,
                            "Broke stale {} lock path={}",
                            cfg.label,
                            lock_path.display()
                        );
                        continue;
                    }
                    if Instant::now() >= deadline {
                        crate::desk_log_error!(
                            cfg.log_category,
                            "Timed out waiting for {} lock ({}s) path={}",
                            cfg.label,
                            cfg.timeout.as_secs(),
                            lock_path.display()
                        );
                        return Err(format!(
                            "Timed out waiting for {} lock ({}s): {}",
                            cfg.label,
                            cfg.timeout.as_secs(),
                            lock_path.display()
                        ));
                    }
                    std::thread::sleep(cfg.retry_interval);
                }
                Err(error) => {
                    return Err(format!(
                        "Could not open {} lock {}: {error}",
                        cfg.label,
                        lock_path.display()
                    ));
                }
            }
        }
    }
}

#[cfg(not(windows))]
impl Drop for ExclusiveFileLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.lock_path);
    }
}

/// Copies an unreadable or corrupt state file to `<path>.corrupt-<epoch>` for
/// forensics. Best-effort by design.
pub fn quarantine_corrupt_file(path: &Path, log_category: &str, label: &str) {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let mut backup = path.as_os_str().to_os_string();
    backup.push(format!(".corrupt-{ts}"));
    let backup_path = PathBuf::from(backup);
    match fs::copy(path, &backup_path) {
        Ok(_) => crate::desk_log_warn!(
            log_category,
            "Preserved corrupt {} backup={}",
            label,
            backup_path.display()
        ),
        Err(error) => crate::desk_log_warn!(
            log_category,
            "Could not copy corrupt {} path={} backup={}: {}",
            label,
            path.display(),
            backup_path.display(),
            error
        ),
    }
}

/// Advisory lock shared by cooperating Desk processes. The OS releases it
/// on crash; the small sidecar may remain and is NOT a stale-lock sentinel.
pub fn lock(path: &Path) -> Result<std::fs::File, String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| format!("Cannot open state lock {}: {e}", path.display()))?;
    file.lock()
        .map_err(|e| format!("Cannot lock state {}: {e}", path.display()))?;
    Ok(file)
}

pub fn write_if_unchanged(path: &Path, expected: &[u8], bytes: &[u8]) -> Result<(), String> {
    if fs::read(path).map_err(|e| format!("Cannot recheck {}: {e}", path.display()))? != expected {
        crate::desk_log_warn!(
            "mutations",
            "External file conflict at {}; publication refused",
            path.display()
        );
        return Err(DeskError::coded(
            codes::GAME_STATE_CONFLICT,
            format_args!("{} changed externally; retry", path.display()),
        ));
    }
    write_atomic(path, bytes)
}

/// Reserve a directory for ONE operation, including same-app runs on another
/// root. Never reuse a stale directory from an interrupted operation.
pub fn create_staging(parent: &Path, prefix: &str) -> Result<std::path::PathBuf, String> {
    fs::create_dir_all(parent).map_err(|e| format!("Staging parent: {e}"))?;
    loop {
        let path = parent.join(format!(
            "{prefix}_{}_{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Cannot reserve staging directory: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replaces_existing_and_cleans_temporary_on_failure() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("state");
        write_atomic(&p, b"old").unwrap();
        write_atomic(&p, b"new").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"new");
        let dir = d.path().join("directory");
        fs::create_dir(&dir).unwrap();
        assert!(write_atomic(&dir, b"bad").is_err());
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 2);
    }
    #[test]
    fn stale_snapshot_is_not_published_and_staging_is_unique() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("lua");
        fs::write(&p, b"current").unwrap();
        assert!(write_if_unchanged(&p, b"old", b"replacement").is_err());
        assert_eq!(fs::read(&p).unwrap(), b"current");
        assert_ne!(
            create_staging(d.path(), "test").unwrap(),
            create_staging(d.path(), "test").unwrap()
        );
    }
}
