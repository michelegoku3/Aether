//! Portable self-updater for AetherDesk.
//!
//! AetherDesk is distributed as a portable ZIP (no NSIS installer, no registry,
//! no Start Menu entries). Updating therefore cannot rely on `tauri-plugin-updater`
//! (which drives an NSIS installer). Instead the app downloads the latest portable
//! ZIP from a GitHub release, extracts it next to the running binary, and swaps
//! the files in place.
//!
//! # Why a copy of the binary is used as the "updater"
//!
//! A running `.exe` cannot be overwritten on Windows, so the in-place swap must
//! happen in a process that is *not* the one being replaced. To keep the whole
//! update logic inside this crate (DRY, one source of truth) and to avoid fragile
//! shell/batch escaping, we:
//!
//! 1. download + extract the new ZIP into a staging folder ([`prepare_update`]);
//! 2. copy the *current* `AetherDesk.exe` into a fresh per-run directory inside
//!    the update workdir and launch that copy with
//!    `--apply-update <staging> <install_root>` ([`schedule_restart`]);
//! 3. exit the running instance (freeing the original exe file lock).
//!
//! The copy (running from the per-run temp directory) then waits for the
//! original exe to be unlocked, swaps the files in, cleans up and relaunches
//! `AetherDesk.exe`.
//!
//! # Safety invariants
//! - `AetherData` (user config, themes, wallpapers, backups) is **never** touched:
//!   the release ZIP does not contain it, and the swap skips it explicitly.
//! - Extraction uses `enclosed_name()` to prevent path-traversal from a malicious
//!   ZIP (defense in depth, even though releases come only from the private repo).
//! - The updater copy lives in a directory claimed with an exclusive
//!   `create_dir`, and its SHA-256 is compared against the running exe right
//!   before it is spawned, so a file swapped into the workdir between staging
//!   and spawn is never executed.

use crate::core::paths::LocalAppPaths;
use crate::updater::github::{GithubRelease, GithubReleaseManager};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

/// Reuse the single SHA-256 implementation the uninstaller already relies on.
pub(crate) use super::desk_uninstall::hash_file;
pub use super::desk_uninstall::{run_uninstall, schedule_uninstall};

/// Age after which a per-run updater directory is considered abandoned.
const STAGED_UPDATER_MAX_AGE: Duration = Duration::from_secs(60 * 60);

/// Distinguishes staging directories created within the same process.
static STAGE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Holds the single global operation slot for an AetherDesk update or restore
/// and releases it on drop, so every return path — including a cancelled
/// command or a panic — frees it.
pub(crate) struct UpdateSlot(#[allow(dead_code)] crate::core::op_gate::GlobalOpGuard<'static>);

/// Claims the global operation gate for an AetherDesk update or restore.
pub(crate) fn claim_update_slot_for(caller: &'static str) -> Result<UpdateSlot, String> {
    crate::core::op_gate::try_acquire(crate::core::op_gate::GlobalOp::DeskUpdate, caller)
        .map(UpdateSlot)
}

/// Claims the update slot, returning `None` when any global operation is active.
#[cfg(test)]
pub(crate) fn claim_update_slot() -> Option<UpdateSlot> {
    claim_update_slot_for("claim_update_slot").ok()
}

/// Name of the executable copy inside a per-run directory.
const UPDATER_COPY_NAME: &str = "aether_updater.exe";

/// Phases reported on `desk-update://progress`, in the order the user sees them.
///
/// `LookingUp` covers both the release lookup and the "is it newer" gate: they
/// are network calls, and a silent release lookup looks exactly like a hung
/// updater.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdatePhase {
    LookingUp,
    Downloading,
    Extracting,
    Staging,
    Restarting,
}

impl UpdatePhase {
    /// Value of the payload's `phase` field; mirrors `DeskUpdatePhase` in
    /// `src/constants/updates.ts`.
    pub fn wire_name(self) -> &'static str {
        match self {
            UpdatePhase::LookingUp => "looking-up",
            UpdatePhase::Downloading => "downloading",
            UpdatePhase::Extracting => "extracting",
            UpdatePhase::Staging => "staging",
            UpdatePhase::Restarting => "restarting",
        }
    }
}

/// Progress sink `(phase, bytes_received, total_bytes)` shared by the staging
/// routines. `Send` because the Tauri command that drives them must produce a
/// `Send` future.
pub type UpdateProgressSink<'a> = &'a mut (dyn FnMut(UpdatePhase, u64, Option<u64>) + Send);

/// A fully staged update, ready to be applied after the current instance exits.
pub struct PreparedUpdate {
    /// Directory that directly contains the extracted `AetherDesk.exe`.
    pub app_root: PathBuf,
    /// The live install directory (`LocalAppPaths::install_root()`).
    pub install_root: PathBuf,
}

/// Root of every temporary artifact produced during an update.
fn update_workdir() -> PathBuf {
    LocalAppPaths::temp_dir().join("desk_update")
}

/// Downloads and extracts the latest portable ZIP into the staging folder.
///
/// Update-source selection:
///   - If testing releases are enabled, the *test* desk release (`tdesk-*`)
///     takes priority and is staged whenever present (presence = update).
///   - Otherwise the latest *stable* desk release (`desk-*`) is used, gated on
///     its version being newer than the installed one.
///
/// Returns `Ok(None)` when no update applies, `Ok(Some(...))` once a new build
/// is fully staged. Real failures return `Err`. If the caller receives
/// `Some(...)` it must call [`schedule_restart`] and then exit the running
/// instance so the swap can proceed.
pub async fn prepare_update(
    app: &tauri::AppHandle,
    progress: UpdateProgressSink<'_>,
) -> Result<Option<PreparedUpdate>, String> {
    let current_version = app.package_info().version.to_string();
    let manager = GithubReleaseManager::new();
    progress(UpdatePhase::LookingUp, 0, None);

    // Testing updates take priority when enabled. Their version is gated by
    // `latest_is_newer_than`, exactly like stable releases: if the test release
    // is not newer than installed, we return Ok(None) (up to date).
    let settings = crate::core::settings::load_settings(app);
    if settings.enable_test_updates {
        match manager.fetch_latest_desk_test_release("desk-install").await {
            Ok(release) => {
                if GithubReleaseManager::latest_is_newer_than(&current_version, &release.tag_name) {
                    crate::desk_log_info!(
                        "updater",
                        "AetherDesk test update available: {} (current: {})",
                        release.tag_name,
                        current_version
                    );
                    return prepare_from_release(&release, progress).await.map(Some);
                } else {
                    crate::desk_log_info!(
                        "updater",
                        "AetherDesk test release {} is not newer than installed version {}",
                        release.tag_name,
                        current_version
                    );
                    return Ok(None);
                }
            }
            Err(error) => {
                crate::desk_log_warn!(
                    "updater",
                    "AetherDesk test release lookup failed during install: {}",
                    error
                );
            }
        }
    }

    let release = manager.fetch_latest_desk_release("desk-install").await?;
    if !GithubReleaseManager::latest_is_newer_than(&current_version, &release.tag_name) {
        crate::desk_log_info!(
            "updater",
            "AetherDesk stable release {} is not newer than installed version {}",
            release.tag_name,
            current_version
        );
        return Ok(None);
    }

    crate::desk_log_info!(
        "updater",
        "AetherDesk stable update available: {} (current: {})",
        release.tag_name,
        current_version
    );
    prepare_from_release(&release, progress).await.map(Some)
}

/// Downloads and stages the latest STABLE AetherDesk release with no version
/// gate: used by "Restore" in the UI to leave the test channel for the stable
/// one. The caller restarts the process afterwards.
pub async fn prepare_stable_restore(
    progress: UpdateProgressSink<'_>,
) -> Result<Option<PreparedUpdate>, String> {
    let manager = GithubReleaseManager::new();
    progress(UpdatePhase::LookingUp, 0, None);
    let release = manager
        .fetch_latest_desk_release("desk-restore-stable")
        .await?;
    crate::desk_log_info!(
        "updater",
        "Restoring latest stable AetherDesk release: {} (leaving test channel)",
        release.tag_name
    );
    prepare_from_release(&release, progress).await.map(Some)
}

/// Downloads and extracts a given desk release's portable ZIP into staging.
async fn prepare_from_release(
    release: &GithubRelease,
    progress: UpdateProgressSink<'_>,
) -> Result<PreparedUpdate, String> {
    let asset = GithubReleaseManager::find_desk_zip_asset(release)?;
    crate::desk_log_info!(
        "updater",
        "Staging AetherDesk {} from {} ({})",
        release.tag_name,
        asset.browser_download_url,
        asset.name
    );
    let workdir = update_workdir();
    fs::create_dir_all(&workdir)
        .map_err(|e| format!("Failed to create update workdir {}: {e}", workdir.display()))?;

    let zip_path = workdir.join("aetherdesk_update.zip");
    // The download reports its own ticks; `prepare_update` starts the phase so a
    // server without Content-Length still shows the download running.
    progress(UpdatePhase::Downloading, 0, None);
    download_zip(
        &asset.browser_download_url,
        &zip_path,
        &mut |received, total| progress(UpdatePhase::Downloading, received, total),
    )
    .await?;

    crate::updater::github::verify_file_sha256(
        &zip_path,
        asset.digest.as_deref(),
        &format!("AetherDesk {}", release.tag_name),
    )?;

    let staging = workdir.join("staging");
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging)
        .map_err(|e| format!("Failed to create staging dir {}: {e}", staging.display()))?;

    progress(UpdatePhase::Extracting, 0, None);
    let app_root = extract_zip(&zip_path, &staging)?;
    crate::updater::github::verify_binary_pe_version_matches_tag(
        &app_root.join("AetherDesk.exe"),
        &release.tag_name,
        "AetherDesk.exe",
    )?;

    Ok(PreparedUpdate {
        app_root,
        install_root: LocalAppPaths::install_root(),
    })
}

/// Spawns a copy of the current exe that will perform the swap, then must be
/// followed by exiting the running instance.
pub fn schedule_restart(update: &PreparedUpdate) -> Result<(), String> {
    // Refuse an invalid install root here, in the parent: the apply process
    // would only report the refusal on its stderr, after this instance has
    // already exited, so the user would see the app close without an
    // explanation.
    validate_install_root(&update.install_root)?;

    let current_exe =
        std::env::current_exe().map_err(|e| format!("Failed to resolve current exe: {e}"))?;

    let updater_path = stage_updater(&current_exe)?;

    // Re-check the copy on disk immediately before the spawn: staging and the
    // spawn are separate steps, so another writer at the same integrity level
    // could still have replaced the file in between.
    if let Err(error) = verify_staged_copy(&updater_path, &current_exe) {
        if let Some(staged_dir) = updater_path.parent() {
            let _ = fs::remove_dir_all(staged_dir);
        }
        return Err(error);
    }

    Command::new(&updater_path)
        .arg("--apply-update")
        .arg(update.app_root.to_string_lossy().as_ref())
        .arg(update.install_root.to_string_lossy().as_ref())
        .spawn()
        .map_err(|e| format!("Failed to launch updater: {e}"))?;

    Ok(())
}

/// Copies `exe` into a fresh `run-<pid>-<n>` directory of the update workdir and
/// returns the copy's path. The directory is created exclusively (`create_dir`
/// fails when it exists), so no other process can place a file at that name
/// beforehand, and the copy is verified before it is returned.
fn stage_updater(exe: &Path) -> Result<PathBuf, String> {
    let workdir = update_workdir();
    fs::create_dir_all(&workdir)
        .map_err(|e| format!("Failed to create update workdir {}: {e}", workdir.display()))?;

    let mut staged_dir = None;
    for _ in 0..1024 {
        let sequence = STAGE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let candidate = workdir.join(format!("run-{}-{sequence}", std::process::id()));
        match fs::create_dir(&candidate) {
            Ok(()) => {
                staged_dir = Some(candidate);
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!(
                    "Failed to create updater staging dir {}: {error}",
                    candidate.display()
                ))
            }
        }
    }
    let staged_dir = staged_dir.ok_or_else(|| {
        format!(
            "Failed to claim an updater staging dir under {}",
            workdir.display()
        )
    })?;

    let staged = staged_dir.join(UPDATER_COPY_NAME);
    if let Err(error) = fs::copy(exe, &staged) {
        let _ = fs::remove_dir_all(&staged_dir);
        return Err(format!("Failed to stage updater copy: {error}"));
    }

    if let Err(error) = verify_staged_copy(&staged, exe) {
        let _ = fs::remove_dir_all(&staged_dir);
        return Err(error);
    }

    Ok(staged)
}

/// Fails unless the staged copy is byte-identical (SHA-256) to the source exe.
fn verify_staged_copy(staged: &Path, source: &Path) -> Result<(), String> {
    let source_hash = hash_file(source)?;
    let staged_hash = hash_file(staged)?;
    if staged_hash != source_hash {
        return Err(format!(
            "Staged updater copy {} does not match the running executable",
            staged.display()
        ));
    }
    Ok(())
}

/// Test-only wrapper: stages a copy of the test binary with the same rules the
/// real self-update uses.
#[cfg(test)]
pub(crate) fn stage_updater_for_test() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("Failed to resolve current exe: {e}"))?;
    stage_updater(&exe)
}

/// Validates that `install_root` is the live AetherDesk installation before a
/// staged update is merged into it: absolute, free of links/reparse points, not
/// a protected user folder, and holding the same `AetherDesk.exe` as this helper.
pub fn validate_install_root(install_root: &Path) -> Result<PathBuf, String> {
    super::desk_uninstall::validate_target(install_root)
        .map_err(|error| format!("{}: {error}", install_root.display()))
}

/// How long the apply helper waits for the previous instance (or a scanner)
/// to release `AetherDesk.exe` before giving up and relaunching the old build.
const APPLY_WAIT_BUDGET: Duration = Duration::from_secs(60);

/// A failed apply: the message for the log, plus the exe that may be launched
/// afterwards. `None` means the root never validated, so nothing was written
/// and nothing may be started.
pub(crate) struct ApplyError {
    pub message: String,
    pub relaunch: Option<PathBuf>,
}

impl ApplyError {
    fn refused(message: String) -> Self {
        Self {
            message,
            relaunch: None,
        }
    }

    fn failed(message: String, exe: &Path) -> Self {
        Self {
            message,
            relaunch: Some(exe.to_path_buf()),
        }
    }
}

/// Applies a staged update and returns the exe to launch.
///
/// Runs as the `--apply-update` process (a copy of the binary living in the
/// temp folder), so it can replace the original exe. On a merge failure the
/// previously installed exe is put back and the staged tree is removed, so the
/// caller can relaunch a working build instead of leaving the user with no exe.
///
/// Only `AetherDesk.exe` is rolled back: files that the failed merge already
/// copied stay in place, so a partial merge can leave a newer tree under the
/// previous exe. Recovering from that needs a full backup of the install root,
/// which is a separate design.
pub(crate) fn apply_update(staging: &Path, install_root: &Path) -> Result<PathBuf, ApplyError> {
    // Validate before any side effect: a wrong or protected root must never be
    // written to, and the check needs the installed exe still in place.
    let install_root = validate_install_root(install_root).map_err(ApplyError::refused)?;
    let exe = install_root.join("AetherDesk.exe");
    let old = install_root.join("AetherDesk.exe.old");

    // Wait until the original exe is no longer locked by the exiting instance.
    wait_until_replaceable(&exe, APPLY_WAIT_BUDGET).map_err(|reason| {
        ApplyError::failed(format!("Cannot replace {}: {reason}", exe.display()), &exe)
    })?;

    // Rename the old exe so the new one can take its place. Failing here means
    // the folder is locked for good: stop before writing anything else.
    fs::rename(&exe, &old).map_err(|e| {
        ApplyError::failed(
            format!("Failed to move the installed {} aside: {e}", exe.display()),
            &exe,
        )
    })?;

    // Merge staging into the install root, never touching AetherData.
    if let Err(error) = merge_tree(staging, &install_root) {
        // Roll the exe back: the log line that follows names what happened, and
        // `run_apply_update` relaunches this path.
        if let Err(restore_error) = fs::rename(&old, &exe) {
            crate::desk_log_error!(
                "updater",
                "Could not put {} back ({}); the previous build is at {}",
                exe.display(),
                restore_error,
                old.display()
            );
        }
        let _ = fs::remove_dir_all(staging);
        return Err(ApplyError::failed(error, &exe));
    }

    // Cleanup staging and the downloaded zip. The per-run directory holding the
    // currently running updater copy stays until `cleanup_stale_artifacts` ages
    // it out, because Windows cannot delete a running exe.
    let _ = fs::remove_file(old);
    let _ = fs::remove_dir_all(staging);
    let _ = fs::remove_file(update_workdir().join("aetherdesk_update.zip"));

    Ok(exe)
}

/// Runs as the `--apply-update` process: applies the update and relaunches
/// whichever build is now on disk, then exits with the helper's status code.
pub fn run_apply_update(staging: &Path, install_root: &Path) -> i32 {
    match apply_update(staging, install_root) {
        Ok(exe) => {
            crate::desk_log_info!("updater", "Update applied; relaunching {}", exe.display());
            if let Err(error) = Command::new(&exe).spawn() {
                crate::desk_log_error!(
                    "updater",
                    "Update applied but failed to relaunch {}: {}",
                    exe.display(),
                    error
                );
                return 1;
            }
            0
        }
        Err(failure) => {
            match failure.relaunch {
                // A refused root is not ours: never start whatever exe it holds.
                None => crate::desk_log_error!(
                    "updater",
                    "Update failed: {}; nothing was launched",
                    failure.message
                ),
                Some(exe) => relaunch_after_failure(&exe, &failure.message),
            }
            1
        }
    }
}

/// Puts the app back on screen after a failed swap.
///
/// The exe is the one in the validated install root: the rollback restored the
/// previous build there, or — when the rollback itself failed — the half-merged
/// new one. Launching it is better than the app vanishing, and the log says
/// whether it started.
fn relaunch_after_failure(exe: &Path, error: &str) {
    match Command::new(exe).spawn() {
        Ok(_) => crate::desk_log_warn!(
            "updater",
            "Update failed: {}; relaunched {}",
            error,
            exe.display()
        ),
        Err(spawn_error) => crate::desk_log_error!(
            "updater",
            "Update failed: {}; could not relaunch {}: {}",
            error,
            exe.display(),
            spawn_error
        ),
    }
}

/// Removes leftovers from a previous, possibly interrupted self-update: the
/// downloaded ZIP, the extraction staging and abandoned per-run updater
/// directories. Safe to call on normal app startup.
///
/// Per-run directories are age-based only: a directory whose updater is still
/// running cannot be deleted on Windows, and deleting a fresh one would race a
/// spawn that is about to happen. An hour is far longer than any apply takes.
pub fn cleanup_stale_artifacts() {
    let workdir = update_workdir();
    let now = SystemTime::now();

    if let Ok(entries) = fs::read_dir(&workdir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let is_run_dir = name
                .to_str()
                .is_some_and(|name| name.starts_with("run-") && entry.path().is_dir());
            if is_run_dir {
                let abandoned = entry
                    .metadata()
                    .and_then(|metadata| metadata.modified())
                    .map(|modified| {
                        now.duration_since(modified)
                            .is_ok_and(|age| age > STAGED_UPDATER_MAX_AGE)
                    })
                    .unwrap_or(false);
                if abandoned {
                    let _ = fs::remove_dir_all(entry.path());
                }
            }
        }
    }

    // Download/extract artifacts are never in use at startup: the apply process
    // removes them itself once it succeeds. The updater copy lives only inside a
    // run directory, so a copy at the workdir root cannot belong to this flow.
    let _ = fs::remove_dir_all(workdir.join("staging"));
    let _ = fs::remove_file(workdir.join("aetherdesk_update.zip"));
    // A download interrupted between create and rename leaves the temp file.
    let _ = fs::remove_file(workdir.join("aetherdesk_update.tmp"));
    let _ = fs::remove_file(workdir.join(UPDATER_COPY_NAME));
}

/// Waits until `path` can be renamed, so the swap can start.
///
/// Windows keeps the exe locked until the last handle closes: the previous
/// instance has just called `exit(0)`, a virus scanner may still be reading it,
/// and a second instance may be starting. Waiting is right; waiting silently
/// for an unbounded time is not, hence the budget and the periodic log line.
/// The error names the real cause, so the caller never reports a timeout for a
/// probe that failed immediately.
pub(crate) fn wait_until_replaceable(path: &Path, budget: Duration) -> Result<(), String> {
    let probe = path.with_extension("exe.lock");
    let started = Instant::now();
    let mut last_report = Duration::ZERO;
    loop {
        match fs::rename(path, &probe) {
            Ok(()) => match fs::rename(&probe, path) {
                Ok(()) => return Ok(()),
                // The probe could not go back: the path is free but the exe is
                // not where the caller expects. Failing here leaves the exe at
                // `probe`, which the log names.
                Err(error) => {
                    let reason = format!(
                        "the lock probe on {} could not be undone ({error}); the exe is at {}",
                        path.display(),
                        probe.display()
                    );
                    crate::desk_log_error!("updater", "{}", reason);
                    return Err(reason);
                }
            },
            Err(error) if started.elapsed() >= budget => {
                let reason = format!("still locked after {}s ({error})", budget.as_secs());
                crate::desk_log_error!("updater", "Giving up on {}: {}", path.display(), reason);
                return Err(reason);
            }
            Err(error) => {
                let elapsed = started.elapsed();
                if elapsed.saturating_sub(last_report) >= Duration::from_secs(5) {
                    last_report = elapsed;
                    crate::desk_log_warn!(
                        "updater",
                        "Still waiting for {} to unlock after {:?}: {}",
                        path.display(),
                        elapsed,
                        error
                    );
                }
                thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

/// Downloads `url` into `dest_path`, streaming to a temp file beside it and
/// reporting the bytes received so the UI can show progress.
///
/// `on_progress(received, total)` runs once per chunk; `total` comes from
/// Content-Length and is `None` when the server does not send one. Nothing is
/// published at `dest_path` unless the whole body arrived.
pub(crate) async fn download_zip(
    url: &str,
    dest_path: &Path,
    on_progress: &mut (dyn FnMut(u64, Option<u64>) + Send),
) -> Result<(), String> {
    crate::desk_log_info!("updater", "Downloading AetherDesk zip from {}", url);
    let response = crate::updater::http::update_client()
        .get(url)
        .send()
        .await
        .map_err(|e| {
            crate::desk_log_error!("updater", "AetherDesk download network error: {e}");
            format!("Failed to reach download server: {e}")
        })?;

    crate::desk_log_info!("updater", "AetherDesk download HTTP {}", response.status());
    if !response.status().is_success() {
        crate::desk_log_error!(
            "updater",
            "AetherDesk download failed: HTTP {} from {}",
            response.status(),
            url
        );
        return Err(format!(
            "Download server returned HTTP error: {}",
            response.status()
        ));
    }

    // A captive portal or a rate-limit page answers 200 with HTML. Writing it as
    // a ZIP only moves the failure to extraction, with a message nobody can act
    // on.
    if let Some(content_type) = response.headers().get(reqwest::header::CONTENT_TYPE) {
        let value = content_type
            .to_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if value.starts_with("text/html") {
            crate::desk_log_error!("updater", "AetherDesk download returned HTML from {}", url);
            return Err(format!(
                "Download server returned a web page, not an update ZIP ({value}). \
                 The release asset may be unavailable or behind a captive portal."
            ));
        }
    }

    let total = response.content_length();
    let temp_path = dest_path.with_extension("tmp");
    if let Err(error) = stream_body(response, &temp_path, total, on_progress).await {
        let _ = tokio::fs::remove_file(&temp_path).await;
        return Err(error);
    }

    if let Err(error) = tokio::fs::rename(&temp_path, dest_path).await {
        let _ = tokio::fs::remove_file(&temp_path).await;
        return Err(format!("Failed to finalize update ZIP: {error}"));
    }
    Ok(())
}

/// Writes the response body to `temp_path` chunk by chunk.
async fn stream_body(
    mut response: reqwest::Response,
    temp_path: &Path,
    total: Option<u64>,
    on_progress: &mut (dyn FnMut(u64, Option<u64>) + Send),
) -> Result<(), String> {
    use tokio::io::AsyncWriteExt;

    let mut file = tokio::fs::File::create(temp_path)
        .await
        .map_err(|e| format!("Failed to write update ZIP {}: {e}", temp_path.display()))?;

    let mut received: u64 = 0;
    loop {
        let chunk = response.chunk().await.map_err(|e| {
            crate::desk_log_error!("updater", "AetherDesk download body error: {e}");
            format!("Failed to read downloaded bytes: {e}")
        })?;
        let Some(chunk) = chunk else { break };
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("Failed to write update ZIP: {e}"))?;
        received += chunk.len() as u64;
        on_progress(received, total);
    }

    file.sync_all()
        .await
        .map_err(|e| format!("Failed to flush update ZIP: {e}"))?;
    crate::desk_log_info!("updater", "AetherDesk zip size={} bytes", received);
    Ok(())
}

/// Extracts `zip_path` into `dest_dir` safely and returns the *app root*: the
/// directory that contains `AetherDesk.exe` directly (handles a possible
/// top-level folder inside the ZIP).
fn extract_zip(zip_path: &Path, dest_dir: &Path) -> Result<PathBuf, String> {
    crate::util::fs::extract_zip_enclosed(zip_path, dest_dir)?;

    locate_app_root(dest_dir).ok_or_else(|| {
        format!(
            "Extracted ZIP does not contain AetherDesk.exe under {}",
            dest_dir.display()
        )
    })
}

/// Finds the directory (at most one level deep) that directly holds `AetherDesk.exe`.
fn locate_app_root(dest_dir: &Path) -> Option<PathBuf> {
    if dest_dir.join("AetherDesk.exe").is_file() {
        return Some(dest_dir.to_path_buf());
    }
    if let Ok(entries) = fs::read_dir(dest_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && path.join("AetherDesk.exe").is_file() {
                return Some(path);
            }
        }
    }
    None
}

/// Recursively merges `src` into `dst`, copying files and dirs, skipping the
/// user data folder (`AetherData`) so it can never be overwritten.
fn merge_tree(src: &Path, dst: &Path) -> Result<(), String> {
    for entry in fs::read_dir(src).map_err(|e| format!("read {}: {e}", src.display()))? {
        let entry = entry.map_err(|e| format!("entry in {}: {e}", src.display()))?;
        let name = entry.file_name();
        // Guard: never touch user data.
        if name.eq_ignore_ascii_case("AetherData") {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        if from.is_dir() {
            fs::create_dir_all(&to).map_err(|e| format!("create {}: {e}", to.display()))?;
            merge_tree(&from, &to)?;
        } else {
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("create {}: {e}", parent.display()))?;
            }
            fs::copy(&from, &to)
                .map_err(|e| format!("copy {} -> {}: {e}", from.display(), to.display()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claim_update_slot_blocked_while_steam_sync_is_active() {
        let _serial = crate::core::op_gate::TEST_GLOBAL_OP_SERIAL
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _steam_guard = crate::steam::downgrade::DowngradeGuard::try_acquire()
            .expect("steam sync guard should acquire when idle");
        assert!(
            claim_update_slot().is_none(),
            "Desk update slot must not be claimable while Steam sync is active"
        );
    }
}
