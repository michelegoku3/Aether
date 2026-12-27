//! Workshop target discovery from Steam `appworkshop_*.acf` files.

use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WorkshopItem {
    pub(crate) app_id: u32,
    pub(crate) workshop_id: u64,
    pub(crate) manifest_gid: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WorkshopTarget {
    /// The manifest Aether must stage. For an installed item this may be a
    /// newer `latest_manifest`; for a subscription it is the details manifest.
    pub(crate) item: WorkshopItem,
    /// The manifest Steam currently has installed, when this target came from
    /// `WorkshopItemsInstalled`. A different target means an update.
    pub(crate) installed_manifest_gid: Option<u64>,
    /// The target came only from `WorkshopItemDetails`, so Steam has not
    /// installed it yet. The background monitor never processes these.
    pub(crate) subscription: bool,
    /// `appworkshop_<app_id>.acf` has `NeedsDownload "1"`.
    pub(crate) needs_download: bool,
}

impl WorkshopTarget {
    pub(crate) fn is_update(&self) -> bool {
        self.installed_manifest_gid
            .is_some_and(|gid| gid != self.item.manifest_gid)
    }
}

pub(crate) struct WorkshopSelection {
    pub(crate) targets: Vec<WorkshopTarget>,
    pub(crate) installed: usize,
    pub(crate) subscriptions: usize,
}

/// The background monitor passes `false` and never spends Workshop quota on
/// subscriptions; the explicit Repair action passes `true`.
pub(crate) fn select_workshop_targets(
    discovered: Vec<WorkshopTarget>,
    include_subscriptions: bool,
) -> WorkshopSelection {
    let mut installed = Vec::new();
    let mut subscriptions = Vec::new();
    for target in discovered {
        if target.subscription {
            subscriptions.push(target);
        } else {
            installed.push(target);
        }
    }
    let selected_subscriptions = if include_subscriptions {
        subscriptions.len()
    } else {
        0
    };
    let installed_count = installed.len();
    // The explicit repair prioritizes new subscriptions: the background
    // monitor already retries installed updates, while a subscription waits
    // for the next manual click. Both still share the per-run generation cap.
    let targets = if include_subscriptions {
        subscriptions.into_iter().chain(installed).collect()
    } else {
        installed
    };
    WorkshopSelection {
        targets,
        installed: installed_count,
        subscriptions: selected_subscriptions,
    }
}

/// Scans every library's `appworkshop_*.acf` and returns every repair target:
/// installed items (including updates) and `WorkshopItemDetails` subscriptions.
///
/// The per-branch `manifest_history` blocks use small numeric keys that look
/// like Workshop IDs; the scoped parser ignores them. A subscription without a
/// positive `manifest` is not a target: `latest_manifest` alone is not enough
/// to stage a manifest Steam will accept. The caller decides whether to include
/// subscription targets; the background monitor does not.
pub(crate) fn discover_workshop_items(steam_path: &str) -> Vec<WorkshopTarget> {
    let libraries =
        crate::steam::library::SteamLibraryScanner::new(steam_path).discover_library_paths();
    let mut installed = Vec::new();
    let mut subscriptions = Vec::new();
    let mut legacy_total = 0usize;

    for library in &libraries {
        let workshop_dir = library.join("steamapps").join("workshop");
        let Ok(entries) = std::fs::read_dir(workshop_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_workshop_acf = path
                .file_name()
                .and_then(|name| name.to_str())
                .map(|name| name.starts_with("appworkshop_") && name.ends_with(".acf"))
                .unwrap_or(false);
            if !is_workshop_acf {
                continue;
            }
            let Some(app_id) = path
                .file_stem()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_prefix("appworkshop_"))
                .and_then(|id| id.parse::<u32>().ok())
                .filter(|id| *id > 0)
            else {
                continue;
            };
            let content = match std::fs::read_to_string(&path) {
                Ok(content) => content,
                Err(error) => {
                    crate::desk_log_warn!(
                        "workshop",
                        "Skipping unreadable Workshop ACF {}: {}",
                        path.display(),
                        error
                    );
                    continue;
                }
            };
            let parsed = match crate::steam::appworkshop::parse_workshop_acf(&content) {
                Ok(parsed) => parsed,
                Err(error) => {
                    crate::desk_log_warn!(
                        "workshop",
                        "Skipping malformed Workshop ACF {}: {}",
                        path.display(),
                        error
                    );
                    continue;
                }
            };
            legacy_total += parsed.legacy_installed;
            for item in parsed.installed {
                let target_gid = if should_use_latest(&item, parsed.needs_download) {
                    item.latest_manifest_gid.unwrap_or(item.manifest_gid)
                } else {
                    item.manifest_gid
                };
                installed.push(WorkshopTarget {
                    item: WorkshopItem {
                        app_id,
                        workshop_id: item.workshop_id,
                        manifest_gid: target_gid,
                    },
                    installed_manifest_gid: Some(item.manifest_gid),
                    subscription: false,
                    needs_download: parsed.needs_download,
                });
            }
            for item in parsed.subscribed {
                subscriptions.push(WorkshopTarget {
                    item: WorkshopItem {
                        app_id,
                        workshop_id: item.workshop_id,
                        manifest_gid: item.manifest_gid,
                    },
                    installed_manifest_gid: None,
                    subscription: true,
                    needs_download: parsed.needs_download,
                });
            }
        }
    }

    installed.sort_by_key(|target| (target.item.workshop_id, target.item.app_id));
    installed.dedup_by_key(|target| target.item.workshop_id);

    let installed_ids: std::collections::HashSet<u64> = installed
        .iter()
        .map(|target| target.item.workshop_id)
        .collect();
    subscriptions.sort_by_key(|target| (target.item.workshop_id, target.item.app_id));
    subscriptions.dedup_by_key(|target| target.item.workshop_id);
    subscriptions.retain(|target| !installed_ids.contains(&target.item.workshop_id));

    crate::desk_log_debug!(
        "workshop",
        "Workshop discovery installed={} subscriptions={} legacy_skipped={}",
        installed.len(),
        subscriptions.len(),
        legacy_total
    );
    installed.extend(subscriptions);
    installed
}

/// Scans `<steam>/userdata/<uid>/ugc/<appid>_subscriptions.vdf` for subscribed
/// Workshop IDs that Steam has not written into `appworkshop_<appid>.acf` yet.
fn discover_early_subscriptions(steam_path: &str) -> Vec<(u32, u64)> {
    let userdata_dir = PathBuf::from(steam_path).join("userdata");
    let Ok(users) = std::fs::read_dir(userdata_dir) else {
        return Vec::new();
    };
    let mut pairs = Vec::new();
    for user_entry in users.flatten() {
        let ugc_dir = user_entry.path().join("ugc");
        let Ok(entries) = std::fs::read_dir(ugc_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(app_id) = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_suffix("_subscriptions.vdf"))
                .and_then(|id| id.parse::<u32>().ok())
                .filter(|id| *id > 0)
            else {
                continue;
            };
            let Ok(content) = std::fs::read_to_string(&path) else {
                continue;
            };
            for workshop_id in crate::steam::appworkshop::parse_subscriptions_vdf(&content) {
                pairs.push((app_id, workshop_id));
            }
        }
    }
    pairs.sort_unstable();
    pairs.dedup();
    pairs
}

/// Resolves `hcontent_file` manifest GIDs for early `_subscriptions.vdf` items
/// not already present in `discovered`. Best-effort: network errors return empty.
pub(crate) async fn resolve_early_subscription_targets(
    steam_path: &str,
    discovered: &[WorkshopTarget],
) -> Vec<WorkshopTarget> {
    let known: std::collections::HashSet<u64> = discovered
        .iter()
        .map(|target| target.item.workshop_id)
        .collect();
    let pending: Vec<(u32, u64)> = discover_early_subscriptions(steam_path)
        .into_iter()
        .filter(|(_, workshop_id)| !known.contains(workshop_id))
        .collect();
    if pending.is_empty() {
        return Vec::new();
    }
    let ids: Vec<u64> = pending.iter().map(|(_, id)| *id).collect();
    let meta = match crate::steam::workshop_titles::fetch_published_file_meta(ids).await {
        Ok(meta) => meta,
        Err(error) => {
            crate::desk_log_warn!(
                "workshop",
                "Early subscription metadata lookup failed: {}",
                error
            );
            return Vec::new();
        }
    };
    let mut resolved = Vec::new();
    for (app_id, workshop_id) in pending {
        if let Some(manifest_gid) = meta.get(&workshop_id).and_then(|entry| entry.manifest_gid) {
            resolved.push(WorkshopTarget {
                item: WorkshopItem {
                    app_id,
                    workshop_id,
                    manifest_gid,
                },
                installed_manifest_gid: None,
                subscription: true,
                needs_download: true,
            });
        }
    }
    if !resolved.is_empty() {
        crate::desk_log_info!(
            "workshop",
            "Resolved {} early Workshop subscriptions from Steam UGC VDF",
            resolved.len()
        );
    }
    resolved
}

/// `latest_manifest` wins only when Steam says it is newer than the installed
/// manifest. Some ACFs omit the timestamps; in that case `NeedsDownload` is the
/// only signal that Steam is waiting for a new manifest.
pub(crate) fn should_use_latest(
    item: &crate::steam::appworkshop::WorkshopAcfItem,
    needs_download: bool,
) -> bool {
    let Some(latest) = item.latest_manifest_gid else {
        return false;
    };
    if latest == item.manifest_gid {
        return false;
    }
    match (item.time_updated, item.latest_time_updated) {
        (Some(installed), Some(latest_time)) => latest_time > installed,
        _ => needs_download,
    }
}
