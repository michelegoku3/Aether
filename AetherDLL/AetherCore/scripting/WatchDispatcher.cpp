#include "pch.h"
#include "scripting/WatchDispatcher.h"

#include <algorithm>
#include <cctype>
#include <charconv>
#include <cstdint>
#include <filesystem>
#include <fstream>
#include <iterator>
#include <map>
#include <optional>
#include <string>
#include <string_view>
#include <unordered_set>
#include <vector>

#include "core/AetherCoreState.h"
#include "core/AppManifestOwner.h"
#include "core/Logger.h"
#include "diagnostics/StatusWriter.h"
#include "family/FamilyLenders.h"
#include "hooks/ipc/PipeWatch.h"
#include "hooks/license/LicenseManager.h"
#include "hooks/steamui/AppOverviewHooks.h"
#include "hooks/steamui/AppOverviewPolicy.h"
#include "hooks/steamui/AppRecheckPolicy.h"
#include "hooks/steamui/CdpDiscovery.h"
#include "hooks/steamui/StoreUiBridge.h"
#include "hooks/wire/AchievementUi.h"
#include "hooks/wire/ManifestRestore.h"
#include "hooks/wire/ProductInfoRequest.h"
#include "hooks/wire/UninstallCleanup.h"
#include "network/ManifestFetch.h"
#include "scripting/LuaData.h"
#include "scripting/RetiredDepotKeys.h"
#include "scripting/ScriptEngine.h"
#include "utils/Paths.h"
#include "utils/SmartIdLog.h"
#include "utils/WinFile.h"
#include "utils/WorkshopAcf.h"

namespace fs = std::filesystem;

namespace ac::dirwatch::dispatch {
namespace {

constexpr const char* kModule = "DirWatch";

std::optional<std::uint32_t> AppIdFromManifestPath(const fs::path& path) {
    if (!IsAppManifestPath(path))
        return std::nullopt;
    const std::string stem = path.stem().string();
    constexpr std::size_t prefixLength = sizeof("appmanifest_") - 1;
    std::uint32_t appId = 0;
    const char* begin = stem.data() + prefixLength;
    const char* end = stem.data() + stem.size();
    const auto result = std::from_chars(begin, end, appId);
    if (result.ec != std::errc{} || result.ptr != end || appId == 0)
        return std::nullopt;
    return appId;
}

constexpr std::size_t kMaxWorkshopPrefetchPerScan = 64;

// ---- Pin diff around a Lua reload ------------------------------------------
// A version apply rewrites the Lua and nothing else, and the client may keep
// the plan it built before the reload: an app whose pins moved keeps showing the
// build it already has until its own thread is asked to look again. These
// helpers turn the file's two snapshots into the per-app before/after the policy
// compares.

using PinSnapshot = std::map<steam::AppId, std::vector<luadata::PinnedDepot>>;

hooks::steamui::policy::PinSet ToPinSet(const std::vector<luadata::PinnedDepot>& pins) {
    hooks::steamui::policy::PinSet rows;
    rows.reserve(pins.size());
    for (const auto& pin : pins)
        rows.push_back({pin.depot, pin.gid});
    return rows;
}

// Both directions of the union are changes. A root the file stopped advertising
// lives only in `before` (a removed .lua reports every app it used to pin), and
// one it started advertising lives only in `after`; an empty side is a real
// snapshot, not "no information", so the policy sees a full pin removal. An app
// only in `after` was not configured before the reload, which the policy needs
// even when the file pins nothing.
void AppendPinChanges(const PinSnapshot& before, const PinSnapshot& after,
                      std::vector<hooks::steamui::policy::PinChange>& changes) {
    for (const auto& [app, pins] : before) {
        const auto afterIt = after.find(app);
        changes.push_back({app, ToPinSet(pins),
                           afterIt != after.end() ? ToPinSet(afterIt->second) : hooks::steamui::policy::PinSet{},
                           true});
    }
    for (const auto& [app, pins] : after) {
        if (!before.count(app))
            changes.push_back({app, {}, ToPinSet(pins), false});
    }
}

void ApplyLuaPostReload(std::size_t changeCount, bool recheckPins, const std::vector<steam::AppId>& removalRoots,
                        const std::vector<hooks::steamui::policy::PinChange>& pinChanges) {
    // Persist any keys retired by this reload before Steam starts or
    // defers its Reconfiguring teardown, so they survive a restart.
    ac::retiredkeys::PersistFromMemory();
    diag::Record("lua_hot_reload", std::to_string(changeCount) + " change(s)");
    hooks::LicenseManager::NotifyLicenseChanged();
    // A new .lua app needs its AppInfo before Steam lists it and its
    // achievement schema before the user opens its page; both queues
    // deduplicate per app, so an unrelated reload stays a no-op.
    const std::vector<steam::AppId> libraryApps = luadata::LibraryAppIds();
    hooks::productinfo::RequestAll(libraryApps);
    ac::achieve::PrefetchApps(libraryApps, "hot-reload");
    // A root taken away by this batch and named by no script any more is
    // verified on BMainLoop after package-0 pruning before retiring its
    // SteamUI card: a legit-owned or Steam-family-shared app keeps its card.
    std::vector<steam::AppId> retiredRoots;
    if (!removalRoots.empty()) {
        const std::vector<steam::AppId> configured = luadata::AllDepotIds();
        const std::unordered_set<steam::AppId> configuredAfter(configured.begin(), configured.end());
        retiredRoots = hooks::steamui::policy::RetiredRoots(removalRoots, configuredAfter);
        if (!retiredRoots.empty()) {
            hooks::LicenseManager::RequestRetireAppsAfterReload(retiredRoots);
            AC_LOG_INFO(kModule, "Queued post-reload ownership check before retiring %zu removed root app(s).",
                        retiredRoots.size());
        }
    }
    // After the license pass, so the client sees the new ownership answer
    // together with the new intent. Removed roots wait for BMainLoop's
    // ownership verification above before requesting a SteamUI recheck.
    if (recheckPins) {
        std::vector<steam::AppId> rechecks = hooks::steamui::policy::SelectRecheck(pinChanges, {});
        if (!retiredRoots.empty()) {
            const std::unordered_set<steam::AppId> retiredSet(retiredRoots.begin(), retiredRoots.end());
            rechecks.erase(std::remove_if(rechecks.begin(), rechecks.end(),
                                          [&retiredSet](steam::AppId id) { return retiredSet.count(id) != 0; }),
                           rechecks.end());
        }
        if (!rechecks.empty()) {
            hooks::steamui::RequestAppRecheck(rechecks);
            AC_LOG_INFO(kModule, "Recheck requested for %zu app(s) after the Lua reload.", rechecks.size());
        }
    }
    logutil::ResetAllIdLogSessions();
    log::ResetDedup();
    pipewatch::ResetSessionTracking();
    status::Write();
    ac::steamui::store::OnLibraryChanged();
    AC_LOG_INFO(kModule, "Lua hot-reload refresh complete.");
}

void ApplyAppManifestEffects(std::vector<std::uint32_t>& removedApps, bool manifestChanged) {
    std::sort(removedApps.begin(), removedApps.end());
    removedApps.erase(std::unique(removedApps.begin(), removedApps.end()), removedApps.end());
    for (const std::uint32_t appId : removedApps) {
        AC_LOG_INFO(kModule, "Detected removal of Steam appmanifest_%u.acf; restoring backed-up manifests.", appId);
        hooks::ManifestRestore::RestoreMissingManifestsForApp(appId);
        hooks::UninstallCleanup::OnAppManifestRemoved(appId);
    }

    // Steam rewrites AppState.LastOwner whenever it writes app state (install,
    // update, validate) with the account that is active at that moment. Re-apply
    // the owner policy after any manifest write so another account's session
    // cannot leave the "From the library of <account>" banner behind.
    // Idempotent: when the recorded owner already matches the policy, the pass
    // writes nothing and this does not loop.
    if (manifestChanged) {
        ac::appmanifest::RequestOwnerApply();
        hooks::UninstallCleanup::IndexInstalledAcfs();
    }
    if (manifestChanged || !removedApps.empty())
        ac::retiredkeys::PruneAgainstInstalledAcfs();
}

} // namespace

bool IsLuaPath(const fs::path& path) { return paths::HasExtension(path, ".lua"); }

bool IsAppManifestPath(const fs::path& path) {
    if (!paths::HasExtension(path, ".acf"))
        return false;
    std::string stem = path.stem().string();
    constexpr std::string_view prefix = "appmanifest_";
    if (stem.size() <= prefix.size())
        return false;
    for (std::size_t i = 0; i < prefix.size(); ++i) {
        const char actual = static_cast<char>(std::tolower(static_cast<unsigned char>(stem[i])));
        if (actual != prefix[i])
            return false;
    }
    for (std::size_t i = prefix.size(); i < stem.size(); ++i) {
        if (stem[i] < '0' || stem[i] > '9')
            return false;
    }
    return true;
}

bool IsWorkshopManifestPath(const fs::path& path) { return workshopacf::AppIdFromWorkshopAcfPath(path).has_value(); }

void PrefetchWorkshopAcf(const std::string& path) {
    const auto appId = workshopacf::AppIdFromWorkshopAcfPath(winfile::ToPath(path));
    if (!appId || !luadata::HasDepot(*appId))
        return;

    std::ifstream input(winfile::ToPath(path), std::ios::binary);
    if (!input.is_open())
        return;
    const std::string content((std::istreambuf_iterator<char>(input)), std::istreambuf_iterator<char>());
    if (content.empty())
        return;

    const std::vector<std::uint64_t> pending = workshopacf::ExtractPendingWorkshopManifests(content);
    if (pending.empty())
        return;

    std::size_t queued = 0;
    std::size_t alreadyLocal = 0;
    const std::size_t limit = std::min(pending.size(), kMaxWorkshopPrefetchPerScan);
    for (std::size_t i = 0; i < limit; ++i) {
        const std::uint64_t gid = pending[i];
        if (manifestfetch::HasLocalManifest(gid, *appId)) {
            ++alreadyLocal;
        } else {
            manifestfetch::EnsureManifestAvailable(*appId, *appId, gid);
            ++queued;
        }
    }
    if (queued > 0) {
        AC_LOG_INFO(kModule, "Workshop ACF prefetch app=%u: pending=%zu queued=%zu already_local=%zu.", *appId,
                    pending.size(), queued, alreadyLocal);
    } else {
        AC_LOG_DEBUG(kModule, "Workshop ACF prefetch app=%u: pending=%zu queued=0 already_local=%zu.", *appId,
                     pending.size(), alreadyLocal);
    }
}

void ApplyChanges(const std::unordered_map<std::string, DWORD>& acc, const std::vector<std::string>& order) {
    if (order.empty())
        return;
    AC_LOG_INFO(kModule, "Processing %zu watched change(s).", order.size());

    // A build without the recheck pair never pays for the snapshots: the diff
    // exists only to feed it.
    const bool recheckPins = hooks::steamui::AppRecheckSupported();
    std::vector<hooks::steamui::policy::PinChange> pinChanges;

    bool luaChanged = false;
    bool manifestChanged = false;
    std::vector<std::uint32_t> removedApps;
    // Library roots a removed `.lua` used to advertise. Filtered after the whole
    // batch, because a rename or an atomic replace re-adds the file in the same
    // batch and that root must not be retired.
    std::vector<steam::AppId> removalRoots;
    for (const std::string& path : order) {
        const DWORD action = acc.at(path);
        const fs::path widePath = winfile::ToPath(path);
        if (workshopacf::AppIdFromWorkshopAcfPath(widePath).has_value()) {
            if (action != FILE_ACTION_REMOVED && action != FILE_ACTION_RENAMED_OLD_NAME) {
                PrefetchWorkshopAcf(path);
            }
            continue;
        }
        if (IsAppManifestPath(widePath)) {
            if (action == FILE_ACTION_REMOVED || action == FILE_ACTION_RENAMED_OLD_NAME) {
                if (const auto appId = AppIdFromManifestPath(widePath)) {
                    removedApps.push_back(*appId);
                }
            } else {
                manifestChanged = true;
            }
            continue;
        }

        luaChanged = true;
        // Snapshots are copies taken under the Lua shared lock: no reference may
        // survive into the parse, which unloads and re-records this file's
        // contributions under the unique lock.
        //
        // Taken even without the recheck pair: a retirement needs the roots of a
        // removed file, and its set survives a late hook install.
        const PinSnapshot beforePins = luadata::PinsByLibraryAppForFile(path);
        const bool removed = action == FILE_ACTION_REMOVED || action == FILE_ACTION_RENAMED_OLD_NAME;
        if (removed) {
            for (const auto& entry : beforePins)
                removalRoots.push_back(entry.first);
            script::UnloadFile(path);
        } else {
            script::ParseFile(path);
        }
        if (recheckPins)
            AppendPinChanges(beforePins, luadata::PinsByLibraryAppForFile(path), pinChanges);
    }

    if (luaChanged)
        ApplyLuaPostReload(order.size(), recheckPins, removalRoots, pinChanges);
    ApplyAppManifestEffects(removedApps, manifestChanged);
}

void OnSettingsReloaded(const std::shared_ptr<const Settings>& previousSettings,
                        const std::shared_ptr<const Settings>& currentSettings) {
    if (currentSettings == previousSettings)
        return;
    status::Write();
    const bool libraryChanged =
        !previousSettings || !currentSettings ||
        previousSettings->libraryOwnerBanner != currentSettings->libraryOwnerBanner ||
        previousSettings->libraryOwnerBannerApps != currentSettings->libraryOwnerBannerApps ||
        previousSettings->libraryOwnerBannerSteamId != currentSettings->libraryOwnerBannerSteamId;
    if (libraryChanged && currentSettings) {
        AC_LOG_INFO(kModule,
                    "Library banner settings reloaded (enabled=%d, apps=%zu, owner=%llu); re-applying "
                    "owner policy and refreshing family lenders.",
                    currentSettings->libraryOwnerBanner ? 1 : 0, currentSettings->libraryOwnerBannerApps.size(),
                    static_cast<unsigned long long>(currentSettings->libraryOwnerBannerSteamId));
        ac::appmanifest::RequestOwnerApply();
        ac::family::RequestRefresh();
    }
    const bool storeBtnChanged = !previousSettings || !currentSettings ||
                                 previousSettings->steamStoreAddButton != currentSettings->steamStoreAddButton;
    if (storeBtnChanged && currentSettings) {
        AC_LOG_INFO(kModule, "Steam Store Add button setting reloaded (enabled=%d).",
                    currentSettings->steamStoreAddButton ? 1 : 0);
        if (currentSettings->steamStoreAddButton) {
            ac::steamui::cdp::EnsureCdpMarkerJunction(g_state.steamInstallPath);
        }
        ac::steamui::store::OnSettingChanged(currentSettings->steamStoreAddButton);
    }
}

} // namespace ac::dirwatch::dispatch
