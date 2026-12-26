#pragma once

namespace ac::hooks::steamui {

// Installs the optional SteamUI bulk-overview cloud-gate hooks:
//   * BulkIsCloudEnabledForApp  — CBulkUpdateManager::BIsCloudEnabledForApp
//   * BulkGetLastKnownSyncState — CBulkUpdateManager::GetLastKnownSyncState
//
// SteamUI caches bulk maps from GetCloudEnabledForAppMap and
// GetLastKnownSyncStateMap inside CBulkUpdateManager::LoadOverviewData. Because
// an app absent from GetCloudEnabledForAppMap defaults to enabled=true and
// localconfig.vdf may carry a stale last_sync_state="changeslocally", reading
// those cached maps bypasses steamclient's IsCloudEnabledForApp hook and causes
// "Steam Cloud Out of Date" on managed-unowned apps. Gating the read accessors
// intercepts both freshly populated and already-cached maps without touching
// Valve's CUtlMap layout.
//
// Safe to call repeatedly: already-installed hooks are skipped, and missing
// patterns are recorded via HookManager::RecordMissed without failing the batch.
void InstallCloudHooks();

bool SteamUiCloudHooksInstalled();

} // namespace ac::hooks::steamui
