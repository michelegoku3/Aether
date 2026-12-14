#pragma once

#include <cstdint>
#include <string>

#include "core/SteamTypes.h"

namespace ac::hooks::CloudSyncTrigger {

struct CloudSyncLaunchPlan {
    bool shouldLaunch = false;
    std::string exePath;
    std::string commandLine;
};

// Pure launch-decision policy shared with unit tests (no Windows API calls).
// Resolves `<install_root>\AetherDesk.exe` as the sibling of `<AetherData>`.
inline CloudSyncLaunchPlan PlanCloudSyncLaunch(bool autoSyncEnabled, bool isManagedApp, std::uint32_t appId,
                                               const std::string& deskDataDir) {
    CloudSyncLaunchPlan plan;
    if (!autoSyncEnabled || !isManagedApp || appId == 0 || deskDataDir.empty()) {
        return plan;
    }

    std::string trimmed = deskDataDir;
    while (!trimmed.empty() && (trimmed.back() == '\\' || trimmed.back() == '/')) {
        trimmed.pop_back();
    }
    const std::size_t sep = trimmed.find_last_of("\\/");
    if (sep == std::string::npos || sep == 0) {
        return plan;
    }

    const std::string installRoot = trimmed.substr(0, sep);
    plan.shouldLaunch = true;
    plan.exePath = installRoot + "\\AetherDesk.exe";
    plan.commandLine = "\"" + plan.exePath + "\" --cloud-sync-app " + std::to_string(appId);
    return plan;
}

// Invoked when a managed game session ends. Spawns a detached, windowless
// `AetherDesk.exe --cloud-sync-app <appId>` when `[cloud] auto_sync_on_exit`
// is enabled and `desk_path.cfg` resolves to a valid AetherDesk installation.
void OnManagedGameExited(steam::AppId appId);

} // namespace ac::hooks::CloudSyncTrigger
