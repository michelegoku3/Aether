#include "pch.h"
#include "hooks/wire/UninstallCleanup.h"

#include <chrono>
#include <filesystem>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include "core/AetherCoreState.h"
#include "core/Logger.h"
#include "core/UninstallCleanupPolicy.h"
#include "core/Workers.h"
#include "scripting/LuaData.h"
#include "utils/SteamLibraryPaths.h"
#include "utils/Strings.h"
#include "utils/WinFile.h"

namespace ac::hooks::UninstallCleanup {
namespace {

constexpr const char* kModule = "UninstallCleanup";
constexpr int kDebounceMs = 1500;
constexpr int kRetryDelayMs = 1000;
constexpr int kMaxRemoveAttempts = 3;
constexpr int kWaitSliceMs = 100;

struct DirStats {
    std::size_t files = 0;
    std::uint64_t bytes = 0;
};

DirStats MeasureDir(const std::filesystem::path& root) {
    DirStats stats;
    std::error_code ec;
    for (auto it = std::filesystem::recursive_directory_iterator(
             root, std::filesystem::directory_options::skip_permission_denied, ec);
         !ec && it != std::filesystem::recursive_directory_iterator(); it.increment(ec)) {
        std::error_code stEc;
        if (it->is_symlink(stEc) || stEc)
            continue;
        if (it->is_regular_file(stEc) && !stEc) {
            ++stats.files;
            const auto sz = it->file_size(stEc);
            if (!stEc)
                stats.bytes += sz;
        }
    }
    return stats;
}

bool WaitInterruptible(int totalMs, steam::AppId appId, std::uint64_t expectedGen) {
    int remaining = totalMs;
    while (remaining > 0) {
        if (g_state.shuttingDown.load(std::memory_order_acquire))
            return false;
        {
            std::lock_guard<std::mutex> lock(g_state.uninstallCleanup.mutex);
            const auto it = g_state.uninstallCleanup.generationByApp.find(appId);
            if (it == g_state.uninstallCleanup.generationByApp.end() || it->second != expectedGen)
                return false;
        }
        const int slice = remaining < kWaitSliceMs ? remaining : kWaitSliceMs;
        std::this_thread::sleep_for(std::chrono::milliseconds(slice));
        remaining -= slice;
    }
    return !g_state.shuttingDown.load(std::memory_order_acquire);
}

CleanupSummary ExecuteCleanup(steam::AppId appId, const std::vector<std::string>& steamAppsDirs,
                              const std::vector<ac::cleanup::policy::InstalledLocation>& candidates, bool allowRetries,
                              std::uint64_t expectedGen) {
    CleanupSummary summary;
    if (appId == 0 || candidates.empty())
        return summary;

    bool acfStillPresent = false;
    const auto activeDirs = ac::cleanup::policy::CollectActiveGameDirs(steamAppsDirs, appId, acfStillPresent);
    if (acfStillPresent) {
        AC_LOG_DEBUG(kModule, "App %u: appmanifest_%u.acf still present (atomic rewrite/reinstall); skipping cleanup.",
                     appId, appId);
        summary.skipped = candidates.size();
        return summary;
    }

    for (const auto& loc : candidates) {
        std::filesystem::path target;
        if (!ac::cleanup::policy::VerifySafeLeftoverTarget(winfile::ToPath(loc.steamAppsDir), loc.installDir,
                                                           activeDirs, target)) {
            ++summary.skipped;
            continue;
        }

        const DirStats before = MeasureDir(target);
        const std::string targetUtf8 = strings::Narrow(target.wstring());
        const int attempts = allowRetries ? kMaxRemoveAttempts : 1;
        bool removed = false;
        std::error_code lastEc;
        for (int attempt = 0; attempt < attempts; ++attempt) {
            std::error_code ec;
            std::filesystem::remove_all(target, ec);
            if (!ec && !std::filesystem::exists(target, ec)) {
                removed = true;
                break;
            }
            lastEc = ec;
            if (attempt + 1 < attempts && !WaitInterruptible(kRetryDelayMs, appId, expectedGen))
                break;
        }

        if (removed) {
            ++summary.removedDirs;
            summary.removedFiles += before.files;
            summary.removedBytes += before.bytes;
            AC_LOG_INFO(kModule, "App %u: removed leftover folder '%s' (%zu file(s), %llu bytes).", appId,
                        targetUtf8.c_str(), before.files, static_cast<unsigned long long>(before.bytes));
        } else {
            ++summary.errors;
            AC_LOG_WARN(kModule, "App %u: failed to remove leftover folder '%s' (err=%d).", appId, targetUtf8.c_str(),
                        lastEc.value());
        }
    }

    return summary;
}

} // namespace

void IndexInstalledAcfs() {
    if (g_state.steamInstallPath.empty())
        return;
    const auto steamAppsDirs = steamlibrary::SteamAppsDirs(g_state.steamInstallPath);
    auto scanned = ac::cleanup::policy::ScanInstalledApps(steamAppsDirs);

    std::lock_guard<std::mutex> lock(g_state.uninstallCleanup.mutex);
    for (auto& [appId, locs] : scanned) {
        auto& existing = g_state.uninstallCleanup.installedByApp[appId];
        for (auto& loc : locs) {
            if (std::find(existing.begin(), existing.end(), loc) == existing.end())
                existing.push_back(std::move(loc));
        }
    }
    AC_LOG_DEBUG(kModule, "Indexed %zu installed app(s) across %zu Steam library dir(s).", scanned.size(),
                 steamAppsDirs.size());
}

void OnAppManifestRemoved(steam::AppId appId) {
    if (appId == 0 || g_state.steamInstallPath.empty())
        return;
    if (!luadata::HasDepot(appId) && !luadata::IsConfigured(appId)) {
        AC_LOG_DEBUG(kModule, "App %u: not managed by Aether; skipping leftover cleanup.", appId);
        return;
    }

    std::vector<ac::cleanup::policy::InstalledLocation> candidates;
    std::uint64_t gen = 0;
    {
        std::lock_guard<std::mutex> lock(g_state.uninstallCleanup.mutex);
        gen = ++g_state.uninstallCleanup.generationByApp[appId];
        const auto it = g_state.uninstallCleanup.installedByApp.find(appId);
        if (it != g_state.uninstallCleanup.installedByApp.end())
            candidates = it->second;
    }

    if (candidates.empty()) {
        AC_LOG_DEBUG(kModule, "App %u: no cached installdir for removed ACF; skipping leftover cleanup.", appId);
        return;
    }

    const std::string steamInstallPath = g_state.steamInstallPath;
    workers::Submit([appId, gen, steamInstallPath, candidates = std::move(candidates)] {
        if (!WaitInterruptible(kDebounceMs, appId, gen)) {
            AC_LOG_DEBUG(kModule, "App %u: leftover cleanup cancelled before verification.", appId);
            return;
        }
        const auto steamAppsDirs = steamlibrary::SteamAppsDirs(steamInstallPath);
        const auto summary = ExecuteCleanup(appId, steamAppsDirs, candidates, /*allowRetries=*/true, gen);
        if (summary.removedDirs > 0) {
            std::lock_guard<std::mutex> lock(g_state.uninstallCleanup.mutex);
            if (g_state.uninstallCleanup.generationByApp[appId] == gen)
                g_state.uninstallCleanup.installedByApp.erase(appId);
        }
    });
}

CleanupSummary CleanupAppNowForTest(steam::AppId appId, const std::vector<std::string>& steamAppsDirs,
                                    const std::vector<ac::cleanup::policy::InstalledLocation>& candidates) {
    return ExecuteCleanup(appId, steamAppsDirs, candidates, /*allowRetries=*/false, 0);
}

} // namespace ac::hooks::UninstallCleanup
