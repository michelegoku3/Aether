#include "pch.h"
#include "scripting/DirWatch.h"

#include <algorithm>
#include <atomic>
#include <cctype>
#include <charconv>
#include <cstdint>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <iterator>
#include <map>
#include <optional>
#include <string>
#include <string_view>
#include <system_error>
#include <thread>
#include <unordered_map>
#include <unordered_set>
#include <vector>

#include "core/AetherCoreState.h"
#include "core/AppManifestOwner.h"
#include "core/Constants.h"
#include "core/Logger.h"
#include "core/Settings.h"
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
#include "scripting/ConflictingScripts.h"
#include "scripting/LuaData.h"
#include "scripting/RetiredDepotKeys.h"
#include "scripting/ScriptEngine.h"
#include "utils/Paths.h"
#include "utils/SmartIdLog.h"
#include "utils/Strings.h"
#include "utils/WinFile.h"
#include "utils/WorkshopAcf.h"

namespace fs = std::filesystem;

namespace ac::dirwatch {
namespace {

constexpr const char* kModule = "DirWatch";
// Sizing lives in core/Constants.h (single tunable file); aliases keep call
// sites short without re-declaring values.
constexpr DWORD kBufferBytes = constants::kDirWatchBufferBytes;
constexpr DWORD kDebounceMs = constants::kDirWatchDebounceMs;

// Module-owned lifecycle service. This is intentionally not in AetherCoreState:
// it is the private thread/control block for the directory watcher. Lua data
// mutated by the watcher lives in g_state.lua and is protected by LuaData.
struct WatcherService {
    std::atomic<bool> running{false};
    std::thread thread;
    std::vector<std::string> luaDirs;
    std::vector<std::string> acfDirs;
};
// Immortal holder on purpose (same pattern as Logger, StatusWriter and
// Workers): the DLL is pinned via PinSelf, so normal Steam ExitProcess runs
// CRT atexit without calling Stop(). Destroying a joinable std::thread there
// would invoke std::terminate() and stall Steam exit under WER.
WatcherService& Watch() {
    static auto* watch = new WatcherService();
    return *watch;
}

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

// Native path in, UTF-8 narrow out (path::string would decode via the ANSI
// codepage). All watch bookkeeping (knownFiles, change maps) is UTF-8;
// winfile::ToPath converts back at each filesystem boundary.
std::string NormalizedPath(const fs::path& path) {
    return ac::strings::Narrow(path.lexically_normal().make_preferred().wstring());
}

enum class SlotKind {
    Lua,
    AppManifest,
    WorkshopManifest,
};

struct Slot {
    std::string path;
    SlotKind kind = SlotKind::Lua;
    HANDLE dir = INVALID_HANDLE_VALUE;
    HANDLE event = nullptr;
    OVERLAPPED ov{};
    std::vector<std::uint8_t> buffer = std::vector<std::uint8_t>(kBufferBytes);
    std::unordered_set<std::string> knownFiles{};

    bool Open() {
        event = CreateEventA(nullptr, FALSE, FALSE, nullptr);
        if (!event)
            return false;
        ov = {};
        ov.hEvent = event;
        // UTF-8 in, *W at the boundary (Slot::path is UTF-8 narrow).
        const std::wstring wide = ac::strings::Widen(path);
        if (wide.empty())
            return false;
        dir = CreateFileW(wide.c_str(), FILE_LIST_DIRECTORY, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                          nullptr, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED, nullptr);
        if (dir == INVALID_HANDLE_VALUE) {
            CloseHandle(event);
            event = nullptr;
            return false;
        }
        return Arm();
    }

    bool Arm() {
        DWORD n = 0;
        BOOL ok = ReadDirectoryChangesW(dir, buffer.data(), kBufferBytes, FALSE,
                                        FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE, &n, &ov, nullptr);
        return ok || GetLastError() == ERROR_IO_PENDING;
    }

    bool AcceptName(const fs::path& name) const {
        switch (kind) {
        case SlotKind::Lua:
            return IsLuaPath(name);
        case SlotKind::AppManifest:
            return IsAppManifestPath(name);
        case SlotKind::WorkshopManifest:
            return workshopacf::AppIdFromWorkshopAcfPath(name).has_value();
        }
        return false;
    }

    bool Harvest(std::unordered_map<std::string, DWORD>& acc, std::vector<std::string>& order, bool& overflowed) {
        overflowed = false;
        DWORD n = 0;
        if (!GetOverlappedResult(dir, &ov, &n, FALSE)) {
            // Pending I/O is idle, not overflow: the directory simply had no
            // changes since Arm. Re-arming here would cancel the in-flight
            // notification and spin FullRescan on every quiet poll.
            if (GetLastError() == ERROR_IO_INCOMPLETE)
                return true;
            overflowed = true;
            Arm();
            return true;
        }
        if (n == 0) {
            overflowed = true;
            Arm();
            return true;
        }
        // Strict walk: every record must fit in the n bytes returned, offsets
        // must stay inside the buffer, and the name length must be sane.
        // Anything else is treated as overflow (FullRescan) rather than
        // trusting a corrupt notification. memcpy-out avoids unaligned reads:
        // the vector storage is only 1-byte aligned.
        const std::uint8_t* const base = buffer.data();
        const std::uint8_t* const end = base + n;
        std::uint32_t offset = 0;
        while (offset < n) {
            if (n - offset < sizeof(FILE_NOTIFY_INFORMATION)) {
                overflowed = true;
                break;
            }
            DWORD action = 0, nextOffset = 0, nameLen = 0;
            std::memcpy(&action, base + offset + offsetof(FILE_NOTIFY_INFORMATION, Action), sizeof(action));
            std::memcpy(&nextOffset, base + offset + offsetof(FILE_NOTIFY_INFORMATION, NextEntryOffset),
                        sizeof(nextOffset));
            std::memcpy(&nameLen, base + offset + offsetof(FILE_NOTIFY_INFORMATION, FileNameLength), sizeof(nameLen));
            const std::uint8_t* namePtr = base + offset + offsetof(FILE_NOTIFY_INFORMATION, FileName);
            if (nameLen % sizeof(wchar_t) != 0 || namePtr + nameLen > end) {
                overflowed = true;
                break;
            }
            // nextOffset is relative to the current record: it must advance
            // and stay inside the returned bytes (overflow-safe comparison).
            if (nextOffset != 0 && (nextOffset % sizeof(DWORD) != 0 || nextOffset >= n - offset)) {
                overflowed = true;
                break;
            }
            if (action == FILE_ACTION_ADDED || action == FILE_ACTION_MODIFIED || action == FILE_ACTION_REMOVED ||
                action == FILE_ACTION_RENAMED_NEW_NAME || action == FILE_ACTION_RENAMED_OLD_NAME) {
                std::wstring_view wname(reinterpret_cast<const wchar_t*>(namePtr), nameLen / sizeof(wchar_t));
                const std::string name = strings::Narrow(wname);
                if (name.empty()) {
                    AC_LOG_WARN(kModule, "Could not convert changed filename to UTF-8.");
                } else if (AcceptName(winfile::ToPath(name))) {
                    // Relative notification names may include subdirectories
                    // (recursive Lua watch): join, never strip to filename.
                    const std::string full = NormalizedPath(winfile::ToPath(path) / winfile::ToPath(name));
                    if (!acc.count(full))
                        order.push_back(full);
                    acc[full] = action;
                    if (action == FILE_ACTION_REMOVED || action == FILE_ACTION_RENAMED_OLD_NAME) {
                        knownFiles.erase(full);
                    } else {
                        knownFiles.insert(full);
                    }
                }
            }
            if (nextOffset == 0)
                break;
            offset += nextOffset;
        }
        if (overflowed)
            AC_LOG_WARN(kModule, "Notification bounds check failed; falling back to full rescan.");
        return Arm();
    }

    void Close() {
        if (dir != INVALID_HANDLE_VALUE) {
            CloseHandle(dir);
            dir = INVALID_HANDLE_VALUE;
        }
        if (event) {
            CloseHandle(event);
            event = nullptr;
        }
    }
};

std::unordered_set<std::string> EnumerateWatchedFiles(const Slot& slot) {
    std::unordered_set<std::string> out;
    std::error_code ec;
    if (slot.kind == SlotKind::AppManifest) {
        for (const auto& entry : fs::directory_iterator(winfile::ToPath(slot.path), ec)) {
            if (ec)
                break;
            if (entry.is_regular_file(ec) && !ec && IsAppManifestPath(entry.path())) {
                out.insert(NormalizedPath(entry.path()));
            }
        }
    } else if (slot.kind == SlotKind::WorkshopManifest) {
        for (const auto& entry : fs::directory_iterator(winfile::ToPath(slot.path), ec)) {
            if (ec)
                break;
            if (entry.is_regular_file(ec) && !ec && workshopacf::AppIdFromWorkshopAcfPath(entry.path()).has_value()) {
                out.insert(NormalizedPath(entry.path()));
            }
        }
    } else {
        for (const auto& entry : fs::recursive_directory_iterator(winfile::ToPath(slot.path), ec)) {
            if (ec)
                break;
            if (entry.is_regular_file(ec) && !ec && IsLuaPath(entry.path())) {
                out.insert(NormalizedPath(entry.path()));
            }
        }
    }
    return out;
}

constexpr std::size_t kMaxWorkshopPrefetchPerScan = 64;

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

void FullRescan(Slot& slot, std::unordered_map<std::string, DWORD>& acc, std::vector<std::string>& order) {
    AC_LOG_WARN(kModule, "Buffer overflow in '%s'; performing full rescan.", slot.path.c_str());
    diag::Record("dirwatch_overflow", slot.path);

    const std::unordered_set<std::string> current = EnumerateWatchedFiles(slot);
    for (const std::string& path : current) {
        if (!acc.count(path))
            order.push_back(path);
        acc[path] = FILE_ACTION_ADDED;
    }
    for (const std::string& oldPath : slot.knownFiles) {
        if (!current.count(oldPath)) {
            if (!acc.count(oldPath))
                order.push_back(oldPath);
            acc[oldPath] = FILE_ACTION_REMOVED;
        }
    }
    slot.knownFiles = current;
}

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
        if (workshopacf::AppIdFromWorkshopAcfPath(fs::path(path)).has_value()) {
            if (action != FILE_ACTION_REMOVED && action != FILE_ACTION_RENAMED_OLD_NAME) {
                PrefetchWorkshopAcf(path);
            }
            continue;
        }
        if (IsAppManifestPath(fs::path(path))) {
            if (action == FILE_ACTION_REMOVED || action == FILE_ACTION_RENAMED_OLD_NAME) {
                if (const auto appId = AppIdFromManifestPath(fs::path(path))) {
                    removedApps.push_back(*appId);
                }
            } else {
                manifestChanged = true;
            }
            continue;
        }

        // Snapshots are copies taken under the Lua shared lock: no reference may
        // survive into the parse, which unloads and re-records this file's
        // contributions under the unique lock.
        //
        // Taken even without the recheck pair: a retirement needs the roots of a
        // removed file, and its set survives a late hook install.
        const PinSnapshot beforePins = luadata::PinsByLibraryAppForFile(path);
        const bool removed = action == FILE_ACTION_REMOVED || action == FILE_ACTION_RENAMED_OLD_NAME;
        if (removed) {
            if (script::IsConflictingScriptPath(fs::path(path)) && beforePins.empty()) {
                // Deleting a conflicting script in ParseFile produces a follow-up
                // FILE_ACTION_REMOVED event; skip license reload because nothing
                // was ever loaded from this file.
                AC_LOG_DEBUG(kModule, "Ignoring removal event for unloaded conflicting script: %s", path.c_str());
                continue;
            }
            luaChanged = true;
            for (const auto& entry : beforePins)
                removalRoots.push_back(entry.first);
            script::UnloadFile(path);
        } else {
            if (!script::ParseFile(path) && beforePins.empty()) {
                // Conflicting script was blocked/removed before execution; avoid
                // triggering a spurious license reload.
                continue;
            }
            luaChanged = true;
        }
        if (recheckPins)
            AppendPinChanges(beforePins, luadata::PinsByLibraryAppForFile(path), pinChanges);
    }

    if (luaChanged) {
        // Persist any keys retired by this reload before Steam starts or
        // defers its Reconfiguring teardown, so they survive a restart.
        ac::retiredkeys::PersistFromMemory();
        diag::Record("lua_hot_reload", std::to_string(order.size()) + " change(s)");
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

void Run() {
    auto& watch = Watch();
    AC_LOG_INFO(kModule, "Configuration polling active (1 s); invalid edits retain last good settings.");
    std::vector<Slot> slots;
    slots.reserve(watch.luaDirs.size() + watch.acfDirs.size() * 2);
    for (const std::string& dir : watch.luaDirs)
        slots.push_back(Slot{.path = dir, .kind = SlotKind::Lua});
    for (const std::string& dir : watch.acfDirs) {
        slots.push_back(Slot{.path = dir, .kind = SlotKind::AppManifest});
        slots.push_back(
            Slot{.path = NormalizedPath(winfile::ToPath(dir) / "workshop"), .kind = SlotKind::WorkshopManifest});
    }

    std::vector<HANDLE> events;
    std::vector<std::size_t> eventSlots;
    for (std::size_t i = 0; i < slots.size(); ++i) {
        if (slots[i].Open()) {
            slots[i].knownFiles = EnumerateWatchedFiles(slots[i]);
            events.push_back(slots[i].event);
            eventSlots.push_back(i);
            const char* kindLabel = "Lua files";
            if (slots[i].kind == SlotKind::AppManifest)
                kindLabel = "Steam app manifests";
            else if (slots[i].kind == SlotKind::WorkshopManifest)
                kindLabel = "Steam workshop manifests";
            AC_LOG_INFO(kModule, "Watching '%s' (%s).", slots[i].path.c_str(), kindLabel);
            if (slots[i].kind == SlotKind::WorkshopManifest) {
                for (const std::string& file : slots[i].knownFiles) {
                    PrefetchWorkshopAcf(file);
                }
            }
        }
    }
    if (events.empty()) {
        AC_LOG_WARN(kModule, "No directories could be watched; configuration polling remains active.");
    }

    // Win32 caps the wait at MAXIMUM_WAIT_OBJECTS handles.
    const DWORD count = static_cast<DWORD>(std::min<std::size_t>(events.size(), MAXIMUM_WAIT_OBJECTS));

    while (watch.running.load() && !g_state.shuttingDown.load()) {
        const auto previousSettings = Settings::Snapshot();
        Settings::ReloadIfModified(g_state.configPath);
        const auto currentSettings = Settings::Snapshot();
        if (currentSettings != previousSettings) {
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
        if (count == 0) {
            Sleep(1000);
            continue;
        }
        const DWORD wr = WaitForMultipleObjects(count, events.data(), FALSE, 1000);
        if (!watch.running.load())
            break;
        if (wr < WAIT_OBJECT_0 || wr >= WAIT_OBJECT_0 + count)
            continue;

        std::unordered_map<std::string, DWORD> acc;
        std::vector<std::string> order;
        bool overflowed = false;
        Slot& first = slots[eventSlots[wr - WAIT_OBJECT_0]];
        first.Harvest(acc, order, overflowed);
        if (overflowed)
            FullRescan(first, acc, order);

        // Debounce: keep draining until a quiet window elapses.
        const auto debounceDeadline = GetTickCount64() + 1000;
        while (watch.running.load() && !g_state.shuttingDown.load() && GetTickCount64() < debounceDeadline) {
            const DWORD dr = WaitForMultipleObjects(count, events.data(), FALSE, kDebounceMs);
            if (!watch.running.load() || dr < WAIT_OBJECT_0 || dr >= WAIT_OBJECT_0 + count)
                break;
            bool ovf = false;
            Slot& next = slots[eventSlots[dr - WAIT_OBJECT_0]];
            next.Harvest(acc, order, ovf);
            if (ovf)
                FullRescan(next, acc, order);
        }
        ApplyChanges(acc, order);
    }

    for (auto& slot : slots)
        slot.Close();
    AC_LOG_INFO(kModule, "Stopped.");
}

std::string NormalizeDirectory(const std::string& directory) {
    try {
        return fs::path(directory).lexically_normal().make_preferred().string();
    } catch (...) {
        return directory;
    }
}

} // namespace

void Start(const std::vector<std::string>& directories) { Start(directories, {}); }

void Start(const std::vector<std::string>& directories, const std::vector<std::string>& acfDirectories) {
    auto& watch = Watch();
    if (watch.running.exchange(true)) {
        AC_LOG_WARN(kModule, "Already running.");
        return;
    }
    watch.luaDirs.clear();
    watch.acfDirs.clear();
    for (const std::string& directory : directories) {
        watch.luaDirs.push_back(NormalizeDirectory(directory));
    }
    for (const std::string& directory : acfDirectories) {
        watch.acfDirs.push_back(NormalizeDirectory(directory));
    }
    watch.thread = std::thread(Run);
}

void Stop() {
    auto& watch = Watch();
    if (!watch.running.exchange(false))
        return;
    if (watch.thread.joinable())
        watch.thread.join();
}

} // namespace ac::dirwatch
