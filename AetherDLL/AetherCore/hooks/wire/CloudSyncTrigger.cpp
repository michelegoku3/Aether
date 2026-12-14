#include "pch.h"
#include "hooks/wire/CloudSyncTrigger.h"

#include <filesystem>
#include <string>
#include <vector>

#include "core/Logger.h"
#include "core/Settings.h"
#include "hooks/wire/BackupIo.h"
#include "scripting/LuaData.h"
#include "utils/WinFile.h"

namespace ac::hooks::CloudSyncTrigger {
namespace {

constexpr const char* kModule = "Wire.CloudSync";

std::wstring Utf8ToWide(const std::string& utf8) {
    if (utf8.empty()) {
        return {};
    }
    const int needed = MultiByteToWideChar(CP_UTF8, 0, utf8.data(), static_cast<int>(utf8.size()), nullptr, 0);
    if (needed <= 0) {
        return {};
    }
    std::wstring wide(static_cast<std::size_t>(needed), L'\0');
    MultiByteToWideChar(CP_UTF8, 0, utf8.data(), static_cast<int>(utf8.size()), wide.data(), needed);
    return wide;
}

} // namespace

void OnManagedGameExited(steam::AppId appId) {
    const auto settings = Settings::Snapshot();
    const bool enabled = settings && settings->cloudAutoSyncOnExit;
    const bool managed = appId != 0 && luadata::HasDepot(appId);
    const std::string deskDataDir = ac::backup::io::CachedDeskDataDir();

    const CloudSyncLaunchPlan plan = PlanCloudSyncLaunch(enabled, managed, appId, deskDataDir);
    if (!plan.shouldLaunch) {
        return;
    }

    std::error_code ec;
    const auto exeFsPath = winfile::ToPath(plan.exePath);
    if (!std::filesystem::is_regular_file(exeFsPath, ec)) {
        AC_LOG_DEBUG(kModule, "Auto-sync skipped for app %u: %s not found.", appId, plan.exePath.c_str());
        return;
    }

    const std::wstring exeWide = Utf8ToWide(plan.exePath);
    const std::wstring cmdWide = Utf8ToWide(plan.commandLine);
    if (exeWide.empty() || cmdWide.empty()) {
        return;
    }

    std::vector<wchar_t> cmdBuf(cmdWide.begin(), cmdWide.end());
    cmdBuf.push_back(L'\0');

    STARTUPINFOW si{};
    si.cb = sizeof(si);
    PROCESS_INFORMATION pi{};

    const BOOL ok = CreateProcessW(exeWide.c_str(), cmdBuf.data(), nullptr, nullptr, FALSE,
                                   CREATE_NO_WINDOW | DETACHED_PROCESS, nullptr, nullptr, &si, &pi);
    if (!ok) {
        AC_LOG_WARN(kModule, "Failed to launch headless cloud sync for app %u (err=%lu).", appId, GetLastError());
        return;
    }

    CloseHandle(pi.hThread);
    CloseHandle(pi.hProcess);
    AC_LOG_INFO(kModule, "Triggered headless cloud sync for managed app %u.", appId);
}

} // namespace ac::hooks::CloudSyncTrigger
