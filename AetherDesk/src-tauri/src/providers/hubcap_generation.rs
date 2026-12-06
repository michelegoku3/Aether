//! Authenticated Hubcap generation scheduling.
//!
//! This module owns the shared quota and deduplication policy. It never logs
//! API keys, never requests a manifest that already exists locally (the
//! caller performs the exact local check), and coalesces identical concurrent
//! generation requests so one user action cannot spend the same quota twice.
//!
//! The daily budget lives in ONE file —
//! `<AetherData>\state\hubcap_generation_quota.json` — shared with AetherDLL,
//! which generates manifests on demand inside Steam. Both processes run every
//! read-modify-write cycle while holding a sibling `.lock` file, so the
//! counters stay consistent regardless of who writes;
//! `AetherDLL/AetherCore/network/HubcapQuota.cpp` is the C++ twin of this
//! protocol. Two budgets exist (game 1500/day, Workshop 500/day) and both
//! reset at fixed midnight EST, matching the provider's reset.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex, Notify, Semaphore};

/// Cached `/user/stats` answer keyed by credential (different key, different
/// account: never reuse across keys). Lives here — next to the quota it
/// shadows — instead of the command layer, so successful generations can
/// invalidate it without a layer inversion (providers never call commands).
#[derive(Debug, Clone)]
pub(crate) struct UsageSnapshot {
    pub api_key: String,
    pub fetched: Instant,
    pub payload: serde_json::Value,
}

/// Cache decision, kept pure so it can be tested without a network.
pub(crate) fn usage_snapshot_is_fresh(
    snapshot: &UsageSnapshot,
    api_key: &str,
    now: Instant,
    ttl: Duration,
) -> bool {
    snapshot.api_key == api_key && now.saturating_duration_since(snapshot.fetched) < ttl
}

pub(crate) fn usage_snapshot_slot() -> &'static Mutex<Option<UsageSnapshot>> {
    static SLOT: OnceLock<Mutex<Option<UsageSnapshot>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// Drop the cached usage answer. Called after any successful provider
/// operation below: the provider-side counter moved, so the next
/// `get_hubcap_usage` must refetch instead of serving the up-to-60s-old
/// snapshot.
pub(crate) async fn invalidate_usage_snapshot() -> bool {
    let mut slot = usage_snapshot_slot().lock().await;
    let had_snapshot = slot.is_some();
    *slot = None;
    had_snapshot
}

/// Minimum spacing between logical generation operations. The generation
/// endpoint and its usage check are both provider traffic; serializing them
/// without a cadence still produces bursts when a DLC-heavy package finishes.
const GENERATION_MIN_INTERVAL: Duration = Duration::from_millis(750);

pub const MAX_GAME_GENERATIONS_PER_DAY: u32 = 1_500;
pub const MAX_WORKSHOP_GENERATIONS_PER_DAY: u32 = 500;
const EST_OFFSET_SECONDS: i64 = -5 * 60 * 60;

/// Cross-process lock parameters, mirrored by the DLL twin: the critical
/// section is a tiny read-modify-write, so a lock older than a few seconds
/// means its holder died without releasing.
const QUOTA_LOCK_STALE_AFTER: Duration = Duration::from_secs(5);
const QUOTA_LOCK_TIMEOUT: Duration = Duration::from_secs(10);
const QUOTA_LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(20);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GenerationKind {
    Game,
    Workshop,
}

/// Local quota accounting for one deduplicated provider operation.
#[derive(Debug, Clone, Copy)]
pub enum QuotaPolicy {
    /// Reserves one unit of the given daily generation budget (the shared
    /// quota file) and releases it when the operation fails.
    Generate(GenerationKind),
    /// No local generation budget: the operation consumes the provider's
    /// daily *manifest* quota, which the caller already checks against
    /// `/user/stats` before downloading. This mirrors the server-side
    /// buckets instead of double-counting package downloads as generations.
    ManifestDownload,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum GenerationKey {
    Single { depot_id: u32, manifest_id: u64 },
    AppBundle { app_id: u32, branch: String },
    Workshop { workshop_id: u64 },
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct PersistedQuota {
    /// Calendar date in fixed UTC-5 (EST), never the machine's local timezone.
    day: String,
    game_used: u32,
    workshop_used: u32,
}

struct QuotaReservation {
    kind: GenerationKind,
    quota_path: PathBuf,
    armed: bool,
}

impl QuotaReservation {
    fn new(kind: GenerationKind, quota_path: PathBuf) -> Self {
        Self {
            kind,
            quota_path,
            armed: true,
        }
    }

    fn commit(mut self) {
        self.armed = false;
    }

    async fn release(mut self) {
        self.armed = false;
        let path = self.quota_path.clone();
        let kind = self.kind;
        if let Err(error) =
            tauri::async_runtime::spawn_blocking(move || release_quota_at(&path, kind)).await
        {
            crate::desk_log_error!(
                "hubcap",
                "Quota release task failed kind={:?}: {}",
                kind,
                error
            );
        }
    }
}

impl Drop for QuotaReservation {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        let path = self.quota_path.clone();
        let kind = self.kind;
        crate::desk_log_warn!(
            "hubcap",
            "Quota reservation dropped before completion; releasing reserved unit kind={:?} path={}",
            kind,
            path.display()
        );
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(move || release_quota_at(&path, kind));
        } else {
            release_quota_at(&path, kind);
        }
    }
}

#[derive(Debug, Clone)]
struct CompletedRequest {
    result: Result<Arc<Vec<u8>>, String>,
}

#[derive(Default)]
struct InflightSlot {
    result: std::sync::Mutex<Option<CompletedRequest>>,
    notify: Notify,
}

#[derive(Default)]
struct GenerationState {
    inflight: std::sync::Mutex<HashMap<GenerationKey, Arc<InflightSlot>>>,
    last_generation_start: Mutex<Option<Instant>>,
}

/// Ensures every registered single-flight leader publishes an outcome, wakes
/// all waiters, and removes its map entry — even when the leader future is
/// cancelled or panics.
struct InflightLeaderGuard {
    shared: Arc<GenerationState>,
    key: GenerationKey,
    slot: Arc<InflightSlot>,
    completed: bool,
}

impl InflightLeaderGuard {
    fn publish_and_remove(&self, result: Result<Arc<Vec<u8>>, String>) {
        {
            let mut slot_result = self.slot.result.lock().unwrap_or_else(|e| e.into_inner());
            *slot_result = Some(CompletedRequest { result });
        }
        self.slot.notify.notify_waiters();
        let mut inflight = self
            .shared
            .inflight
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if inflight
            .get(&self.key)
            .is_some_and(|current| Arc::ptr_eq(current, &self.slot))
        {
            inflight.remove(&self.key);
        }
    }

    fn finish(mut self, result: Result<Arc<Vec<u8>>, String>) -> Result<Arc<Vec<u8>>, String> {
        self.completed = true;
        self.publish_and_remove(result.clone());
        result
    }
}

impl Drop for InflightLeaderGuard {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        crate::desk_log_warn!(
            "hubcap",
            "Generation leader dropped before completion; waking waiters and clearing inflight slot key={:?}",
            self.key
        );
        self.publish_and_remove(Err("Hubcap generation was cancelled.".to_string()));
    }
}

fn state() -> &'static Arc<GenerationState> {
    static STATE: OnceLock<Arc<GenerationState>> = OnceLock::new();
    STATE.get_or_init(|| Arc::new(GenerationState::default()))
}

/// Hubcap rate-limits the generation endpoints separately from the daily
/// quota. A process-wide gate prevents the Workshop worker, store actions,
/// and versioning from issuing concurrent usage checks/generations that would
/// turn one logical operation into a provider-side 429 burst.
fn generation_network_gate() -> &'static Semaphore {
    static GATE: OnceLock<Semaphore> = OnceLock::new();
    GATE.get_or_init(|| Semaphore::new(1))
}

fn quota_path() -> PathBuf {
    crate::core::paths::LocalAppPaths::state_dir().join("hubcap_generation_quota.json")
}

// ============================================================================
// Shared quota file (AetherDesk + AetherDLL)
// ============================================================================

/// Creates the lock file exclusively. On Windows the handle carries
/// `share_mode(0)` and `FILE_FLAG_DELETE_ON_CLOSE` (matching `HubcapQuota.cpp`):
/// no other process can unlink a live lock, and closing the handle — normally
/// or on a crash — removes the file automatically.
#[cfg(windows)]
fn create_lock_file(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(path)
}

#[cfg(not(windows))]
fn create_lock_file(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

/// Cross-process guard around the quota file (Desk + AetherDLL). Acquired by
/// creating the sibling `.lock` file exclusively; released by closing the
/// handle (Windows deletes it on close; other platforms remove it). A lock
/// older than `QUOTA_LOCK_STALE_AFTER` is treated as abandoned and broken —
/// a live holder's critical section lasts milliseconds, so this only fires
/// when the previous holder died.
struct QuotaFileGuard {
    /// Only needed where the lock file must be unlinked by hand. On Windows
    /// the `DELETE_ON_CLOSE` handle removes it when the file is closed, so the
    /// path is never read there and is not stored at all.
    #[cfg(not(windows))]
    lock_path: PathBuf,
    _file: std::fs::File,
}

impl QuotaFileGuard {
    fn acquire(quota_path: &Path) -> Result<Self, String> {
        let lock_path = quota_path.with_extension("lock");
        if let Some(parent) = lock_path.parent() {
            // The state directory may not exist on a fresh install yet.
            let _ = std::fs::create_dir_all(parent);
        }
        let deadline = Instant::now() + QUOTA_LOCK_TIMEOUT;
        loop {
            match create_lock_file(&lock_path) {
                Ok(file) => {
                    return Ok(Self {
                        #[cfg(not(windows))]
                        lock_path,
                        _file: file,
                    })
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::PermissionDenied
                    ) =>
                {
                    let stale = std::fs::metadata(&lock_path)
                        .and_then(|meta| meta.modified())
                        .ok()
                        .and_then(|modified| modified.elapsed().ok())
                        .map(|age| age > QUOTA_LOCK_STALE_AFTER)
                        .unwrap_or(false);
                    if stale {
                        // A live Windows holder opens the lock with share_mode(0),
                        // so `remove_file` only succeeds when the previous holder
                        // is gone. Never log or busy-spin when unlink fails.
                        if std::fs::remove_file(&lock_path).is_ok() {
                            crate::desk_log_warn!(
                                "hubcap",
                                "Broke stale Hubcap quota lock path={}",
                                lock_path.display()
                            );
                            continue;
                        }
                    }
                    if Instant::now() >= deadline {
                        crate::desk_log_error!(
                            "hubcap",
                            "Hubcap quota lock stayed busy for {}s path={}",
                            QUOTA_LOCK_TIMEOUT.as_secs(),
                            lock_path.display()
                        );
                        return Err(format!(
                            "Hubcap quota lock stayed busy for {}s: {}",
                            QUOTA_LOCK_TIMEOUT.as_secs(),
                            lock_path.display()
                        ));
                    }
                    std::thread::sleep(QUOTA_LOCK_RETRY_INTERVAL);
                }
                Err(error) => {
                    return Err(format!(
                        "Could not open Hubcap quota lock {}: {error}",
                        lock_path.display()
                    ));
                }
            }
        }
    }
}

impl Drop for QuotaFileGuard {
    fn drop(&mut self) {
        // Windows: the DELETE_ON_CLOSE handle removed the file when `_file`
        // closed. Other platforms remove it explicitly.
        #[cfg(not(windows))]
        let _ = std::fs::remove_file(&self.lock_path);
    }
}

/// Returns the fixed-EST calendar date for a Unix timestamp. This deliberately
/// does not use the host timezone or daylight-saving rules: the API contract
/// says the reset is midnight UTC-5.
fn est_day_from_unix(timestamp: i64) -> String {
    let days = (timestamp + EST_OFFSET_SECONDS).div_euclid(86_400);
    // Howard Hinnant's civil_from_days, with a Unix epoch offset.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 }.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096).div_euclid(365);
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2).div_euclid(153);
    let d = doy - (153 * mp + 2).div_euclid(5) + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02}")
}

pub(crate) fn current_est_day() -> String {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    est_day_from_unix(timestamp)
}

fn quota_limit(kind: GenerationKind) -> u32 {
    match kind {
        GenerationKind::Game => MAX_GAME_GENERATIONS_PER_DAY,
        GenerationKind::Workshop => MAX_WORKSHOP_GENERATIONS_PER_DAY,
    }
}

fn quota_label(kind: GenerationKind) -> &'static str {
    match kind {
        GenerationKind::Game => "game-manifest",
        GenerationKind::Workshop => "Workshop-manifest",
    }
}

fn quota_slot(quota: &mut PersistedQuota, kind: GenerationKind) -> &mut u32 {
    match kind {
        GenerationKind::Game => &mut quota.game_used,
        GenerationKind::Workshop => &mut quota.workshop_used,
    }
}

/// Preserves an unreadable or corrupt quota file as `<path>.corrupt-<epoch>`
/// for forensics before refusing generation. Best-effort by design.
fn preserve_corrupt_quota_copy(quota_path: &Path) {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let mut backup = quota_path.as_os_str().to_os_string();
    backup.push(format!(".corrupt-{ts}"));
    let backup_path = PathBuf::from(backup);
    match std::fs::copy(quota_path, &backup_path) {
        Ok(_) => crate::desk_log_warn!(
            "hubcap",
            "Preserved corrupt Hubcap quota file backup={}",
            backup_path.display()
        ),
        Err(error) => crate::desk_log_warn!(
            "hubcap",
            "Could not copy corrupt Hubcap quota file path={} backup={}: {}",
            quota_path.display(),
            backup_path.display(),
            error
        ),
    }
}

/// Reads the persisted quota, resetting it when the fixed-EST day rolled over.
///
/// Fail-closed by contract (§4, matching `HubcapQuota.cpp`): a missing file is
/// a fresh install (starts at zero), while a present file that cannot be read
/// or parsed is quarantined to `.corrupt-<epoch>` and returns `Err` instead of
/// resetting the daily budget.
fn read_quota(quota_path: &Path) -> Result<PersistedQuota, String> {
    let today = current_est_day();
    let fresh = || PersistedQuota {
        day: today.clone(),
        ..PersistedQuota::default()
    };
    let bytes = match std::fs::read(quota_path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(fresh()),
        Err(error) => {
            crate::desk_log_warn!(
                "hubcap",
                "Quota state unreadable path={}: {}",
                quota_path.display(),
                error
            );
            preserve_corrupt_quota_copy(quota_path);
            return Err(format!(
                "Hubcap quota state file is unreadable (see {}.corrupt-*): {error}",
                quota_path.display()
            ));
        }
    };
    match serde_json::from_slice::<PersistedQuota>(&bytes) {
        Ok(quota) if quota.day == today => Ok(quota),
        Ok(_) => Ok(fresh()),
        Err(error) => {
            crate::desk_log_warn!(
                "hubcap",
                "Quota state corrupt path={}: {}",
                quota_path.display(),
                error
            );
            preserve_corrupt_quota_copy(quota_path);
            Err(format!(
                "Hubcap quota state file is corrupt (see {}.corrupt-*): {error}",
                quota_path.display()
            ))
        }
    }
}

fn write_quota(quota_path: &Path, quota: &PersistedQuota) -> Result<(), String> {
    let bytes = serde_json::to_vec(quota)
        .map_err(|e| format!("Could not serialize Hubcap quota state: {e}"))?;
    crate::core::state_io::write_atomic(quota_path, &bytes)
        .map_err(|e| format!("Could not commit Hubcap quota state: {e}"))
}

/// Blocking reserve: one read-modify-write cycle under the cross-process
/// lock. `Err` means the budget is exhausted OR the shared state is
/// unavailable/corrupt — both block generation.
pub(crate) fn reserve_quota_at(quota_path: &Path, kind: GenerationKind) -> Result<(), String> {
    let _guard = QuotaFileGuard::acquire(quota_path)?;
    let mut quota = read_quota(quota_path)?;
    let used = *quota_slot(&mut quota, kind);
    let limit = quota_limit(kind);
    crate::desk_log_debug!(
        "hubcap",
        "Quota check kind={:?} day={} used={} limit={} remaining={}",
        kind,
        quota.day,
        used,
        limit,
        limit.saturating_sub(used)
    );
    if used >= limit {
        crate::desk_log_warn!(
            "hubcap",
            "Quota exhausted kind={:?} day={} used={} limit={}",
            kind,
            quota.day,
            used,
            limit
        );
        return Err(format!(
            "Hubcap daily {} generation limit reached ({limit}; resets at midnight EST).",
            quota_label(kind)
        ));
    }
    *quota_slot(&mut quota, kind) = used + 1;
    write_quota(quota_path, &quota)?;
    crate::desk_log_info!(
        "hubcap",
        "Quota reserved kind={:?} day={} used={} remaining={}",
        kind,
        quota.day,
        used + 1,
        limit.saturating_sub(used + 1)
    );
    Ok(())
}

/// Blocking release: returns one reserved unit (best effort, never fails the
/// caller — a lost unit only under-counts).
pub(crate) fn release_quota_at(quota_path: &Path, kind: GenerationKind) {
    let guard = match QuotaFileGuard::acquire(quota_path) {
        Ok(guard) => guard,
        Err(error) => {
            crate::desk_log_error!(
                "hubcap",
                "Quota release could not acquire the lock kind={:?}: {}",
                kind,
                error
            );
            return;
        }
    };
    let mut quota = match read_quota(quota_path) {
        Ok(quota) => quota,
        Err(error) => {
            crate::desk_log_warn!(
                "hubcap",
                "Quota release skipped because state is unreadable kind={:?}: {}",
                kind,
                error
            );
            return;
        }
    };
    let used = *quota_slot(&mut quota, kind);
    *quota_slot(&mut quota, kind) = used.saturating_sub(1);
    if let Err(error) = write_quota(quota_path, &quota) {
        crate::desk_log_error!(
            "hubcap",
            "Quota release persistence failed kind={:?}: {}",
            kind,
            error
        );
    } else {
        crate::desk_log_info!(
            "hubcap",
            "Quota released kind={:?} day={} game_used={} workshop_used={}",
            kind,
            quota.day,
            quota.game_used,
            quota.workshop_used
        );
    }
    drop(guard);
}

/// Reserves one unit of the shared daily budget (see `reserve_quota_at`).
/// Runs on the blocking pool: the lock loop may sleep while contending with
/// AetherDLL.
async fn reserve(kind: GenerationKind) -> Result<QuotaReservation, String> {
    let path = quota_path();
    let reserve_path = path.clone();
    let reserved =
        tauri::async_runtime::spawn_blocking(move || reserve_quota_at(&reserve_path, kind))
            .await
            .map_err(|error| format!("Hubcap quota reservation task failed: {error}"))?;
    reserved.map(|_| QuotaReservation::new(kind, path))
}

async fn wait_for_generation_cadence() {
    let shared = state();
    let mut last = shared.last_generation_start.lock().await;
    if let Some(previous) = *last {
        let elapsed = previous.elapsed();
        if elapsed < GENERATION_MIN_INTERVAL {
            tokio::time::sleep(GENERATION_MIN_INTERVAL - elapsed).await;
        }
    }
    *last = Some(Instant::now());
}

/// Outcome of the budget step: either generation may proceed (with an owned
/// reservation to release on failure, or no budget needed at all), or the
/// request is rejected before any network traffic.
enum Budget {
    Allowed(Option<QuotaReservation>),
    Rejected(String),
}

/// Process-wide request scheduler. `fetch` runs exactly once for a key, while
/// all other callers wait for and receive the same result. Depending on
/// `policy` the leader also holds one unit of the shared daily budget for the
/// duration of the request.
pub async fn deduplicated_generation<F, Fut>(
    key: GenerationKey,
    policy: QuotaPolicy,
    fetch: F,
) -> Result<Arc<Vec<u8>>, String>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<Vec<u8>, String>>,
{
    let shared = state();
    let (slot, leader_guard) = {
        let mut inflight = shared.inflight.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = inflight.get(&key) {
            crate::desk_log_debug!(
                "hubcap",
                "Generation deduplicated waiter policy={:?} key={:?}",
                policy,
                key
            );
            (Arc::clone(slot), None)
        } else {
            let slot = Arc::new(InflightSlot::default());
            inflight.insert(key.clone(), Arc::clone(&slot));
            crate::desk_log_debug!(
                "hubcap",
                "Generation registered leader policy={:?} key={:?}",
                policy,
                key
            );
            let guard = InflightLeaderGuard {
                shared: Arc::clone(shared),
                key: key.clone(),
                slot: Arc::clone(&slot),
                completed: false,
            };
            (slot, Some(guard))
        }
    };

    let Some(leader_guard) = leader_guard else {
        loop {
            // Register with `Notify` before inspecting `slot.result` so a
            // leader finishing between the check and `.await` cannot cause a
            // lost wakeup.
            let notified = slot.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let completed = slot
                .result
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(completed) = completed {
                crate::desk_log_debug!(
                    "hubcap",
                    "Generation deduplicated waiter completed policy={:?} key={:?} success={}",
                    policy,
                    key,
                    completed.result.is_ok()
                );
                return completed.result;
            }
            notified.await;
        }
    };

    let budget = match policy {
        QuotaPolicy::ManifestDownload => Budget::Allowed(None),
        QuotaPolicy::Generate(kind) => match reserve(kind).await {
            Ok(reservation) => Budget::Allowed(Some(reservation)),
            Err(error) => {
                crate::desk_log_warn!(
                    "hubcap",
                    "Generation reservation rejected kind={:?} key={:?}: {}",
                    kind,
                    key,
                    error
                );
                Budget::Rejected(error)
            }
        },
    };

    let result: Result<Arc<Vec<u8>>, String> = match budget {
        Budget::Rejected(error) => Err(error),
        Budget::Allowed(reservation) => {
            crate::desk_log_debug!(
                "hubcap",
                "Generation waiting for network gate policy={:?} key={:?}",
                policy,
                key
            );
            let result = match generation_network_gate().acquire().await {
                Ok(_permit) => {
                    crate::desk_log_debug!(
                        "hubcap",
                        "Generation network gate acquired policy={:?} key={:?}",
                        policy,
                        key
                    );
                    wait_for_generation_cadence().await;
                    fetch().await
                }
                Err(error) => Err(format!("Hubcap generation scheduler unavailable: {error}")),
            };
            match (&result, reservation) {
                (Ok(_), Some(reservation)) => reservation.commit(),
                (Err(_), Some(reservation)) => reservation.release().await,
                (_, None) => {}
            }
            crate::desk_log_info!(
                "hubcap",
                "Generation leader completed policy={:?} key={:?} success={}",
                policy,
                key,
                result.is_ok()
            );
            if result.is_ok() {
                invalidate_usage_snapshot().await;
            }
            result.map(Arc::new)
        }
    };

    leader_guard.finish(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_est_midnight_is_used() {
        // 2024-01-02 04:59 UTC is still 2024-01-01 at UTC-5.
        assert_eq!(est_day_from_unix(1_704_171_540), "2024-01-01");
        // 05:00 UTC crosses the fixed EST midnight.
        assert_eq!(est_day_from_unix(1_704_172_800), "2024-01-02");
    }

    #[test]
    fn key_shapes_are_distinct() {
        assert_ne!(
            GenerationKey::Single {
                depot_id: 1,
                manifest_id: 2
            },
            GenerationKey::Workshop { workshop_id: 2 }
        );
    }

    #[test]
    fn usage_snapshot_invalidation_forces_refetch() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            *usage_snapshot_slot().lock().await = Some(UsageSnapshot {
                api_key: "key-a".to_string(),
                fetched: Instant::now(),
                payload: serde_json::json!({ "usage": 7, "limit": 25 }),
            });
            assert!(usage_snapshot_slot().lock().await.is_some());
            assert!(invalidate_usage_snapshot().await);
            assert!(usage_snapshot_slot().lock().await.is_none());
            assert!(!invalidate_usage_snapshot().await);
        });
    }

    #[test]
    fn cancelled_leader_unblocks_waiter_and_clears_inflight_slot() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let key = GenerationKey::Single {
                depot_id: 999_101,
                manifest_id: 42,
            };
            let leader_entered = Arc::new(Notify::new());
            let leader_entered_clone = Arc::clone(&leader_entered);
            let key_leader = key.clone();

            let leader_handle = tokio::spawn(async move {
                deduplicated_generation(key_leader, QuotaPolicy::ManifestDownload, || async move {
                    leader_entered_clone.notify_one();
                    std::future::pending::<Result<Vec<u8>, String>>().await
                })
                .await
            });

            leader_entered.notified().await;

            let key_waiter = key.clone();
            let waiter_handle = tokio::spawn(async move {
                deduplicated_generation(key_waiter, QuotaPolicy::ManifestDownload, || async {
                    panic!("waiter must not execute fetch while leader is inflight");
                })
                .await
            });

            // Give the waiter a moment to attach to the inflight slot.
            tokio::time::sleep(Duration::from_millis(50)).await;

            // Cancel the leader future: the waiter must wake up with an error
            // instead of hanging forever, and the slot must be cleared.
            leader_handle.abort();
            let _ = leader_handle.await;

            let waiter_outcome = tokio::time::timeout(Duration::from_secs(2), waiter_handle)
                .await
                .expect("waiter must not hang when leader is cancelled")
                .expect("waiter task must not panic");
            assert!(
                waiter_outcome.is_err(),
                "waiter must observe cancellation error"
            );

            // A subsequent request for the same key must run as a fresh leader.
            let fresh = tokio::time::timeout(
                Duration::from_secs(2),
                deduplicated_generation(key, QuotaPolicy::ManifestDownload, || async {
                    Ok(vec![1, 2, 3, 4])
                }),
            )
            .await
            .expect("subsequent request must not hang on stale inflight slot")
            .expect("fresh leader must succeed");
            assert_eq!(fresh.as_slice(), &[1, 2, 3, 4]);
        });
    }

    #[test]
    fn dropped_quota_reservation_releases_reserved_unit() {
        let path = std::env::temp_dir().join(format!(
            "aether_quota_drop_guard_{}.json",
            std::process::id()
        ));
        let lock = path.with_extension("lock");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&lock);

        reserve_quota_at(&path, GenerationKind::Game).expect("reserve succeeds");
        {
            let _reservation = QuotaReservation::new(GenerationKind::Game, path.clone());
            // Dropped without `commit()` -> must release the reserved unit.
        }

        let bytes = std::fs::read(&path).expect("quota file exists");
        let parsed: PersistedQuota = serde_json::from_slice(&bytes).expect("valid quota json");
        assert_eq!(
            parsed.game_used, 0,
            "dropping an uncommitted QuotaReservation must release its unit"
        );

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&lock);
    }
}
