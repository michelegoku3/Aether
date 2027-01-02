#pragma once

#include <algorithm>
#include <cstdint>
#include <unordered_set>
#include <vector>

#include "core/SteamTypes.h"

// ---------------------------------------------------------------------------
// Single-thread dispatch policy for package-0 and Steam license updates.
//
// `CPackageInfo`, `PackageInfo::appIdVec`/`depotIdVec`, and `CUser`'s pending
// license vectors in steamclient64.dll have no internal locks: mutating or
// calling into them (`GetPackageInfo`, `CUtlMemoryGrow`, `MarkLicenseAsChanged`,
// `ProcessPendingLicenseUpdates`, `CheckAppForUpdate`) from worker threads or
// the SteamUI thread races `CSteamEngine::BMainLoop` (`CUser::RunFrame`) and
// corrupts the CPackageInfo RB-tree.
//
// Workers and UI hooks therefore only enqueue requests here; `BMainLoop` drains
// them once the outermost license/package call returns (`nestedSteamCallDepth
// == 0 && !alreadyDraining`). Pure header so the core unit suite pins every
// invariant without Steam.
// ---------------------------------------------------------------------------
namespace ac::hooks::license::policy {

constexpr bool CanDrainLicenseWork(bool onSteamMainThread, int nestedSteamCallDepth, bool alreadyDraining) noexcept {
    return onSteamMainThread && nestedSteamCallDepth == 0 && !alreadyDraining;
}

// Running MarkLicenseAsChanged(0, true) + ProcessPendingLicenseUpdates on
// Steam's main thread is meaningful only once package 0 has been seeded or
// published, or when this batch just mutated package 0. Running it prematurely
// before package 0 exists (e.g. on a 0-license account) triggers an empty
// reload cycle in SteamUI.
constexpr bool ShouldRunLicenseRefresh(bool package0Seeded, bool package0Published, bool didMutate) noexcept {
    return package0Seeded || package0Published || didMutate;
}

// Calling MarkLicenseAsChanged(0, true) dirties package 0 and triggers a fresh
// CM PICS round-trip. Dirty package 0 only when this drain actually mutated it
// or an explicit refresh was requested; a pending-retry polls
// ProcessPendingLicenseUpdates alone so an in-flight PICS cycle can settle.
constexpr bool ShouldMarkLicenseAsChanged(bool didMutate, bool explicitRefresh, bool retryPoll) noexcept {
    (void)retryPoll;
    return didMutate || explicitRefresh;
}

// SteamUI cards must only be asked to rebuild after ProcessPendingLicenseUpdates
// actually rebuilt Steam's appToLicenses cache (`applied == true`) and package 0
// has been seeded or published.
constexpr bool ShouldNotifyUiAfterRefresh(bool hadDeferredRefresh, bool steamUiStarted, bool applied,
                                          bool package0Ready) noexcept {
    return applied && package0Ready && (hadDeferredRefresh || steamUiStarted);
}

// SendCallbackToPipe only forces `m_bReloadAll = true` on `AppLicensesChanged`
// when package 0 is actually ready with entries or Aether's own refresh is in
// flight. On accounts with 0 Steam licenses (empty ClientLicenseList) before
// package 0 exists, forcing `m_bReloadAll = true` triggers
// CSteamUIAppController::GetAppsToSendToLibrary -> GetSubscribedApps() == 0
// and locks SteamUI on the startup spinner.
constexpr bool ShouldForceAppLicensesReload(bool package0Ready, std::size_t package0AppCount,
                                            bool aetherRefreshInFlight) noexcept {
    return (package0Ready && package0AppCount > 0) || aetherRefreshInFlight;
}

// True when an id must stay out of Package 0 during seeding or hot-reload:
// real Valve family-shared roots, genuinely owned apps, and library roots
// currently undergoing a Package-0 unmask probe.
constexpr bool ShouldExcludeFromPackage0Seed(bool isValveFamily, bool isOwned, bool isUnmaskPending) noexcept {
    return isValveFamily || isOwned || isUnmaskPending;
}

// Computes the net set of AppIDs/DepotIDs to prune from Package 0 during a Lua
// hot-reload.
//
// Reloading an edited `.lua` (e.g. changing only a `setManifestid` pin) first
// unloads the file's IDs into `pendingRemovals` and immediately re-parses the
// same IDs into `seedableIds`. Pruning IDs that remain in `seedableIds` would
// needlessly churn Package 0 (`+N -N`) and force a `ProcessPendingLicenseUpdates`
// refresh even though the licensed ID set did not change at all. Only IDs no
// longer in `seedableIds`, plus active family-shared root IDs, need pruning.
inline std::vector<steam::AppId> ComputeHotReloadPruneIds(const std::vector<steam::AppId>& pendingRemovals,
                                                          const std::vector<steam::AppId>& seedableIds,
                                                          const std::vector<steam::AppId>& familyRoots) {
    const std::unordered_set<steam::AppId> activeSeedable(seedableIds.begin(), seedableIds.end());
    std::unordered_set<steam::AppId> seen;
    std::vector<steam::AppId> out;
    out.reserve(pendingRemovals.size() + familyRoots.size());
    for (const steam::AppId id : pendingRemovals) {
        if (id == 0 || activeSeedable.count(id) != 0 || !seen.insert(id).second)
            continue;
        out.push_back(id);
    }
    for (const steam::AppId id : familyRoots) {
        if (id == 0 || !seen.insert(id).second)
            continue;
        out.push_back(id);
    }
    return out;
}

struct LicenseDispatchBatch {
    bool acquirePackage0 = false;
    bool hotReload = false;
    bool refresh = false;
    bool retryPoll = false;
    std::vector<steam::AppId> apps;
    std::vector<steam::AppId> removeApps;
    std::vector<steam::AppId> retireApps;
    std::vector<steam::AppId> updateCheckApps;

    [[nodiscard]] bool Empty() const noexcept {
        return !acquirePackage0 && !hotReload && !refresh && !retryPoll && apps.empty() && removeApps.empty() &&
               retireApps.empty() && updateCheckApps.empty();
    }
};

struct LicenseDispatchQueue {
    bool acquirePackage0 = false;
    bool hotReload = false;
    bool refresh = false;
    bool retryPoll = false;
    std::vector<steam::AppId> apps;
    std::vector<steam::AppId> removeApps;
    std::vector<steam::AppId> retireApps;
    std::vector<steam::AppId> updateCheckApps;
    std::uint64_t deferStartedMs = 0;
    bool rebuildPending = false;
    std::uint64_t lastRefreshMs = 0;
    std::uint32_t refreshRetryCount = 0;

    void RequestAcquirePackage0() noexcept { acquirePackage0 = true; }
    void RequestHotReload() noexcept { hotReload = true; }
    void RequestRefresh() noexcept { refresh = true; }

    void RequestApp(steam::AppId appId) {
        RemoveId(removeApps, appId);
        AppendUnique(apps, appId);
    }
    void RequestRemoveApp(steam::AppId appId) {
        RemoveId(apps, appId);
        AppendUnique(removeApps, appId);
    }
    void RequestRetireApp(steam::AppId appId) { AppendUnique(retireApps, appId); }
    void RequestUpdateCheck(steam::AppId appId) { AppendUnique(updateCheckApps, appId); }

    // Records whether ProcessPendingLicenseUpdates rebuilt Steam's license
    // cache (`applied`) or returned 0 while PICS/package state was still loading.
    // `resetRetryBudget` starts a fresh retry budget (attempt 1) only when this
    // refresh actually dirtied package 0; poll-only retries advance the counter
    // so no-op queue requests cannot extend retries indefinitely.
    void NoteRefreshResult(bool applied, std::uint64_t nowMs, bool& outClearedPending,
                           bool resetRetryBudget = false) noexcept {
        if (applied) {
            outClearedPending = rebuildPending;
            rebuildPending = false;
            lastRefreshMs = 0;
            refreshRetryCount = 0;
            return;
        }
        outClearedPending = false;
        rebuildPending = true;
        lastRefreshMs = nowMs;
        refreshRetryCount = resetRetryBudget ? 1u : (refreshRetryCount + 1u);
    }

    // Clears pending rebuild tracking when Steam's own run-frame call later
    // succeeds (`ProcessPendingLicenseUpdates == true`).
    [[nodiscard]] bool NoteExternalUpdatesApplied() noexcept {
        if (!rebuildPending)
            return false;
        rebuildPending = false;
        lastRefreshMs = 0;
        refreshRetryCount = 0;
        return true;
    }

    // Queues one coalesced poll-only refresh retry after `retryIntervalMs`,
    // bounded by `maxAttempts` so an offline client never spins endlessly.
    [[nodiscard]] bool MaybeQueuePendingRetry(std::uint64_t nowMs, std::uint64_t retryIntervalMs,
                                              std::uint32_t maxAttempts) noexcept {
        if (!rebuildPending || refresh || retryPoll || refreshRetryCount >= maxAttempts)
            return false;
        if (nowMs < lastRefreshMs || (nowMs - lastRefreshMs) < retryIntervalMs)
            return false;
        retryPoll = true;
        return true;
    }

    // Clears `rebuildPending` once `maxAttempts` retries have all returned
    // `applied == false`, so `BuildDepotDependency` is never deadlocked
    // permanently for installed apps when Steam has no PICS license rebuild
    // pending. Returns true on the transition from pending -> settled.
    [[nodiscard]] bool NoteRetryBudgetExhausted(std::uint32_t maxAttempts) noexcept {
        if (!rebuildPending || refresh || retryPoll || refreshRetryCount < maxAttempts)
            return false;
        rebuildPending = false;
        lastRefreshMs = 0;
        refreshRetryCount = 0;
        return true;
    }

    [[nodiscard]] bool HasPendingWork() const noexcept {
        return acquirePackage0 || hotReload || refresh || retryPoll || !apps.empty() || !removeApps.empty() ||
               !retireApps.empty() || (!rebuildPending && !updateCheckApps.empty());
    }

    // State changes that alter package 0 or trigger a Steam license evaluation
    // must settle before SteamUI rebuilds an overview card for the same reload.
    // Standalone `updateCheckApps` follow that rebuild and never block it.
    [[nodiscard]] bool HasPendingLicenseState() const noexcept {
        return acquirePackage0 || hotReload || refresh || retryPoll || !apps.empty() || !removeApps.empty() ||
               !retireApps.empty();
    }

    LicenseDispatchBatch TakeBatch() {
        LicenseDispatchBatch out;
        out.acquirePackage0 = acquirePackage0;
        out.hotReload = hotReload;
        out.refresh = refresh;
        out.retryPoll = retryPoll;
        out.apps = std::move(apps);
        out.removeApps = std::move(removeApps);
        out.retireApps = std::move(retireApps);
        // Keep update checks parked while Package 0's license rebuild is still
        // pending: `BuildDepotDependency` defers installed managed apps during
        // that window, so running `CheckAppForUpdate` now would always return a
        // false "up-to-date" and lose the check.
        if (!rebuildPending) {
            out.updateCheckApps = std::move(updateCheckApps);
            updateCheckApps.clear();
        }

        acquirePackage0 = false;
        hotReload = false;
        refresh = false;
        retryPoll = false;
        apps.clear();
        removeApps.clear();
        retireApps.clear();
        deferStartedMs = 0;
        return out;
    }

    // Keeps SteamUI rechecks waiting briefly while BMainLoop drains package-0
    // or license state updates, bounded by `maxWaitMs` so an idle/offline
    // client never stalls the UI indefinitely.
    bool ShouldDeferUiRecheck(std::uint64_t nowMs, std::uint64_t maxWaitMs) noexcept {
        if (!HasPendingLicenseState()) {
            deferStartedMs = 0;
            return false;
        }
        if (deferStartedMs == 0) {
            deferStartedMs = nowMs;
            return maxWaitMs > 0;
        }
        return nowMs >= deferStartedMs && (nowMs - deferStartedMs) < maxWaitMs;
    }

  private:
    static void AppendUnique(std::vector<steam::AppId>& vec, steam::AppId appId) {
        if (appId == 0)
            return;
        if (std::find(vec.begin(), vec.end(), appId) == vec.end())
            vec.push_back(appId);
    }

    static void RemoveId(std::vector<steam::AppId>& vec, steam::AppId appId) {
        if (appId == 0)
            return;
        vec.erase(std::remove(vec.begin(), vec.end(), appId), vec.end());
    }
};

} // namespace ac::hooks::license::policy
