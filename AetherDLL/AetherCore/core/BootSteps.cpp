#include "pch.h"
#include "core/BootSteps.h"

#include <algorithm>
#include <filesystem>
#include <fstream>
#include <iterator>
#include <thread>

#include "core/AetherCoreState.h"
#include "core/AppManifestOwner.h"
#include "core/Constants.h"
#include "core/DeskBridgeNotice.h"
#include "core/HookBootstrap.h"
#include "core/HookManager.h"
#include "core/InstalledDepotRepair.h"
#include "core/Logger.h"
#include "core/NetPacketAbi.h"
#include "core/Settings.h"
#include "core/StartupNoticePolicy.h"
#include "core/SteamBetaNotice.h"
#include "core/SteamVersion.h"
#include "core/StructGuard.h"
#include "diagnostics/StatusWriter.h"
#include "hooks/license/LicenseManager.h"
#include "hooks/steamui/CdpDiscovery.h"
#include "hooks/steamui/SteamUIStylePatch.h"
#include "hooks/steamui/StoreUiBridge.h"
#include "hooks/wire/AchievementBackup.h"
#include "hooks/wire/AchievementModule.h"
#include "hooks/wire/AchievementUi.h"
#include "hooks/wire/CrackAchievementIngest.h"
#include "hooks/wire/CrackAchievementWatcher.h"
#include "hooks/wire/ManifestRestore.h"
#include "hooks/wire/UninstallCleanup.h"
#include "inject/SteamclientAttach.h"
#include "inject/SteamuiAttach.h"
#include "scripting/DirWatch.h"
#include "scripting/RetiredDepotKeys.h"
#include "scripting/ScriptEngine.h"
#include "security/HubcapKeyCheck.h"
#include "utils/DeskPaths.h"
#include "utils/Hasher.h"
#include "utils/IpcSpec.h"
#include "utils/PatternEngine.h"
#include "utils/SteamLibraryPaths.h"
#include "utils/Strings.h"
#include "utils/VdfText.h"
#include "utils/WinFile.h"

namespace ac::boot {
namespace {

// Log tag for all boot stages; kept as "Core" so log output stays stable.
constexpr const char* kModule = "Core";

constexpr const char* kStartupLogToken = "R4M7K1C9";

// Pin our module by its own load address rather than by file name, so the
// pin survives a renamed DLL.
void PinSelf() {
    HMODULE pinned = nullptr;
    GetModuleHandleExA(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
                       reinterpret_cast<LPCSTR>(&PinSelf), &pinned);
    AC_LOG_DEBUG(kModule, "Module pinned in memory.");
}

// Returns every Steam library's `steamapps` directory. The primary Steam
// root is always included; secondary libraries are read from
// steamapps/libraryfolders.vdf so uninstall detection also works when a
// game lives on another drive. Shared with the appmanifest owner maintenance
// (utils/SteamLibraryPaths.h) so both see exactly the same library set.
std::vector<std::string> CollectAcfWatchDirs() { return steamlibrary::SteamAppsDirs(g_state.steamInstallPath); }

} // namespace

// Initialisation order (every step lists what it depends on):
//    Resolve  paths           (depends on: DLL handle)
//    1. Settings               (depends on: logger — config errors are logged)
//       PinSelf                (depends on: nothing; module handle already valid)
//    2c. Stylesheet pass        (depends on: resolve + settings; before the
//                              client reads sp.css)
//    3. BuildId                (depends on: nothing; diagnostic only, never fatal)
//    4. Steamclient attach     (depends on: steamInstallPath from ResolvePaths)
//    5. steamclient SHA        (depends on: steamclientPath resolved)
//    6. Pattern engine         (depends on: nothing; hashes the DLL file)
//    7. IPC spec               (depends on: pattern engine — patternDir created)
//    8. Lua scripts            (depends on: nothing; runs standalone sandbox)
//    9. Hook install           (depends on: steamclient attach + pattern engine + lua maps)
//   10. Safety nets            (achievement backup, manifest restore, owner
//                              policy, depot repair, donor probe)
//   10f. DirWatch              (depends on: lua scripts — startup files already
//                              scanned, so they don't look like hot-reload adds)
//   11. Steam client channel   (depends on: resolve + logger + status writer;
//                              the beta notice owns the popup slot)
//   11b. Desk bridge notice    (depends on: resolve + step 11; only when the
//                              data folder moved on a stable client)
//   12. Hubcap key check       (depends on: logger + status writer + the two
//                              notices above, which suppress its box)

bool ResolveStage(HMODULE self, BootContext& ctx) {
    (void)ctx;
    g_state.selfModule = self;

    // Wide API with a 32 KiB buffer: MAX_PATH truncation and non-ASCII Steam
    // installs (system-codepage mangling via *A) are both gone. Internal
    // plumbing stays UTF-8 narrow; *W is used only at the Win32 boundary.
    std::wstring wide(32768, L'\0');
    DWORD len = GetModuleFileNameW(self, wide.data(), static_cast<DWORD>(wide.size()));
    if (len == 0 || len >= wide.size()) {
        AC_LOG_ERROR(kModule, "Module path unavailable or truncated; aborting init (no directory writes attempted).");
        return false;
    }
    const std::string path = ac::strings::Narrow(std::wstring_view(wide.data(), len));
    if (path.empty()) {
        AC_LOG_ERROR(kModule, "Module path is not valid UTF-16; aborting init.");
        return false;
    }
    std::size_t slash = path.find_last_of("\\/");
    g_state.steamInstallPath = (slash == std::string::npos) ? path : path.substr(0, slash);

    g_state.aetherCoreDir = g_state.steamInstallPath + "\\aethercore";
    winfile::CreateDir(g_state.aetherCoreDir);

    g_state.logFilePath = g_state.aetherCoreDir + "\\main.log";
    g_state.configPath = g_state.aetherCoreDir + "\\aethercore.toml";
    g_state.patternDir = g_state.aetherCoreDir + "\\pattern";
    g_state.payloadDllPath = g_state.steamInstallPath + "\\AetherPayload.dll";

    // Validate the pointer before anything can write through it: a moved
    // AetherDesk leaves a path that no longer exists, and every writer under it
    // would recreate the abandoned tree (empty AetherData + fresh backups) at
    // the old location. Stale therefore means "no bridge" for this session.
    ctx.deskBridge = deskpaths::ResolveBridge(g_state.aetherCoreDir);
    g_state.deskBridgeState.store(static_cast<int>(ctx.deskBridge.status));
    g_state.deskDataDir = ctx.deskBridge.dataDir;
    if (!g_state.deskDataDir.empty()) {
        g_state.configPath = deskpaths::ConfigPath(g_state.deskDataDir).string();
    }
    return true;
}

bool InitLoggingStage(BootContext& ctx) {
    // 1. Settings: loaded before logger so keep_last_session and log level are known.
    ctx.configValid = Settings::Initialize(g_state.configPath);
    ctx.settings = Settings::Snapshot();

    // 2. Logger: session-oriented initialisation with backup of previous session.
    log::Init(g_state.logFilePath, ctx.settings->logKeepLastSession);
    log::SetLevel(ctx.settings->logLevel);

    // 2b. Async status writer: from here on every status::Write() is a
    //     coalesced atomic-counter request, never synchronous disk I/O.
    status::Start();
    if (!ctx.configValid)
        AC_LOG_WARN(kModule, "Startup config missing/invalid: using defaults (%s).", g_state.configPath.c_str());
    if (ctx.deskBridge.status == deskpaths::BridgeStatus::Stale) {
        AC_LOG_WARN(kModule,
                    "desk_path.cfg points to a missing data folder (%s): using local config, Desk backups disabled "
                    "for this session, nothing created there.",
                    ctx.deskBridge.rawPath.c_str());
    } else if (g_state.deskDataDir.empty()) {
        AC_LOG_WARN(kModule,
                    "desk_path.cfg missing/empty: using local config; Desk backups disabled for this session.");
    } else {
        AC_LOG_INFO(kModule, "Desk bridge resolved: data=%s config=%s (restart to change bridge).",
                    g_state.deskDataDir.c_str(), g_state.configPath.c_str());
    }
    AC_LOG_INFO(kModule, "[%s] AetherCore injected. Steam folder: %s", kStartupLogToken,
                g_state.steamInstallPath.c_str());

    // PinSelf: must run before AttachSteamclient so the own module HMODULE is stable.
    PinSelf();
    return true;
}

void InitSteamclientStage() {
    // 3. Build id detection: diagnostic only, never fatal.
    //    Depends on: nothing (reads a steam.exe export).
    g_state.buildId = DetectSteamBuildId();

    // 4. steamclient path + SHA: both come from the file, so they work before
    //    Steam has mapped the module. The attach itself waits for Steam's own
    //    mapping at hook-install time (step 9); loading the client here would
    //    initialize it out of order and crash steam.exe.
    g_state.steamclientPath = g_state.steamInstallPath + "\\steamclient64.dll";
    g_state.steamclientSha = hasher::ComputeFileSha256(g_state.steamclientPath);
    status::Write();
}

bool InitPatternsStage(BootContext& ctx) {
    (void)ctx;
    // 6. Pattern engine + 7. IPC spec, resolved CONCURRENTLY.
    //    The pattern engine resolves hook addresses from per-build TOML
    //    tables (steamclient + steamui in parallel internally); the IPC spec
    //    fetches the per-build funcHash table. Both can miss the cache on a
    //    fresh Steam build and block on network round-trips, so running them
    //    side by side keeps hook installation early enough to catch Steam's
    //    one-shot startup events (LoadPackage of package 0). The downloader
    //    creates any cache subdirectory it needs, so there is no ordering
    //    dependency between the two.
    bool patternsOk = false;
    std::thread patternThread([&] { patternsOk = pattern::Init(); });
    std::thread ipcThread([&] { ipcspec::Init(); });
    patternThread.join();
    ipcThread.join();
    if (!patternsOk) {
        AC_LOG_WARN(kModule, "Pattern engine produced no tables; some hooks will be skipped.");
    }
    return patternsOk;
}

void SeedAbiStage() {
    // The build's own ABI table proposes the CNetPacket layout. It runs BEFORE
    // SeedFromBuild so a published table always wins over the two layouts
    // compiled into this DLL, and before any hook is installed so the first
    // packet can already be interpreted.
    {
        std::uint32_t dataOff = 0, cubOff = 0, refOff = 0;
        std::string abiSource;
        {
            std::lock_guard lock(g_state.abiTable.mutex);
            const auto& offsets = g_state.abiTable.offsets;
            const auto data = offsets.find("CNetPacket.m_pubData");
            const auto cub = offsets.find("CNetPacket.m_cubData");
            const auto ref = offsets.find("CNetPacket.m_cRef");
            if (data != offsets.end() && cub != offsets.end() && ref != offsets.end()) {
                dataOff = data->second;
                cubOff = cub->second;
                refOff = ref->second;
                abiSource = g_state.abiTable.source;
            }
        }
        if (dataOff != 0) {
            abi::netpkt::SeedFromAbiTable(dataOff, cubOff, refOff, abiSource);
        }

        // Same table, other structs: here we cannot re-lay-out anything,
        // so the table acts as a verifier. A contradiction disables the
        // guarded writes instead of corrupting Steam quietly.
        {
            std::lock_guard lock(g_state.abiTable.mutex);
            if (!g_state.abiTable.offsets.empty()) {
                abi::guard::ApplyTable(g_state.abiTable.offsets, g_state.abiTable.source);
            }
        }
        // The steamui table publishes the app-overview prefix. It is a
        // verifier for the same compiled struct, so a contradiction latches
        // the same guard and skips every overview write for the session.
        {
            std::lock_guard lock(g_state.abiTable.mutex);
            if (!g_state.abiTable.uiOffsets.empty()) {
                abi::guard::ApplyTable(g_state.abiTable.uiOffsets, g_state.abiTable.uiSource);
            }
        }
    }

    // Fallback for machines with no table at all: the two builds whose
    // layout is compiled in. Skipped when the table already spoke.
    abi::netpkt::SeedFromBuild(g_state.steamclientSha);
}

bool InitLuaStage() {
    // 8. Lua scripts: populate ownership/depot/token/manifest data so the
    //    first LoadPackage / CheckAppOwnership call sees the full set.
    //    Must run before hooks are installed.
    //    Depends on: nothing (runs a standalone sandboxed interpreter).
    if (!script::Init()) {
        AC_LOG_ERROR(kModule, "Script engine failed to initialise.");
        return false;
    }
    return true;
}

void InstallHooksStage() {
    // 9. Hook install: wait (short, bounded) for Steam to map its client, then
    //    register the steamclient hooks on it. A missing client is not fatal:
    //    Steam keeps running and the late-pattern retry keeps probing.
    //    This wait is on the init thread and the safety nets below only start
    //    after it, so its budget stays short on purpose
    //    (constants::kSteamclientAttachTimeoutMs).
    //    Depends on: steamclient attach (module handle) + pattern engine
    //                (addresses) + lua data (maps populated).
    if (!AttachSteamclient(constants::kSteamclientAttachTimeoutMs)) {
        AC_LOG_ERROR(kModule, "Hook batch skipped: steamclient not attached.");
        status::Write();
    } else {
        ac::bootstrap::InstallAllHooks();
    }

    // 9a. steamui is a separate module and can map after the client. Probe it
    //     without a budget here (the safety nets below must not wait), install
    //     the app-overview batch if it is already there, and let a worker wait
    //     for the rest of the window.
    AttachSteamui(0);
    ac::bootstrap::InstallSteamUiBatch();
    ac::bootstrap::StartSteamUiAttachRetry();

    // 9b. Late-pattern retry: if a module pattern table was unavailable at
    //     init (patterns not published yet on a fresh Steam build, offline
    //     start, ...), keep re-probing the sources in the background and,
    //     when a table appears, install the previously-missed hooks
    //     in-session — no Steam restart needed.
    ac::bootstrap::StartPatternLateRetry();
}

void StartSafetyNetsStage() {
    // 10. Achievement safety net: snapshot of ALL managed apps' stats .bins
    //     (async, once per process). As early as possible: the client's
    //     login-reconcile may discard pending changes, and this copy must be
    //     taken before it does.
    //     Depends on: lua data (HasDepot) + aethercore dir (desk_path.cfg).
    ac::hooks::AchievementBackup::BackupAllKnownStatsAtStartup();
    ac::hooks::CrackAchievementIngest::StartBridgeServer();
    ac::hooks::CrackAchievementWatcher::ScanStartupForManagedApps();

    // 10a. Overlay schema: the achievement schema Steam refuses to send (an app
    //      no donor owns) was transcribed from a page capture and kept in the
    //      backup. The client reads that file at login, so a session that starts
    //      before the library page is opened needs it put back now.
    //      Depends on: lua data (HasDepot) + aethercore dir (desk_path.cfg).
    ac::achieve::RestoreTranscribedSchemas();

    // 10a-2. Catalog prefetch: the client fixes an app's schema before its first
    //        stats request of the session, so a catalog transcribed from a page
    //        opened later arrives after the first GetUserStats. Ask the CM now
    //        for every managed app in the library that has no schema file (and
    //        again from DirWatch on Lua hot-reload), so a freshly installed or
    //        wiped app still gets the overlay and unlocks on first launch.
    //        Depends on: lua library + aethercore dir.
    ac::achieve::PrefetchMissingSchemas();

    // 10b. Manifest restore: recopies missing backup .manifests into
    //      Steam\depotcache (async, once per process). Uninstalling a game
    //      deletes manifests and Steam no longer serves them without
    //      authentication — the backup is the only copy left. No-op when
    //      [manifest_cache] restore_on_startup is false.
    //      Depends on: aethercore dir (desk_path.cfg) + steamInstallPath.
    ac::hooks::ManifestRestore::RestoreMissingManifestsAtStartup();
    ac::hooks::UninstallCleanup::IndexInstalledAcfs();

    // 10c. InstalledDepots repair: an ACF that names a manifest GID with no
    //      local file makes every download die with `Access Denied` (Steam
    //      reports "No connection") because the delta is computed from that
    //      GID. Restores the GID of the manifest the depot does have, once per
    //      process, for managed apps. Runs after ManifestRestore so manifests
    //      republished from the backup are already visible.
    //      Depends on: lua data (HasDepot) + steamInstallPath + depotcache.
    ac::appmanifest::ApplyInstalledDepotRepairsAtStartup();

    // 10e. Donor probe: load the donor learning persisted across sessions
    //      (<aethercore>\donors.json) and wire the probe to the wire layer and
    //      to Steam's stats cache, so an app whose first donor has no data is
    //      learned in ONE session instead of one donor per Steam start.
    //      Depends on: aethercore dir + steamInstallPath + the send hook.
    ac::hooks::AchievementModule::InstallDonorProbe();
}

void StartWatchersStage(const BootContext& ctx) {
    // 10f. DirWatch: starts the Lua hot-reload watcher so games can be
    //    added/removed without restarting Steam. Runs AFTER the initial
    //    Lua scan so startup files do not look like hot-reload additions.
    //    Depends on: luaDir resolved + luaExtraPaths from settings.
    std::vector<std::string> watchDirs{g_state.luaDir};
    for (const std::string& extra : ctx.settings->luaExtraPaths)
        watchDirs.push_back(extra);
    // ACF removals are Steam's durable uninstall signal. Keep this watcher
    // separate from the recursive Lua paths so a deleted
    // appmanifest_<app_id>.acf can restore only that app's backed-up
    // manifests into Steam\depotcache after Steam finishes its cleanup.
    const std::vector<std::string> acfWatchDirs = CollectAcfWatchDirs();
    ac::dirwatch::Start(watchDirs, acfWatchDirs);
}

void InitThreadLogic(HMODULE self) {
    BootContext ctx;
    if (!ResolveStage(self, ctx)) {
        // No paths, no directories, no status: anything else would operate
        // on a truncated prefix. Logger is not up yet by design (it needs
        // the log path), so the ERROR above is the whole report.
        return;
    }
    InitLoggingStage(ctx);
    // 2c. Stylesheet tweak: hide Steam's orange "legacy library sharing" notice
    //     next to the banner. It runs here, before the client waits for any
    //     module, because steamwebhelper parses sp.css within the first seconds
    //     of the start: a write that lands later leaves this start with the
    //     stock rule (the notice shows once) and only the next start reads the
    //     patched file. Rewrites the rule in place with same-length swaps, so
    //     sp.css keeps its exact size - Steam's bootstrapper verifies client
    //     file sizes before every start and re-applies the whole client package
    //     on a mismatch (a bogus "Updating Steam" screen). Follows
    //     [library] owner_banner, so turning the feature off restores the
    //     original rule. No JS or state changes.
    ac::steamui::ApplyLegacySharingWarningPolicy(g_state.steamInstallPath,
                                                 ctx.settings && ctx.settings->libraryOwnerBanner);
    // 2d. Ensure the race-free `.cef-enable-remote-debugging` NTFS junction is
    //     present before steamwebhelper initializes when the Steam Store "Add"
    //     button toggle is enabled.
    if (ctx.settings && ctx.settings->steamStoreAddButton) {
        ac::steamui::cdp::EnsureCdpMarkerJunction(g_state.steamInstallPath);
    }
    InitSteamclientStage();
    // Non-fatal: missing tables only degrade gracefully (some hooks are
    // skipped, the late-pattern retry covers them). Carried for a future
    // strict mode that could abort here instead of limping on.
    (void)InitPatternsStage(ctx);
    SeedAbiStage();
    InitLuaStage();
    // Seed persisted retired depot keys before hooks go live so Steam can
    // decrypt local manifests if a previous session left a DLC teardown pending.
    ac::retiredkeys::LoadAndPruneAtStartup();
    // Apply owner policy synchronously after Lua init and before hook install
    // (FamilyLenders::Init) and Steam's manifest reads so stale LastOwner
    // banner stamps cannot look like real Valve Steam Family licenses.
    ac::appmanifest::ApplyOwnersAtStartup();
    InstallHooksStage();
    StartSafetyNetsStage();
    StartWatchersStage(ctx);
    // 10e. Start the event-driven CEF CDP bridge that injects the Steam Store
    //      "Add" button when enabled in Settings.
    if (ctx.settings && ctx.settings->steamStoreAddButton) {
        ac::steamui::store::StartBridge();
    }

    // 11. Steam client channel: read <steam>\package\beta, the branch marker
    //     Steam writes (empty/absent on stable), and publish it for status.json.
    //     The beta client is not supported, so it owns the startup notice slot
    //     for this session and suppresses both the moved-folder and the Hubcap
    //     boxes: Steam must never open two popups, and replacing a key would not
    //     make Aether work on an unsupported client.
    //     Depends on: resolve (steamInstallPath) + logger + status writer.
    std::string betaBranch = ac::DetectSteamBetaBranch(g_state.steamInstallPath);
    {
        // The read happens above: the mutex only publishes the string, and the
        // status worker must never wait on the filesystem.
        std::lock_guard lock(g_state.statusMetadataMutex);
        g_state.steamBetaBranch = betaBranch;
    }
    // One startup notice per session, chosen by severity: an unsupported client
    // breaks everything, a moved data folder costs backups and configuration, an
    // inactive key only blocks Hubcap features. Each kind suppresses the ones
    // below it, so Steam never stacks two boxes.
    const bool deskMoved = ctx.deskBridge.status == deskpaths::BridgeStatus::Stale;
    const notices::Kind primary = notices::Select(!betaBranch.empty(), deskMoved, false);
    if (primary == notices::Kind::SteamBeta)
        ac::steambeta::StartNotice(betaBranch);
    else if (primary == notices::Kind::DeskMoved)
        ac::deskbridge::StartNotice(ctx.deskBridge.rawPath);
    // Publish the channel now: with no saved Hubcap key the probe returns before
    // its own write, and status.json must still carry the field.
    status::Write();

    // 12. Hubcap key check: one `/user/stats` probe on its own named worker so
    //     a player who never opens AetherDesk still learns at Steam startup
    //     that the saved key is expired. No key -> no probe, no warning; a
    //     transport failure stays unknown and never raises a box. The probe
    //     always runs (status.json stays truthful); its box appears only when no
    //     more severe notice owns the startup slot for this session.
    //     Depends on: logger + status writer + the notices above.
    ac::hubcapkey::StartCheck(notices::Select(!betaBranch.empty(), deskMoved, true) == notices::Kind::HubcapInactive);

    // 13. Pattern index refresh: consult state/patterns.txt in the background
    //     after hooks are armed, updating cached tables on disk for future
    //     restarts/reloads without delaying the startup ownership window.
    ac::pattern::StartBackgroundRefresh();
}

} // namespace ac::boot
