//! Workshop sync outcome and report formatting types.

use serde::Serialize;

use super::discovery::WorkshopTarget;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyncOrigin {
    Generated,
    Cached,
    AlreadyLocal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SyncOutcome {
    pub(crate) origin: SyncOrigin,
    pub(crate) content_present: bool,
    pub(crate) content_empty: bool,
    pub(crate) update: bool,
}

pub(crate) fn failure_reason(error: &str) -> (Option<u16>, WorkshopItemReason) {
    let http_status = crate::core::workshop_failures::http_status_from_error(error);
    let reason = if crate::core::workshop_failures::is_hubcap_not_found(error) {
        WorkshopItemReason::HubcapNotFound
    } else {
        WorkshopItemReason::UnknownError
    };
    (http_status, reason)
}

pub(crate) fn make_report_item(
    target: WorkshopTarget,
    app_name: Option<&String>,
    status: WorkshopItemStatus,
    reason: Option<WorkshopItemReason>,
    http_status: Option<u16>,
) -> WorkshopItemReport {
    WorkshopItemReport {
        app_id: target.item.app_id,
        app_name: app_name.cloned(),
        workshop_id: target.item.workshop_id,
        title: None,
        manifest_gid: target.item.manifest_gid.to_string(),
        status,
        reason,
        http_status,
        content_empty: false,
        needs_download: target.needs_download,
        subscription: target.subscription,
        update: target.is_update(),
    }
}

pub(crate) fn report_item_for_outcome(
    target: WorkshopTarget,
    app_name: Option<&String>,
    outcome: SyncOutcome,
) -> Option<WorkshopItemReport> {
    if outcome.content_present && !outcome.update {
        return None;
    }
    let mut report_item = make_report_item(target, app_name, WorkshopItemStatus::Ready, None, None);
    report_item.content_empty = outcome.content_empty;
    Some(report_item)
}

pub(crate) fn record_sync_outcome(
    report: &mut WorkshopSyncReport,
    target: WorkshopTarget,
    app_name: Option<&String>,
    outcome: SyncOutcome,
) {
    match outcome.origin {
        SyncOrigin::Generated => report.generated += 1,
        SyncOrigin::Cached => report.restored_from_cache += 1,
        SyncOrigin::AlreadyLocal => {
            if outcome.content_present && !outcome.update {
                report.already_local += 1;
            }
        }
    }
    if outcome.update {
        report.updates += 1;
    }
    if !outcome.content_present {
        report.content_missing += 1;
    }
    if let Some(report_item) = report_item_for_outcome(target, app_name, outcome) {
        report.items.push(report_item);
    }
}

pub(crate) fn apply_titles(
    report: &mut WorkshopSyncReport,
    titles: &std::collections::HashMap<u64, String>,
) {
    for item in &mut report.items {
        item.title = titles.get(&item.workshop_id).cloned();
    }
}

pub(crate) async fn enrich_report_titles(report: &mut WorkshopSyncReport) {
    if report.items.is_empty() {
        return;
    }
    let workshop_ids = report.items.iter().map(|item| item.workshop_id).collect();
    match crate::steam::workshop_titles::fetch_titles(workshop_ids).await {
        Ok(titles) => apply_titles(report, &titles),
        Err(error) => crate::desk_log_warn!("workshop", "Workshop title lookup failed: {}", error),
    }
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum WorkshopItemStatus {
    Ready,
    Deferred,
    Failed,
    Unavailable,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum WorkshopItemReason {
    HubcapNotFound,
    UnknownError,
    GenerationCap,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorkshopItemReport {
    pub app_id: u32,
    pub app_name: Option<String>,
    pub workshop_id: u64,
    /// Workshop item title, when Steam's public metadata lookup succeeded.
    pub title: Option<String>,
    /// String on purpose: Steam manifest GIDs exceed JavaScript's safe integer.
    pub manifest_gid: String,
    pub status: WorkshopItemStatus,
    /// `None` for a ready item: being ready is not a failure.
    pub reason: Option<WorkshopItemReason>,
    pub http_status: Option<u16>,
    /// The content directory existed but had no entries.
    pub content_empty: bool,
    /// Steam's ACF says it has a pending Workshop download.
    pub needs_download: bool,
    /// The item came only from `WorkshopItemDetails`.
    pub subscription: bool,
    /// The target is a newer manifest than `WorkshopItemsInstalled.manifest`.
    pub update: bool,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct WorkshopSyncReport {
    /// Installed Workshop items considered in this run.
    pub discovered: usize,
    /// `WorkshopItemDetails` subscriptions considered in this run.
    pub subscriptions: usize,
    pub generated: usize,
    pub restored_from_cache: usize,
    pub already_local: usize,
    /// Items with a valid staged manifest but without Steam's actual Workshop
    /// content directory. They are intentionally not counted as complete.
    pub content_missing: usize,
    /// Installed items whose target manifest is newer than the installed one.
    pub updates: usize,
    pub failed: usize,
    /// Items pushed to the next lane pass by the per-run generation cap.
    /// NOT failures: the monitor re-runs the lane shortly, so a depotcache wipe
    /// can never burn the whole daily quota in one storm.
    pub deferred: usize,
    /// Items skipped by the 24 h terminal-404 cache.
    pub unavailable: usize,
    pub items: Vec<WorkshopItemReport>,
}
