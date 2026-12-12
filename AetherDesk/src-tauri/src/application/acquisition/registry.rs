//! Per-AppID job registry and RAII state machine driver.
//!
//! Guarantees at most one active acquisition per AppID across every provider
//! and workflow (Store download, version switch, manifest repair). The lock is
//! held for the lifetime of [`AcquisitionJob`] and released automatically on
//! drop, even on early error return or panic.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use tauri::{AppHandle, Emitter};

use super::cancel::{cancel_pair, is_cancelled_error, CancelHandle, CancelToken, CANCELLED_ERROR};
use super::state::{
    AcquisitionKind, AcquisitionPhase, AcquisitionProvider, AcquisitionSnapshot,
    ACQUISITION_STATE_EVENT,
};

struct ActiveJobEntry {
    snapshot: AcquisitionSnapshot,
    cancel: CancelHandle,
    closed_for_cancel: bool,
}

#[derive(Default)]
pub struct AcquisitionRegistry {
    next_job_id: AtomicU64,
    active: Mutex<HashMap<u32, ActiveJobEntry>>,
}

impl AcquisitionRegistry {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            next_job_id: AtomicU64::new(1),
            active: Mutex::new(HashMap::new()),
        })
    }

    /// Starts a new acquisition job for `app_id`. Fails fast if another job is
    /// already active for the same `app_id`, preventing duplicate network calls
    /// and wasted provider quota.
    pub fn start(
        self: &Arc<Self>,
        app_id: u32,
        kind: AcquisitionKind,
        provider: Option<AcquisitionProvider>,
        message: impl Into<String>,
        emitter: Option<AppHandle>,
    ) -> Result<AcquisitionJob, String> {
        if app_id == 0 {
            return Err("A valid Steam App ID is required.".to_string());
        }
        let job_id = self.next_job_id.fetch_add(1, Ordering::Relaxed);
        let (cancel_handle, cancel_token) = cancel_pair();
        let initial = AcquisitionSnapshot {
            job_id,
            seq: 1,
            app_id,
            kind,
            provider,
            phase: AcquisitionPhase::AcquiringLock,
            progress: AcquisitionPhase::AcquiringLock.default_progress(),
            message: message.into(),
            cancellable: true,
            error: None,
        };

        {
            let mut active = self
                .active
                .lock()
                .map_err(|_| "Acquisition registry unavailable".to_string())?;
            if let Some(existing) = active.get(&app_id) {
                return Err(format!(
                    "Another operation is already running for App ID {} ({}). Wait for it to finish or cancel it first.",
                    app_id, existing.snapshot.message
                ));
            }
            active.insert(
                app_id,
                ActiveJobEntry {
                    snapshot: initial.clone(),
                    cancel: cancel_handle,
                    closed_for_cancel: false,
                },
            );
        }

        emit_snapshot(emitter.as_ref(), &initial);
        crate::desk_log_debug!(
            "acquisition",
            "job={} app_id={} kind={:?} provider={:?} phase={:?} msg='{}'",
            initial.job_id,
            initial.app_id,
            initial.kind,
            initial.provider,
            initial.phase,
            initial.message
        );

        Ok(AcquisitionJob {
            app_id,
            job_id,
            registry: Arc::clone(self),
            cancel_token,
            emitter,
            finished: false,
        })
    }

    /// Returns the current snapshot of an active acquisition for `app_id`.
    pub fn snapshot(&self, app_id: u32) -> Option<AcquisitionSnapshot> {
        let active = self.active.lock().ok()?;
        active.get(&app_id).map(|entry| entry.snapshot.clone())
    }

    /// Requests cancellation for `app_id`. Returns `true` only if an active job
    /// exists and has not yet crossed the `Committing` point of no return.
    pub fn cancel(&self, app_id: u32) -> bool {
        let Ok(active) = self.active.lock() else {
            return false;
        };
        let Some(entry) = active.get(&app_id) else {
            return false;
        };
        if entry.closed_for_cancel || !entry.snapshot.cancellable {
            return false;
        }
        let cancelled = entry.cancel.cancel();
        if cancelled {
            crate::desk_log_info!(
                "acquisition",
                "Cancellation requested job={} app_id={} phase={:?}",
                entry.snapshot.job_id,
                app_id,
                entry.snapshot.phase
            );
        }
        cancelled
    }

    fn apply_transition(
        &self,
        app_id: u32,
        job_id: u64,
        next: AcquisitionPhase,
        progress: Option<u8>,
        message: String,
        error: Option<String>,
        remove_on_terminal: bool,
    ) -> Result<AcquisitionSnapshot, String> {
        let mut active = self
            .active
            .lock()
            .map_err(|_| "Acquisition registry unavailable".to_string())?;
        let entry = active
            .get_mut(&app_id)
            .filter(|entry| entry.snapshot.job_id == job_id)
            .ok_or_else(|| {
                format!("Acquisition job {job_id} for App ID {app_id} is no longer active")
            })?;

        let current = entry.snapshot.phase;
        if !current.can_transition(next) {
            return Err(format!(
                "Invalid acquisition state transition for App ID {app_id}: {current:?} -> {next:?}"
            ));
        }

        // Entering a non-cancellable phase (`Committing`, `PostCommit`, or terminal)
        // atomically closes the cancellation gate while holding the registry lock.
        if !next.is_cancellable() {
            entry.closed_for_cancel = true;
        }

        entry.snapshot.seq += 1;
        entry.snapshot.phase = next;
        entry.snapshot.progress = progress.unwrap_or_else(|| next.default_progress());
        entry.snapshot.message = message;
        entry.snapshot.cancellable = next.is_cancellable();
        entry.snapshot.error = error;

        let snapshot = entry.snapshot.clone();
        if remove_on_terminal && next.is_terminal() {
            active.remove(&app_id);
        }
        Ok(snapshot)
    }

    fn apply_progress(
        &self,
        app_id: u32,
        job_id: u64,
        progress: u8,
        message: String,
    ) -> Option<AcquisitionSnapshot> {
        let mut active = self.active.lock().ok()?;
        let entry = active
            .get_mut(&app_id)
            .filter(|entry| entry.snapshot.job_id == job_id)?;
        if entry.snapshot.phase.is_terminal() {
            return None;
        }
        entry.snapshot.seq += 1;
        entry.snapshot.progress = progress.min(100);
        entry.snapshot.message = message;
        Some(entry.snapshot.clone())
    }

    fn release_if_matches(&self, app_id: u32, job_id: u64) {
        if let Ok(mut active) = self.active.lock() {
            if active
                .get(&app_id)
                .is_some_and(|entry| entry.snapshot.job_id == job_id)
            {
                active.remove(&app_id);
            }
        }
    }
}

pub fn global_registry() -> &'static Arc<AcquisitionRegistry> {
    static REGISTRY: OnceLock<Arc<AcquisitionRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(AcquisitionRegistry::new)
}

fn emit_snapshot(emitter: Option<&AppHandle>, snapshot: &AcquisitionSnapshot) {
    if let Some(app) = emitter {
        let _ = app.emit(ACQUISITION_STATE_EVENT, snapshot);
    }
}

pub struct AcquisitionJob {
    app_id: u32,
    job_id: u64,
    registry: Arc<AcquisitionRegistry>,
    cancel_token: CancelToken,
    emitter: Option<AppHandle>,
    finished: bool,
}

impl AcquisitionJob {
    pub fn cancel_token(&self) -> CancelToken {
        self.cancel_token.clone()
    }

    /// Transitions the state machine to `next`. For any pre-commit phase, checks
    /// the cancellation token first so cancellation is observed deterministically
    /// at every state boundary.
    pub fn transition(
        &mut self,
        next: AcquisitionPhase,
        message: impl Into<String>,
    ) -> Result<(), String> {
        self.transition_with_progress(next, next.default_progress(), message)
    }

    pub fn transition_with_progress(
        &mut self,
        next: AcquisitionPhase,
        progress: u8,
        message: impl Into<String>,
    ) -> Result<(), String> {
        // Before crossing into `Committing`, honor any pending cancellation
        // right at the state boundary.
        if !matches!(next, AcquisitionPhase::Cancelled | AcquisitionPhase::Failed)
            && self.cancel_token.is_cancelled()
        {
            self.cancel("Cancelled by user");
            return Err(CANCELLED_ERROR.to_string());
        }

        let snapshot = self.registry.apply_transition(
            self.app_id,
            self.job_id,
            next,
            Some(progress.min(100)),
            message.into(),
            None,
            true,
        )?;
        if next.is_terminal() {
            self.finished = true;
        }
        emit_snapshot(self.emitter.as_ref(), &snapshot);
        crate::desk_log_debug!(
            "acquisition",
            "job={} app_id={} seq={} phase={:?} progress={} msg='{}'",
            snapshot.job_id,
            snapshot.app_id,
            snapshot.seq,
            snapshot.phase,
            snapshot.progress,
            snapshot.message
        );
        Ok(())
    }

    /// Updates progress and message without changing the current phase.
    pub fn update_progress(&self, progress: u8, message: impl Into<String>) {
        if let Some(snapshot) =
            self.registry
                .apply_progress(self.app_id, self.job_id, progress, message.into())
        {
            emit_snapshot(self.emitter.as_ref(), &snapshot);
        }
    }

    pub fn complete(&mut self, message: impl Into<String>) {
        if self.finished {
            return;
        }
        if let Ok(snapshot) = self.registry.apply_transition(
            self.app_id,
            self.job_id,
            AcquisitionPhase::Completed,
            Some(100),
            message.into(),
            None,
            true,
        ) {
            self.finished = true;
            emit_snapshot(self.emitter.as_ref(), &snapshot);
            crate::desk_log_debug!(
                "acquisition",
                "job={} app_id={} seq={} phase=Completed progress=100 msg='{}'",
                snapshot.job_id,
                snapshot.app_id,
                snapshot.seq,
                snapshot.message
            );
        }
    }

    pub fn cancel(&mut self, message: impl Into<String>) {
        if self.finished {
            return;
        }
        if let Ok(snapshot) = self.registry.apply_transition(
            self.app_id,
            self.job_id,
            AcquisitionPhase::Cancelled,
            Some(0),
            message.into(),
            None,
            true,
        ) {
            self.finished = true;
            emit_snapshot(self.emitter.as_ref(), &snapshot);
            crate::desk_log_info!(
                "acquisition",
                "job={} app_id={} seq={} phase=Cancelled msg='{}'",
                snapshot.job_id,
                snapshot.app_id,
                snapshot.seq,
                snapshot.message
            );
        }
    }

    pub fn fail(&mut self, error: impl Into<String>) {
        if self.finished {
            return;
        }
        let error_text = error.into();
        if let Ok(snapshot) = self.registry.apply_transition(
            self.app_id,
            self.job_id,
            AcquisitionPhase::Failed,
            Some(0),
            "Operation failed".to_string(),
            Some(error_text),
            true,
        ) {
            self.finished = true;
            emit_snapshot(self.emitter.as_ref(), &snapshot);
            crate::desk_log_warn!(
                "acquisition",
                "job={} app_id={} seq={} phase=Failed error='{}'",
                snapshot.job_id,
                snapshot.app_id,
                snapshot.seq,
                snapshot.error.as_deref().unwrap_or("unknown")
            );
        }
    }

    /// Finalizes the job from a workflow `Result`, mapping `CANCELLED_ERROR` to
    /// `Cancelled`, other errors to `Failed`, and `Ok` to `Completed`.
    pub fn finish<T>(
        &mut self,
        result: Result<T, String>,
        completed_message: impl Into<String>,
    ) -> Result<T, String> {
        match result {
            Ok(value) => {
                self.complete(completed_message);
                Ok(value)
            }
            Err(error) => {
                if is_cancelled_error(&error) || self.cancel_token.is_cancelled() {
                    self.cancel("Cancelled by user");
                } else {
                    self.fail(error.clone());
                }
                Err(error)
            }
        }
    }
}

impl Drop for AcquisitionJob {
    fn drop(&mut self) {
        if !self.finished {
            if self.cancel_token.is_cancelled() {
                self.cancel("Cancelled");
            } else {
                self.fail("Operation terminated unexpectedly");
            }
        }
        self.registry.release_if_matches(self.app_id, self.job_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_forward_transitions_advance_seq_and_complete() {
        let registry = AcquisitionRegistry::new();
        let mut job = registry
            .start(
                730,
                AcquisitionKind::StoreLatest,
                Some(AcquisitionProvider::Hubcap),
                "Starting",
                None,
            )
            .expect("start job");

        assert_eq!(registry.snapshot(730).unwrap().seq, 1);
        assert!(registry.snapshot(730).unwrap().cancellable);

        job.transition(AcquisitionPhase::ResolvingSource, "Checking Hubcap")
            .unwrap();
        job.transition(AcquisitionPhase::DownloadingPackage, "Downloading package")
            .unwrap();
        job.transition(
            AcquisitionPhase::CompletingManifests,
            "Completing manifests",
        )
        .unwrap();
        job.transition(AcquisitionPhase::PreparingCommit, "Preparing commit")
            .unwrap();
        job.transition(AcquisitionPhase::Committing, "Installing files")
            .unwrap();

        let committing = registry.snapshot(730).unwrap();
        assert_eq!(committing.phase, AcquisitionPhase::Committing);
        assert!(!committing.cancellable);
        assert_eq!(committing.seq, 6);

        job.transition(AcquisitionPhase::PostCommit, "Backing up")
            .unwrap();
        job.complete("Done");

        // Terminal job is removed from active registry.
        assert!(registry.snapshot(730).is_none());
    }

    #[test]
    fn duplicate_app_id_is_rejected_while_active_and_allowed_after_drop() {
        let registry = AcquisitionRegistry::new();
        let job = registry
            .start(
                440,
                AcquisitionKind::StoreLatest,
                Some(AcquisitionProvider::Ryuu),
                "Downloading from Ryuu",
                None,
            )
            .expect("first job starts");

        let second = registry.start(
            440,
            AcquisitionKind::VersionManual,
            None,
            "Applying edits",
            None,
        );
        assert!(second.is_err(), "concurrent same-app job must be rejected");

        // Another AppID can run concurrently.
        let other = registry.start(
            570,
            AcquisitionKind::StoreLatest,
            Some(AcquisitionProvider::LuaTools),
            "Downloading Dota",
            None,
        );
        assert!(other.is_ok());

        drop(job);
        assert!(registry.snapshot(440).is_none());

        let retry = registry.start(
            440,
            AcquisitionKind::VersionManual,
            None,
            "Applying edits",
            None,
        );
        assert!(retry.is_ok(), "after drop, the app slot must be free");
    }

    #[test]
    fn cancel_works_before_commit_and_is_blocked_once_committing() {
        let registry = AcquisitionRegistry::new();
        let mut job = registry
            .start(
                100,
                AcquisitionKind::StoreLatest,
                Some(AcquisitionProvider::DepotBox),
                "Starting",
                None,
            )
            .unwrap();
        job.transition(AcquisitionPhase::DownloadingPackage, "Polling")
            .unwrap();

        assert!(registry.cancel(100), "pre-commit cancel must succeed");
        assert!(job.cancel_token().is_cancelled());

        // Attempting to advance into CompletingManifests observes cancellation.
        let err = job
            .transition(AcquisitionPhase::CompletingManifests, "Completing")
            .expect_err("cancelled job must not advance");
        assert!(is_cancelled_error(&err));
        assert!(registry.snapshot(100).is_none());

        // Now test point-of-no-return: once Committing, cancel() returns false.
        let mut job2 = registry
            .start(
                101,
                AcquisitionKind::StoreLatest,
                Some(AcquisitionProvider::Hubcap),
                "Starting",
                None,
            )
            .unwrap();
        job2.transition(AcquisitionPhase::PreparingCommit, "Preparing")
            .unwrap();
        job2.transition(AcquisitionPhase::Committing, "Writing disk")
            .unwrap();
        assert!(
            !registry.cancel(101),
            "cancel must be refused during Committing"
        );
        assert!(!job2.cancel_token().is_cancelled());
    }

    #[test]
    fn backward_and_post_terminal_transitions_are_rejected() {
        assert!(
            !AcquisitionPhase::DownloadingPackage.can_transition(AcquisitionPhase::ResolvingSource)
        );
        assert!(!AcquisitionPhase::Committing.can_transition(AcquisitionPhase::Cancelled));
        assert!(!AcquisitionPhase::PostCommit.can_transition(AcquisitionPhase::Cancelled));
        assert!(!AcquisitionPhase::Completed.can_transition(AcquisitionPhase::Failed));
        assert!(!AcquisitionPhase::Failed.can_transition(AcquisitionPhase::ResolvingSource));
        assert!(AcquisitionPhase::Committing.can_transition(AcquisitionPhase::Failed));
    }

    #[test]
    fn update_progress_and_finish_map_outcomes_cleanly() {
        let registry = AcquisitionRegistry::new();
        let mut job = registry
            .start(
                200,
                AcquisitionKind::StoreSpecific,
                Some(AcquisitionProvider::LuaTools),
                "Starting",
                None,
            )
            .unwrap();
        job.cancel_token().check().unwrap();
        job.transition(AcquisitionPhase::DownloadingPackage, "Fetching")
            .unwrap();
        job.update_progress(45, "Halfway");
        let snap = registry.snapshot(200).unwrap();
        assert_eq!(snap.progress, 45);
        assert_eq!(snap.message, "Halfway");

        let res: Result<u32, String> = job.finish(Err("boom".to_string()), "Done");
        assert_eq!(res.unwrap_err(), "boom");
        assert!(registry.snapshot(200).is_none());
    }
}
