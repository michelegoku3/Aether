#include "pch.h"
#include "hooks/steamui/SteamUICloudHooks.h"

#include "core/AetherCoreState.h"
#include "core/Logger.h"
#include "core/SteamTypes.h"
#include "hooks/steamclient/CloudGatePolicy.h"
#include "hooks/steamclient/LicenseHooks.h"

#include <cstdint>
#include <string>

namespace ac::hooks::steamui {
namespace {

constexpr const char* kModule = "SteamUI.Cloud";

using BulkIsCloudEnabledForApp_t = bool (*)(void*, steam::AppId);
BulkIsCloudEnabledForApp_t o_BulkIsCloudEnabledForApp = nullptr;

using BulkGetLastKnownSyncState_t = std::int32_t (*)(void*, steam::AppId);
BulkGetLastKnownSyncState_t o_BulkGetLastKnownSyncState = nullptr;

bool h_BulkIsCloudEnabledForApp(void* self, steam::AppId appId) {
    const auto in = ReadCloudGateInputs(appId);
    const auto d = cloud::EvaluateCloudGate(in);
    if (d.uiBulkCloudEnabled == cloud::CloudEnabledAction::Block) {
        const auto uiBlocks = g_state.cloudGate.uiBulkBlocks.fetch_add(1, std::memory_order_relaxed) + 1;
        g_state.cloudGate.totalBlocks.fetch_add(1, std::memory_order_relaxed);
        const std::string detail = "returned=false ui_bulk_blocks=" + std::to_string(uiBlocks);
        LogCloudGateTransition(appId, cloud::CloudGateStage::UiBulkIsCloudEnabled, cloud::CloudGateOutcome::Block,
                               d.ownershipClass, detail.c_str(), "cloud_ui_blocked");
        return false;
    }
    // Never hold g_state.cloudGate.logMutex across o_BulkIsCloudEnabledForApp:
    // when the bulk map is null, SteamUI falls back to IClientRemoteStorage::IsCloudEnabledForApp.
    const bool raw = o_BulkIsCloudEnabledForApp ? o_BulkIsCloudEnabledForApp(self, appId) : true;
    if (in.IsInteresting()) {
        LogCloudGateTransition(appId, cloud::CloudGateStage::UiBulkIsCloudEnabled, cloud::CloudGateOutcome::Passthrough,
                               d.ownershipClass, raw ? "raw=true" : "raw=false");
    }
    return raw;
}

std::int32_t h_BulkGetLastKnownSyncState(void* self, steam::AppId appId) {
    const auto in = ReadCloudGateInputs(appId);
    const auto d = cloud::EvaluateCloudGate(in);
    if (d.syncState == cloud::CloudSyncAction::ForceSynchronized) {
        const auto res = static_cast<std::int32_t>(cloud::ERemoteSyncState::Synchronized);
        const auto uiBlocks = g_state.cloudGate.uiBulkBlocks.fetch_add(1, std::memory_order_relaxed) + 1;
        g_state.cloudGate.syncStateBlocks.fetch_add(1, std::memory_order_relaxed);
        const std::string detail = "returned=2/synchronized ui_bulk_blocks=" + std::to_string(uiBlocks);
        LogCloudGateTransition(appId, cloud::CloudGateStage::UiBulkGetLastKnownSyncState,
                               cloud::CloudGateOutcome::Block, d.ownershipClass, detail.c_str(),
                               "cloud_ui_sync_blocked");
        return res;
    }
    // Never hold g_state.cloudGate.logMutex across o_BulkGetLastKnownSyncState:
    // when the bulk map is null, SteamUI falls back to IClientRemoteStorage::GetLastKnownSyncState.
    const std::int32_t raw = o_BulkGetLastKnownSyncState ? o_BulkGetLastKnownSyncState(self, appId)
                                                         : static_cast<std::int32_t>(cloud::ERemoteSyncState::Unknown);
    if (in.IsInteresting()) {
        const std::string detail = "raw=" + std::to_string(raw) + "/" + cloud::RemoteSyncStateName(raw);
        LogCloudGateTransition(appId, cloud::CloudGateStage::UiBulkGetLastKnownSyncState,
                               cloud::CloudGateOutcome::Passthrough, d.ownershipClass, detail.c_str());
    }
    return raw;
}

} // namespace

void InstallCloudHooks() {
    const HMODULE steamui = g_state.steamuiModule.load(std::memory_order_acquire);
    if (!steamui)
        return;
    const bool enabledQueued = o_BulkIsCloudEnabledForApp != nullptr ||
                               g_state.hookManager.TryHook("BulkIsCloudEnabledForApp", "steamui", steamui,
                                                           o_BulkIsCloudEnabledForApp, h_BulkIsCloudEnabledForApp);
    const bool syncQueued = o_BulkGetLastKnownSyncState != nullptr ||
                            g_state.hookManager.TryHook("BulkGetLastKnownSyncState", "steamui", steamui,
                                                        o_BulkGetLastKnownSyncState, h_BulkGetLastKnownSyncState);
    AC_LOG_INFO(kModule, "SteamUI bulk cloud hooks queued: BulkIsCloudEnabledForApp=%d BulkGetLastKnownSyncState=%d.",
                enabledQueued ? 1 : 0, syncQueued ? 1 : 0);
}

bool SteamUiCloudHooksInstalled() {
    return o_BulkIsCloudEnabledForApp != nullptr || o_BulkGetLastKnownSyncState != nullptr;
}

} // namespace ac::hooks::steamui
