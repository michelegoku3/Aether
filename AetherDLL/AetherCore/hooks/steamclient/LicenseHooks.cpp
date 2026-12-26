#include "pch.h"
#include "hooks/steamclient/LicenseHooks.h"

#include "core/AetherCoreState.h"
#include "core/Constants.h"
#include "core/HookManager.h"
#include "core/Logger.h"
#include "core/SteamTypes.h"
#include "core/Workers.h"
#include "hooks/aetheronline/PresenceSession.h"
#include "scripting/LuaData.h"
#include "utils/PatternEngine.h"

#include <atomic>
#include <chrono>
#include <cstdint>
#include <mutex>
#include <string>
#include <unordered_set>

namespace ac::hooks {
namespace {

constexpr const char* kModule = "License.Hooks";
using namespace ac::steam;

using OptedInMask_t = std::int64_t (*)(void*, std::uint32_t);
OptedInMask_t o_OptedInMask = nullptr;
using RequiresLegacyCDKey_t = bool (*)(void*, AppId, std::uint32_t*);
RequiresLegacyCDKey_t o_RequiresLegacyCDKey = nullptr;
using IsCloudEnabledForApp_t = bool (*)(void*, AppId);
IsCloudEnabledForApp_t o_IsCloudEnabledForApp = nullptr;
using GetRemoteStorageSyncState_t = std::int32_t (*)(void*, AppId);
GetRemoteStorageSyncState_t o_GetRemoteStorageSyncState = nullptr;
using GetLastKnownSyncState_t = std::int32_t (*)(void*, AppId);
GetLastKnownSyncState_t o_GetLastKnownSyncState = nullptr;
using CloseAppCloud_t = bool (*)(void*, AppId);
CloseAppCloud_t o_CloseAppCloud = nullptr;

// Only these hooks: EvaluateRemoteStorageSyncState, RunAutoCloudOnAppLaunch and
// RunAutoCloudOnAppExit are deliberately NOT hooked, to avoid re-introducing the
// shutdown window.

// -------------------------------------------------------------------
// Legacy-CD-key suppression summary (aggregated, debounced).
//
// RequiresLegacyCDKey fires once per tracked app during login bursts.
// Logging each app is noise in a single-log setup, so we collect the
// suppressed ids in a session set and emit ONE line once the burst
// settles (same debounce pattern as the Ownership unlock summary, and
// the same shared debounce/tick constants). Re-logs only when the set
// of unique ids grows, so idle sessions stay silent.
// -------------------------------------------------------------------
std::mutex s_cdKeyMutex;
std::unordered_set<AppId> s_cdKeySuppressed;
std::size_t s_cdKeyLastLoggedSize = 0;
// The thread runs in workers::StartWorker; stop+join are centralized.
std::atomic<bool> s_cdKeyStarted{false};
std::atomic<std::int64_t> s_cdKeyDeadline{0};

std::int64_t CdKeySteadyNowMs() {
    return std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::steady_clock::now().time_since_epoch())
        .count();
}

void LogCdKeySummary() {
    std::size_t unique = 0;
    {
        std::lock_guard<std::mutex> lock(s_cdKeyMutex);
        unique = s_cdKeySuppressed.size();
        if (unique == s_cdKeyLastLoggedSize)
            return;
        s_cdKeyLastLoggedSize = unique;
    }
    AC_LOG_INFO(kModule, "RequiresLegacyCDKey suppressed for %zu unique app(s).", unique);
}

void CdKeySummaryWorker(std::atomic<bool>& stop) {
    for (;;) {
        if (stop.load(std::memory_order_relaxed))
            return;
        const std::int64_t deadline = s_cdKeyDeadline.load(std::memory_order_relaxed);
        if (deadline != 0 && CdKeySteadyNowMs() >= deadline) {
            s_cdKeyDeadline.store(0, std::memory_order_relaxed);
            LogCdKeySummary();
        }
        Sleep(constants::kUnlockSummaryTickMs);
    }
}

void ArmCdKeySummary() {
    s_cdKeyDeadline.store(CdKeySteadyNowMs() + constants::kUnlockSummaryDebounceMs, std::memory_order_relaxed);
    bool expected = false;
    if (s_cdKeyStarted.compare_exchange_strong(expected, true)) {
        if (!workers::StartWorker("cdkey_summary", CdKeySummaryWorker)) {
            s_cdKeyStarted.store(false, std::memory_order_relaxed);
            AC_LOG_ERROR(kModule, "Could not start the CD-key summary worker; "
                                  "suppression summary will not be logged.");
        }
    }
}

void StopCdKeySummary() {
    // stop+join happen inside workers::Shutdown() (called before
    // ShutdownLicenseHooks in dllmain).
    AC_LOG_DEBUG(kModule, "CD-key summary stop requested; join handled by workers::Shutdown.");
}

void RecordCdKeySuppressed(AppId app) {
    {
        std::lock_guard<std::mutex> lock(s_cdKeyMutex);
        s_cdKeySuppressed.insert(app);
    }
    ArmCdKeySummary();
}

// Cloud-gate policy and transition tracker live in CloudGatePolicy.h and
// g_state.cloudGate (centralized state; see AetherCoreState.h).

// Address data is owned entirely by PatternEngine, which resolves hook
// addresses from the per-build TOML pattern tables (cache or remote
// download), so this feature module contains no scanner or address data
// of its own.
template <typename Fn>
bool HookPattern(const std::string& name, const std::string& modName, HMODULE mod, Fn& orig, Fn detour) {
    void* target = pattern::ResolveAddress(name, modName, mod);
    if (!target) {
        g_state.hookManager.RecordMissed(name, MissReason::PatternUnresolved);
        return false;
    }
    g_state.hookManager.RegisterHook(name, target, reinterpret_cast<void**>(&orig), reinterpret_cast<void*>(detour));
    AC_LOG_DEBUG(kModule, "Hook queued %s @ %p", name.c_str(), target);
    return true;
}

// --- hooks ---
std::int64_t h_OptedInMask(void* self, std::uint32_t appId) {
    AppId real = presence::SpoofedRealAppId();
    if (appId == constants::kSpacewarAppId && real != 0)
        return o_OptedInMask(self, real);
    return o_OptedInMask(self, appId);
}
bool h_RequiresLegacyCDKey(void* self, AppId appId, std::uint32_t* out) {
    if (luadata::HasDepot(appId)) {
        if (out)
            *out = 0;
        RecordCdKeySuppressed(appId);
        return false;
    }
    return o_RequiresLegacyCDKey(self, appId, out);
}
bool h_IsCloudEnabledForApp(void* rs, AppId appId) {
    const auto in = ReadCloudGateInputs(appId);
    const auto d = cloud::EvaluateCloudGate(in);
    if (d.cloudEnabled == cloud::CloudEnabledAction::Allow) {
        LogCloudGateTransition(appId, cloud::CloudGateStage::IsCloudEnabled, cloud::CloudGateOutcome::Allow,
                               d.ownershipClass, "returned=true", "cloud_family_allow");
        return true;
    }
    if (d.cloudEnabled == cloud::CloudEnabledAction::Block) {
        const auto total = g_state.cloudGate.totalBlocks.fetch_add(1, std::memory_order_relaxed) + 1;
        const std::string detail = "returned=false total_blocks=" + std::to_string(total);
        LogCloudGateTransition(appId, cloud::CloudGateStage::IsCloudEnabled, cloud::CloudGateOutcome::Block,
                               d.ownershipClass, detail.c_str(), "cloud_blocked");
        return false;
    }
    const bool raw = o_IsCloudEnabledForApp ? o_IsCloudEnabledForApp(rs, appId) : true;
    if (in.IsInteresting()) {
        LogCloudGateTransition(appId, cloud::CloudGateStage::IsCloudEnabled, cloud::CloudGateOutcome::Passthrough,
                               d.ownershipClass, raw ? "raw=true" : "raw=false");
    }
    return raw;
}
std::int32_t h_GetRemoteStorageSyncState(void* rs, AppId appId) {
    const auto in = ReadCloudGateInputs(appId);
    const auto d = cloud::EvaluateCloudGate(in);
    if (d.syncState == cloud::CloudSyncAction::ForceSynchronized) {
        // Synchronized=2 ("up to date, no wait") avoids the wait dialog: some
        // Steam builds treat Disabled=0 as "needs check" and still show it.
        const auto res = static_cast<std::int32_t>(cloud::ERemoteSyncState::Synchronized);
        const auto count = g_state.cloudGate.syncStateBlocks.fetch_add(1, std::memory_order_relaxed) + 1;
        const std::string detail = "returned=2/synchronized sync_blocks=" + std::to_string(count);
        LogCloudGateTransition(appId, cloud::CloudGateStage::GetSyncState, cloud::CloudGateOutcome::Block,
                               d.ownershipClass, detail.c_str(), "cloud_state_blocked");
        return res;
    }
    const std::int32_t raw = o_GetRemoteStorageSyncState ? o_GetRemoteStorageSyncState(rs, appId)
                                                         : static_cast<std::int32_t>(cloud::ERemoteSyncState::Unknown);
    if (in.IsInteresting()) {
        const std::string detail = "raw=" + std::to_string(raw) + "/" + cloud::RemoteSyncStateName(raw);
        LogCloudGateTransition(appId, cloud::CloudGateStage::GetSyncState, cloud::CloudGateOutcome::Passthrough,
                               d.ownershipClass, detail.c_str());
    }
    return raw;
}
std::int32_t h_GetLastKnownSyncState(void* rs, AppId appId) {
    const auto in = ReadCloudGateInputs(appId);
    const auto d = cloud::EvaluateCloudGate(in);
    if (d.syncState == cloud::CloudSyncAction::ForceSynchronized) {
        // RunAutoCloudOnAppExit still writes localconfig.vdf last_sync_state=changeslocally
        // when sync is disabled; returning Synchronized=2 prevents Steam from reporting
        // OutOfSync on both direct IPC queries and internal CUserRemoteStorage reads.
        const auto res = static_cast<std::int32_t>(cloud::ERemoteSyncState::Synchronized);
        const auto count = g_state.cloudGate.syncStateBlocks.fetch_add(1, std::memory_order_relaxed) + 1;
        const std::string detail = "returned=2/synchronized sync_blocks=" + std::to_string(count);
        LogCloudGateTransition(appId, cloud::CloudGateStage::GetLastKnownSyncState, cloud::CloudGateOutcome::Block,
                               d.ownershipClass, detail.c_str(), "cloud_last_sync_blocked");
        return res;
    }
    const std::int32_t raw = o_GetLastKnownSyncState ? o_GetLastKnownSyncState(rs, appId)
                                                     : static_cast<std::int32_t>(cloud::ERemoteSyncState::Unknown);
    if (in.IsInteresting()) {
        const std::string detail = "raw=" + std::to_string(raw) + "/" + cloud::RemoteSyncStateName(raw);
        LogCloudGateTransition(appId, cloud::CloudGateStage::GetLastKnownSyncState,
                               cloud::CloudGateOutcome::Passthrough, d.ownershipClass, detail.c_str());
    }
    return raw;
}
bool h_CloseAppCloud(void* rs, AppId appId) {
    const auto in = ReadCloudGateInputs(appId);
    const auto d = cloud::EvaluateCloudGate(in);
    if (d.closeCloud == cloud::CloudCloseAction::ImmediateSuccess) {
        LogCloudGateTransition(appId, cloud::CloudGateStage::CloseAppCloud, cloud::CloudGateOutcome::Block,
                               d.ownershipClass, "returned=true", "cloud_close_blocked");
        return true;
    }
    const bool raw = o_CloseAppCloud ? o_CloseAppCloud(rs, appId) : true;
    if (in.IsInteresting()) {
        LogCloudGateTransition(appId, cloud::CloudGateStage::CloseAppCloud, cloud::CloudGateOutcome::Passthrough,
                               d.ownershipClass, raw ? "raw=true" : "raw=false");
    }
    return raw;
}

} // namespace

cloud::CloudGateInputs ReadCloudGateInputs(steam::AppId appId) {
    cloud::CloudGateInputs in{};
    in.managed = luadata::HasDepot(appId);
    in.tracked = luadata::IsConfigured(appId);
    in.owned = luadata::IsOwned(appId);
    // The behaviour keys on the licence, never on Aether's cosmetic owner
    // banner: a banner app is a managed app whose cloud gate is the usual one,
    // and the class a support log reads must say so.
    in.familyShared = luadata::IsRealFamilyShare(appId);
    return in;
}

void LogCloudGateTransition(steam::AppId appId, cloud::CloudGateStage stage, cloud::CloudGateOutcome outcome,
                            const char* ownershipClass, const char* detail, const char* diagTag) {
    cloud::CloudGateLogTransition tr{};
    {
        std::lock_guard<std::mutex> lk(g_state.cloudGate.logMutex);
        tr = g_state.cloudGate.tracker.Record(appId, stage, outcome, ownershipClass);
    }
    if (tr.capacityReached) {
        AC_LOG_WARN_ONCE(kModule,
                         "CloudGate log tracker reached capacity (%zu entries); new (app, stage) pairs stay silent.",
                         cloud::CloudGateLogTracker::kMaxTrackedEntries);
        return;
    }
    if (!tr.shouldLog)
        return;

    const char* stageName = cloud::CloudGateStageName(stage);
    const char* outcomeName = cloud::CloudGateOutcomeName(outcome);
    const char* cls = ownershipClass ? ownershipClass : "unknown";
    const char* extra = (detail && *detail) ? detail : "";
    if (tr.isTransition) {
        AC_LOG_INFO(kModule, "CloudGate stage=%s appid=%u class=%s action=%s transition=%s(%s)->%s(%s)%s%s", stageName,
                    appId, cls, outcomeName, cloud::CloudGateOutcomeName(tr.previousOutcome), tr.previousClass,
                    outcomeName, cls, *extra ? " " : "", extra);
    } else {
        AC_LOG_INFO(kModule, "CloudGate stage=%s appid=%u class=%s action=%s%s%s", stageName, appId, cls, outcomeName,
                    *extra ? " " : "", extra);
    }
    if (diagTag && *diagTag) {
        diag::Record(diagTag, std::string(stageName) + " appid=" + std::to_string(appId) + " class=" + cls);
    }
}

void RegisterLicenseHooks(HMODULE steamclient) {
    if (!steamclient) {
        AC_LOG_ERROR(kModule, "steamclient module null");
        return;
    }
    AC_LOG_INFO(kModule, "Registering license/cloud compatibility hooks (including GetLastKnownSyncState).");

    // Address data is owned entirely by PatternEngine (see HookPattern): it
    // resolves every hook address from the per-build TOML pattern tables.
    // Entries missing from the TOML are skipped and reported in status/log
    // diagnostics.
    HookPattern("OptedInMask", "steamclient", steamclient, o_OptedInMask, h_OptedInMask);
    HookPattern("RequiresLegacyCDKey", "steamclient", steamclient, o_RequiresLegacyCDKey, h_RequiresLegacyCDKey);
    HookPattern("IsCloudEnabledForApp", "steamclient", steamclient, o_IsCloudEnabledForApp, h_IsCloudEnabledForApp);
    HookPattern("GetRemoteStorageSyncState", "steamclient", steamclient, o_GetRemoteStorageSyncState,
                h_GetRemoteStorageSyncState);
    HookPattern("GetLastKnownSyncState", "steamclient", steamclient, o_GetLastKnownSyncState, h_GetLastKnownSyncState);
    HookPattern("CloseAppCloud", "steamclient", steamclient, o_CloseAppCloud, h_CloseAppCloud);

    // Final per-hook status is reported by HookManager::InstallAll() and
    // StatusWriter reads g_state.hookManager directly — no local summary
    // here, mirroring the other Register*Hooks modules.
}

void ShutdownLicenseHooks() { StopCdKeySummary(); }
} // namespace ac::hooks
