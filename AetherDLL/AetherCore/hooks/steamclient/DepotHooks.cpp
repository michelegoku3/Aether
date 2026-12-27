#include "pch.h"
#include "hooks/steamclient/DepotHooks.h"

#include <algorithm>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <iterator>
#include <mutex>
#include <sstream>
#include <string>
#include <unordered_set>
#include <vector>

#include "core/AetherCoreState.h"
#include "core/HookManager.h"
#include "core/InstalledDepotRepair.h"
#include "core/Logger.h"
#include "core/SteamTypes.h"
#include "core/StructGuard.h"
#include "credentials/CredentialStore.h"
#include "credentials/HexCodec.h"
#include "credentials/SteamId.h"
#include "hooks/steamclient/DepotPlanPolicy.h"
#include "network/ManifestFetch.h"
#include "scripting/LuaData.h"
#include "utils/GameNameResolver.h"
#include "utils/LogBurstBudget.h"
#include "utils/PatternEngine.h"
#include "utils/SmartIdLog.h"
#include "utils/SteamKeyPaths.h"
#include "utils/SteamLibraryPaths.h"
#include "utils/Strings.h"
#include "utils/WinFile.h"

namespace ac::hooks {
namespace {

constexpr const char* kModule = "Depot";
using namespace ac::steam;
namespace policy = ac::hooks::steamclient::policy;

using LoadDepotDecryptionKey_t = std::int32_t (*)(void*, std::uint32_t, char*, char*, std::uint32_t);
using BuildDepotDependency_t = bool (*)(void*, AppId, void*, CUtlVector<DepotEntry>*, CUtlVector<DepotEntry>*, void*,
                                        std::uint32_t*, bool*);

LoadDepotDecryptionKey_t o_LoadDepotDecryptionKey = nullptr;
BuildDepotDependency_t o_BuildDepotDependency = nullptr;
// steamclient!CUtlMemory grow helper, used to extend a plan Steam returned with
// too few rows. Resolved once at hook registration: the pattern lookup takes a
// lock and allocates, which is not safe on the Steam worker thread this hook
// runs on.
using CUtlMemoryGrow_t = void (*)(void*, int);
CUtlMemoryGrow_t o_CUtlMemoryGrow = nullptr;

logutil::SmartIdLog s_keyLog(kModule, "Injected depot keys");

struct ManifestPatchLog {
    std::uint32_t depotId = 0;
    std::uint64_t oldGid = 0;
    std::uint64_t newGid = 0;
};

std::string ManifestPatchArray(const std::vector<ManifestPatchLog>& patches) {
    std::ostringstream os;
    os << '[';
    for (std::size_t i = 0; i < patches.size(); ++i) {
        if (i)
            os << ", ";
        os << "{depot=" << patches[i].depotId << ", old=" << patches[i].oldGid << ", new=" << patches[i].newGid << '}';
    }
    os << ']';
    return os.str();
}

std::int32_t h_LoadDepotDecryptionKey(void* self, std::uint32_t foo, char* keyName, char* keyOut,
                                      std::uint32_t keySize) {
    const auto depot = keypath::DepotIdFromDecryptionKeyName(keyName);
    if (depot) {
        if (auto hexKey = luadata::DepotKeyHex(*depot)) {
            if (auto bytes = ac::hex::Decode(*hexKey); bytes && bytes->size() <= keySize) {
                std::memcpy(keyOut, bytes->data(), bytes->size());
                s_keyLog.Record(*depot);
                return static_cast<std::int32_t>(bytes->size());
            }
        }
    }
    const std::int32_t got = o_LoadDepotDecryptionKey(self, foo, keyName, keyOut, keySize);
    if (got <= 0 && depot && keyOut && keySize > 0) {
        if (auto hexKey = luadata::RetiredDepotKeyHex(*depot)) {
            if (auto bytes = ac::hex::Decode(*hexKey); bytes && bytes->size() <= keySize) {
                std::memcpy(keyOut, bytes->data(), bytes->size());
                AC_LOG_INFO(kModule, "Served retired decryption key for depot %u (%zu bytes) for Steam teardown.",
                            *depot, bytes->size());
                return static_cast<std::int32_t>(bytes->size());
            }
        }
    }
    return got;
}

// The gid the appmanifest records for a depot, or 0 when it records none.
std::uint64_t RecordedGid(const std::vector<policy::RecordedDepot>& recorded, AppId depot) {
    const auto it = std::find_if(recorded.begin(), recorded.end(),
                                 [depot](const policy::RecordedDepot& row) { return row.depotId == depot; });
    return it != recorded.end() ? it->gid : 0;
}

// Applies configured manifest overrides to a depot vector in place.
//
// `recorded` is the app's installed record, or null for the shared/dependency
// vector, whose rows belong to other apps. A pinned depot Steam carried over as
// an installed-only row is promoted to a target row in the same pass, because
// the update job compares target rows only: a pin left on an installed-only row
// is mounted and recorded as installed without anything being downloaded. See
// `policy::PromotePinnedTarget`.
void ApplyManifestOverrides(CUtlVector<DepotEntry>* vec, const std::vector<policy::RecordedDepot>* recorded,
                            std::vector<ManifestPatchLog>& patches, std::vector<ManifestPatchLog>& promoted) {
    if (!vec || !vec->mem.memory || vec->size == 0)
        return;

    // Guard before the only place Aether writes into Steam's depot table.
    // Replacing a manifest id at the wrong offset does not crash: Steam
    // downloads the wrong content, or acts on a table we corrupted. One pass
    // over the rows is cheap and turns that into a skipped override.
    if (const auto reason = abi::guard::CheckDepotVector(vec); !abi::guard::Passed(reason)) {
        abi::guard::CountRejection("DepotEntry table", reason);
        return;
    }

    for (std::uint32_t i = 0; i < vec->size; ++i) {
        DepotEntry& entry = vec->mem.memory[i];
        auto ov = luadata::ManifestOverrideFor(entry.depotId);
        if (!ov)
            continue;

        const std::uint64_t recordedGid = recorded ? RecordedGid(*recorded, entry.depotId) : 0;
        if (policy::PromotePinnedTarget(ov->gid, recordedGid, entry.notNewTarget != 0)) {
            entry.notNewTarget = 0;
            promoted.push_back({entry.depotId, recordedGid, ov->gid});
        }
        if (entry.manifestGid == ov->gid)
            continue;

        patches.push_back({entry.depotId, entry.manifestGid, ov->gid});
        entry.manifestGid = ov->gid;
        if (ov->size > 0)
            entry.manifestSize = ov->size;
    }
}

// Plans an unpinned installed-only depot at AppInfo's public manifest.
//
// Steam carries an unowned depot on disk over from `InstalledDepots` with
// `notNewTarget` set instead of reading AppInfo: releasing a `.lua` pin (or
// running with auto-updates enabled) would otherwise compare the installed gid
// with itself and never offer the update. When AppInfo names a public manifest
// that differs from what is recorded on disk, this moves the row there and
// promotes it to a target; pinned depots, Steam-resolved branch targets, and
// missing AppInfo stay untouched.
void RetargetUnpinnedDepots(AppId app, const std::vector<policy::RecordedDepot>& recorded, CUtlVector<DepotEntry>* vec,
                            std::vector<ManifestPatchLog>& retargeted) {
    if (!vec || !vec->mem.memory || vec->size == 0 || recorded.empty() || luadata::IsOwned(app) ||
        luadata::IsRealFamilyShare(app))
        return;
    if (const auto reason = abi::guard::CheckDepotVector(vec); !abi::guard::Passed(reason)) {
        abi::guard::CountRejection("DepotEntry table before retarget", reason);
        return;
    }

    for (std::uint32_t i = 0; i < vec->size; ++i) {
        DepotEntry& entry = vec->mem.memory[i];
        if (entry.depotId == 0 || !luadata::HasDepot(entry.depotId))
            continue;
        const std::uint64_t recordedGid = RecordedGid(recorded, entry.depotId);
        if (recordedGid == 0 || luadata::ManifestOverrideFor(entry.depotId).has_value())
            continue;
        const std::uint64_t publicGid = gamename::PublicDepotGid(app, entry.depotId);
        if (publicGid == 0) {
            AC_LOG_DEBUG_ONCE(kModule,
                              "Depot plan for app %u keeps unpinned depot %u at installed gid %llu: AppInfo names no "
                              "public manifest.",
                              app, entry.depotId, static_cast<unsigned long long>(recordedGid));
            continue;
        }
        if (entry.notNewTarget == 0 && entry.manifestGid == recordedGid && publicGid != recordedGid) {
            AC_LOG_DEBUG_ONCE(kModule,
                              "Depot plan for app %u keeps unpinned target depot %u at %llu instead of public %llu.",
                              app, entry.depotId, static_cast<unsigned long long>(entry.manifestGid),
                              static_cast<unsigned long long>(publicGid));
            continue;
        }
        const std::uint64_t target =
            policy::PublicTargetFor(entry.manifestGid, recordedGid, publicGid, entry.notNewTarget != 0, false);
        if (target == 0)
            continue;
        retargeted.push_back({entry.depotId, recordedGid, target});
        entry.manifestGid = target;
        if (const std::uint64_t size = gamename::PublicDepotSize(app, entry.depotId); size > 0)
            entry.manifestSize = size;
        entry.notNewTarget = 0;
    }
}

void LogSteamSelectedManifests(AppId app, const CUtlVector<DepotEntry>* vec) {
    if (!log::Enabled(LogLevel::Debug))
        return;
    static logutil::LogBurstBudget detailBudget; // private logging infrastructure
    if (!vec || !vec->mem.memory || vec->size == 0)
        return;
    for (std::uint32_t i = 0; i < vec->size; ++i) {
        const DepotEntry& entry = vec->mem.memory[i];
        if (entry.depotId == 0 || entry.manifestGid == 0 || !luadata::HasDepot(entry.depotId)) {
            continue;
        }
        const auto decision = detailBudget.Admit();
        if (decision.suppressed) {
            AC_LOG_DEBUG(kModule, "Manifest detail budget: skipped %llu attempts in previous window (20/10s).",
                         static_cast<unsigned long long>(decision.suppressed));
        }
        if (!decision.emit)
            continue;
        const bool overridden = luadata::ManifestOverrideFor(entry.depotId).has_value();
        AC_LOG_DEBUG_ONCE(
            kModule,
            "Steam manifest selected app=%u depot=%u gid=%llu override=%d; routed to the local/Hubcap pipeline.", app,
            entry.depotId, static_cast<unsigned long long>(entry.manifestGid), overridden ? 1 : 0);
    }
}

// Routes every manifest Steam just selected for a managed depot into the
// acquisition pipeline: depotcache/config\depotcache and the AetherData
// backup first (a backup hit is published into depotcache), then an async
// Hubcap generation for what is really missing. Never blocks: this hook runs
// on a Steam worker thread, and Steam's own retry picks the file up once it
// has landed in depotcache.
void EnsureSelectedManifests(AppId app, const CUtlVector<DepotEntry>* vec) {
    if (!vec || !vec->mem.memory || vec->size == 0)
        return;
    for (std::uint32_t i = 0; i < vec->size; ++i) {
        const DepotEntry& entry = vec->mem.memory[i];
        if (entry.depotId == 0 || entry.manifestGid == 0 || !luadata::HasDepot(entry.depotId)) {
            continue;
        }
        manifestfetch::EnsureManifestAvailable(app, entry.depotId, entry.manifestGid);
    }
}

// An appmanifest is a few KB; anything larger is not one, and the hook runs on
// a Steam worker thread.
constexpr std::uintmax_t kMaxAcfBytes = 1u << 20;
// localconfig.vdf is typically 50 KB - 2 MB; cap at 16 MiB so a corrupt file
// cannot stall a Steam worker thread.
constexpr std::uintmax_t kMaxLocalConfigBytes = 16u << 20;

// A dependency build is logged on one line, so a plan of a big app cannot turn
// one entry into an unbounded message.
constexpr std::uint32_t kMaxLoggedRows = 16;

bool ReadBoundedFileBytes(const std::string& utf8Path, std::uintmax_t maxBytes, std::string& out) {
    std::error_code ec;
    const std::filesystem::path path = winfile::ToPath(utf8Path);
    const std::uintmax_t size = std::filesystem::file_size(path, ec);
    if (ec || size == 0 || size > maxBytes)
        return false;
    std::ifstream input(path, std::ios::binary);
    if (!input.is_open())
        return false;
    out.assign(std::istreambuf_iterator<char>(input), std::istreambuf_iterator<char>());
    return out.size() == size;
}

bool ReadAcfBytes(const std::string& utf8Path, std::string& out) {
    return ReadBoundedFileBytes(utf8Path, kMaxAcfBytes, out);
}

// Reads Steam's per-app `UserAppConfig/<app>` (`DisabledDLC`, `language`) from
// the active account's `localconfig.vdf`. Steam persists disabled DLC toggles
// here even for not-installed apps, so Aether can honor them even when Steam
// answers `BuildDepotDependency` with `own=0` or while Package 0 is unsettled.
policy::UserAppConfig ReadUserAppConfig(AppId app) {
    if (g_state.steamInstallPath.empty() || app == 0)
        return {};

    const std::uint64_t steamId64 = ac::steamid::GetActiveSteamId64();
    if (steamId64 == 0)
        return {};

    const auto accountId = static_cast<std::uint32_t>(steamId64);
    const std::string path =
        g_state.steamInstallPath + "\\userdata\\" + std::to_string(accountId) + "\\config\\localconfig.vdf";
    const std::filesystem::path fsPath = winfile::ToPath(path);
    std::error_code ec;
    const std::uintmax_t fileSize = std::filesystem::file_size(fsPath, ec);
    if (ec || fileSize == 0 || fileSize > kMaxLocalConfigBytes)
        return {};
    const auto mtime = std::filesystem::last_write_time(fsPath, ec);
    if (ec)
        return {};
    const auto writeTime = static_cast<std::int64_t>(mtime.time_since_epoch().count());

    auto& cache = g_state.localConfigCache;
    {
        std::lock_guard<std::mutex> lock(cache.mutex);
        if (cache.path == path && cache.fileSize == fileSize && cache.writeTime == writeTime) {
            const auto it = cache.byApp.find(app);
            if (it == cache.byApp.end())
                return {};
            return policy::UserAppConfig{it->second.disabledDlcs, it->second.language};
        }
    }

    std::string content;
    if (!ReadBoundedFileBytes(path, kMaxLocalConfigBytes, content))
        return {};
    auto parsed = policy::ExtractAllUserAppConfigsFromLocalConfig(content);
    policy::UserAppConfig result;
    if (const auto it = parsed.find(app); it != parsed.end())
        result = it->second;

    {
        std::lock_guard<std::mutex> lock(cache.mutex);
        cache.path = path;
        cache.fileSize = fileSize;
        cache.writeTime = writeTime;
        cache.byApp.clear();
        cache.byApp.reserve(parsed.size());
        for (auto& [appId, cfg] : parsed) {
            cache.byApp.emplace(appId, AetherCoreState::LocalConfigCacheState::AppEntry{std::move(cfg.disabledDlcs),
                                                                                        std::move(cfg.language)});
        }
    }
    return result;
}

// The depots the app's own appmanifest records under `InstalledDepots`, with
// the gid and the size Steam accounts them at.
//
// This is the record of what the client installed; it is not the same thing as
// "an ACF exists". Steam writes that file at the start of an update, so for a
// few seconds the app looks installed while its plan is still empty, and a plan
// without the recorded depots makes Steam remove them and delete their files.
// Empty when there is no ACF, it is unreadable, or it lists no depot: the
// caller then plans from the `.lua` pins.
std::vector<policy::RecordedDepot> RecordedDepots(AppId app) {
    std::vector<policy::RecordedDepot> recorded;
    if (g_state.steamInstallPath.empty())
        return recorded;

    const std::string name = "appmanifest_" + std::to_string(app) + ".acf";
    for (const std::string& dir : steamlibrary::SteamAppsDirs(g_state.steamInstallPath)) {
        std::string content;
        const std::string path = ac::strings::Narrow((winfile::ToPath(dir) / name).wstring());
        if (!ReadAcfBytes(path, content)) {
            if (winfile::Exists(path)) {
                AC_LOG_WARN(kModule, "App %u: appmanifest is present but unreadable; ignored in this library.", app);
            }
            continue;
        }

        const appmanifest::SplitContent split = appmanifest::SplitContentLines(content);
        // A file Steam is rewriting parses its entries above the cut, and taking
        // that prefix as the record would narrow the plan below what is on disk.
        if (!appmanifest::IsCompleteDocument(split.lines)) {
            AC_LOG_DEBUG(kModule, "App %u: appmanifest is incomplete (mid-write?); ignored in this library.", app);
            continue;
        }
        // The file name names the app; a record that names another one is not
        // this app's content, whatever the folder it was found in.
        if (!appmanifest::IsOwnRecord(content, app)) {
            AC_LOG_DEBUG(kModule, "App %u: appmanifest names another app; ignored.", app);
            continue;
        }

        for (const appmanifest::DepotEntry& entry : appmanifest::ParseInstalledDepots(split.lines)) {
            const std::uint64_t gid = appmanifest::ParseGid(entry.manifestGid);
            if (entry.depotId == 0 || gid == 0)
                continue;
            recorded.push_back(policy::RecordedDepot{entry.depotId, gid, entry.hasSize ? entry.size : 0});
        }
        if (!recorded.empty())
            break;
    }
    return recorded;
}

bool CommandLineContainsSwitch(std::string_view flag) {
    const wchar_t* cmdW = GetCommandLineW();
    if (!cmdW || !*cmdW)
        return false;
    std::string lower;
    for (const wchar_t* p = cmdW; *p; ++p)
        lower.push_back(policy::FoldAscii(static_cast<char>(*p <= 0x7F ? *p : '?')));
    return lower.find(flag) != std::string::npos;
}

bool HostIsSteamDeck() {
    char buf[8] = {};
    const DWORD len = GetEnvironmentVariableA("SteamDeck", buf, sizeof(buf));
    return len > 0 && len < sizeof(buf) && policy::IsTruthyConfigFlag(std::string_view(buf, len));
}

std::string_view HostRealm() {
    if (CommandLineContainsSwitch("-steamchina") || CommandLineContainsSwitch("-perfectworld"))
        return "steamchina";
    return "steamglobal";
}

bool HostAllowLowViolence() { return CommandLineContainsSwitch("-lowviolence"); }

std::string HostSteamLanguage() {
    std::string out = ac::credential::ReadSteamLanguage();
    for (char& c : out)
        c = policy::FoldAscii(c);
    return std::string(policy::TrimAsciiView(out));
}

std::string HostWindowsLanguage() {
    ULONG count = 0;
    ULONG charCount = 0;
    if (!GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &count, nullptr, &charCount) || charCount == 0)
        return {};
    std::wstring buf(charCount, L'\0');
    if (!GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &count, buf.data(), &charCount))
        return {};
    for (std::size_t pos = 0; pos < buf.size() && buf[pos] != L'\0';) {
        const std::wstring_view tag(&buf[pos]);
        const std::string narrow = ac::strings::Narrow(tag);
        const std::string_view mapped = policy::MapWindowsLocaleToSteamLanguage(narrow);
        if (!mapped.empty())
            return std::string(mapped);
        pos += tag.size() + 1;
    }
    return {};
}

void AppendFormattedRows(std::ostringstream& os, const CUtlVector<DepotEntry>* vec,
                         const std::vector<policy::RecordedDepot>* recorded) {
    os << '[';
    const std::uint32_t rows = vec ? vec->size : 0;
    if (vec && vec->mem.memory) {
        const std::uint32_t shown = rows < kMaxLoggedRows ? rows : kMaxLoggedRows;
        for (std::uint32_t i = 0; i < shown; ++i) {
            const DepotEntry& entry = vec->mem.memory[i];
            if (i)
                os << ", ";
            os << entry.depotId << ':' << entry.manifestGid << ":n" << static_cast<unsigned>(entry.notNewTarget) << "s"
               << static_cast<unsigned>(entry.sharedInstall);
            if (recorded) {
                if (const std::uint64_t installed = RecordedGid(*recorded, entry.depotId);
                    installed != 0 && installed == entry.manifestGid) {
                    os << ":inst";
                }
            }
            if (const auto pin = luadata::ManifestOverrideFor(entry.depotId); pin && pin->gid == entry.manifestGid)
                os << ":pin";
        }
        if (rows > shown)
            os << ", +" << (rows - shown) << " row(s)";
    }
    os << ']';
}

// One line per dependency build, so a support log can tell the calls apart.
//
// Steam builds an app's depot dependency more than once: the acquisition target
// and the installed/comparison side. A pin may be applied to only the first, or
// Steam compares the pinned gid with itself, commits a zero-file update and
// stamps that gid as installed. The arguments identify the call, and `inst`
// marks a row still carrying the gid the appmanifest records.
void LogDependencyCall(AppId app, const void* mgr, const void* cfg, const void* steamApp,
                       const CUtlVector<DepotEntry>* depots, const CUtlVector<DepotEntry>* shared,
                       const std::uint32_t* buildId, const bool* betaFallback,
                       const std::vector<policy::RecordedDepot>& recorded) {
    if (!log::Enabled(LogLevel::Debug))
        return;

    const bool package0Settled = g_state.package0Published.load(std::memory_order_acquire) &&
                                 !g_state.licenseWorkPending.load(std::memory_order_acquire) &&
                                 !g_state.licenseRefreshPending.load(std::memory_order_acquire) &&
                                 !g_state.licenseRebuildPending.load(std::memory_order_acquire);

    std::ostringstream os;
    os << "Dependency build app=" << app << " ctx=" << mgr << " cfg=" << cfg << " steam_app=" << steamApp
       << " own=" << (depots ? depots->size : 0) << " shared=" << (shared ? shared->size : 0)
       << " recorded=" << recorded.size() << " owned=" << (luadata::IsOwned(app) ? 1 : 0)
       << " real_share=" << (luadata::IsRealFamilyShare(app) ? 1 : 0) << " pkg0_settled=" << (package0Settled ? 1 : 0)
       << " appinfo_ready=" << (gamename::Ready() ? 1 : 0)
       << " build_id=" << (buildId ? std::to_string(*buildId) : std::string("null"))
       << " beta_fallback=" << (betaFallback ? (*betaFallback ? "1" : "0") : "null") << " rows=";
    AppendFormattedRows(os, depots, &recorded);
    if ((!depots || depots->size == 0) && shared && shared->size > 0) {
        os << " shared_rows=";
        AppendFormattedRows(os, shared, nullptr);
    }
    AC_LOG_DEBUG(kModule, "%s", os.str().c_str());
}

void LogFinalPlan(AppId app, const CUtlVector<DepotEntry>* depots, const std::vector<policy::RecordedDepot>& recorded) {
    if (!log::Enabled(LogLevel::Debug))
        return;

    std::ostringstream os;
    os << "Final depot plan app=" << app << " own=" << (depots ? depots->size : 0) << " rows=";
    AppendFormattedRows(os, depots, &recorded);
    AC_LOG_DEBUG(kModule, "%s", os.str().c_str());
}

// Puts back the rows Steam leaves out for a managed app.
//
// Steam builds the plan from the license answer, so an app Aether owns only
// through package 0 comes back with no rows of its own: the plan keeps the
// shared redistributable rows every launcher app carries, the install dialog
// sizes the app at 0 B, and the downloader has nothing to walk. What goes back
// depends on what the app already has: a not-installed app is planned from the
// `.lua` pins (the pinned gid where the file locks one, AppInfo's public gid and
// size where it does not); an installed app is restored from the depots its
// appmanifest records, so an empty answer cannot make the client remove a depot
// whose content is on disk and delete its files.
//
// The table stays Steam's. Rows are appended, never moved or dropped, and they
// are written into spare capacity or into a vector grown through the pattern
// table's CUtlMemory helper. That helper is the uint32 instantiation: it charges
// four bytes per requested element and copies the same amount per existing one,
// so the request is expressed in its unit and the rows it truncated are written
// back from a local copy. See `policy::GrowSlotsFor` for why the scale is not
// optional.
static_assert(sizeof(DepotEntry) == policy::kPlanRowBytes, "DepotEntry stride is proven at 0x20 (see StructGuard)");

struct HostFilterStrings {
    policy::UserAppConfig userCfg;
    std::string steamLang;
    std::string windowsLang;
};

struct KeptRowMeta {
    AppId dlcAppId = 0;
    bool dlcLicensed = false;
};

std::vector<policy::PinnedDepot> BuildCandidateRows(AppId app, bool recordedSource, const std::vector<AppId>& ids,
                                                    const std::vector<AppId>& planned,
                                                    const std::vector<policy::RecordedDepot>& recorded) {
    // The `.lua` pins select the build: an override carries the gid and size the
    // user picked, and both sources use it.
    std::vector<policy::PinnedDepot> pinned;
    std::unordered_set<AppId> pinnedIds;
    for (const AppId id : ids) {
        if (id == app)
            continue;
        if (const auto ov = luadata::ManifestOverrideFor(id)) {
            pinned.push_back({id, ov->gid, ov->size});
            pinnedIds.insert(id);
        }
    }

    if (recordedSource) {
        // When Steam drops an installed app's rows (`own=0`) and a managed
        // depot has no active pin, supply AppInfo's public manifest so
        // `SelectRecordedRows` still offers pending updates while falling back
        // to the recorded gid if AppInfo has no public manifest.
        if (!luadata::IsOwned(app) && !luadata::IsRealFamilyShare(app) && gamename::Ready()) {
            for (const policy::RecordedDepot& rec : recorded) {
                if (rec.depotId == 0 || pinnedIds.count(rec.depotId) || !luadata::HasDepot(rec.depotId))
                    continue;
                if (const std::uint64_t gid = gamename::PublicDepotGid(app, rec.depotId); gid != 0) {
                    pinned.push_back({rec.depotId, gid, gamename::PublicDepotSize(app, rec.depotId)});
                    pinnedIds.insert(rec.depotId);
                }
            }
        }
        // The app is installed: restore exactly the depots its ACF records, so
        // a plan Steam answered empty cannot make the client remove one and
        // delete its content.
        return policy::SelectRecordedRows(app, planned, pinned, recorded);
    }

    // Not installed: the `.lua` pins are the only description of the app.
    // Without AppInfo there is no way to tell its depots from another app's,
    // and guessing would size the install at everything the `.lua` mentions.
    if (!gamename::Ready())
        return {};
    for (const AppId id : ids) {
        if (id == app || pinnedIds.count(id))
            continue;
        // A `.lua` that does not pin this depot leaves the choice to the
        // public branch; AppInfo records the gid and the size the client
        // would plan.
        if (const std::uint64_t gid = gamename::PublicDepotGid(app, id); gid != 0)
            pinned.push_back({id, gid, gamename::PublicDepotSize(app, id)});
    }
    if (pinned.empty())
        return {};

    std::vector<policy::PinnedDepot> rows = policy::SelectRefillRows(app, planned, pinned);
    if (rows.empty())
        return {};

    // A `.lua` also pins depots another app owns - a DLC app's content, an
    // entry of a bundle. Steam plans an app only from the depots its AppInfo
    // lists, and a row for anything else makes it discard the whole answer,
    // so the candidates are narrowed to that set before anything is written.
    std::vector<AppId> nonPublic;
    std::vector<policy::PinnedDepot> publicRows;
    publicRows.reserve(rows.size());
    for (const policy::PinnedDepot& row : rows) {
        if (gamename::HasPublicDepot(app, row.depotId))
            publicRows.push_back(row);
        else
            nonPublic.push_back(row.depotId);
    }
    rows.swap(publicRows);
    if (!nonPublic.empty()) {
        std::ostringstream os;
        for (std::size_t i = 0; i < nonPublic.size(); ++i) {
            if (i)
                os << ' ';
            os << nonPublic[i];
        }
        AC_LOG_DEBUG_ONCE(kModule, "Depot plan for app %u skipped %zu non-AppInfo depot(s): %s.", app, nonPublic.size(),
                          os.str().c_str());
    }
    return rows;
}

policy::HostFilterContext BuildHostFilterContext(bool recordedSource, std::uint32_t steamOwnCount, bool has64BitDepot,
                                                 const HostFilterStrings& strings) {
    policy::HostFilterContext filterCtx;
    filterCtx.hostOs = "windows";
    filterCtx.hostRealm = HostRealm();
    filterCtx.steamLanguage = strings.steamLang;
    filterCtx.windowsLanguage = strings.windowsLang;
#if defined(_WIN64)
    filterCtx.hostIs64Bit = true;
#else
    filterCtx.hostIs64Bit = false;
#endif
#if defined(_M_ARM64)
    filterCtx.hostIsArm = true;
#else
    filterCtx.hostIsArm = false;
#endif
    filterCtx.hostIsSteamDeck = HostIsSteamDeck();
    filterCtx.hostAllowLowViolence = HostAllowLowViolence();
    filterCtx.has64BitDepot = has64BitDepot;
    // Whenever Steam already returned >= 1 own row, it evaluated DLC toggles
    // for every DLC it licenses: do not force disabled DLCs back into either a
    // fresh install plan (pins) or an installed app plan (ACF uninstall path).
    filterCtx.dropUnplannedDlcDepots = steamOwnCount > 0;
    // Only drop unrequested language depots when Steam already planned >= 1 own
    // row for a not-installed app (never drop an installed language pack in ACF).
    filterCtx.dropUnplannedLanguageDepots = !recordedSource && steamOwnCount > 0;
    filterCtx.filterLanguageByHost = !recordedSource && steamOwnCount == 0;
    return filterCtx;
}

void FilterEligibleRows(AppId app, const char* sourceLabel, std::uint32_t steamOwnCount, bool package0Settled,
                        const HostFilterStrings& hostStrings, const std::vector<gamename::DepotHostFields>& rowFields,
                        policy::HostFilterContext& filterCtx, std::vector<policy::PinnedDepot>& rows,
                        std::vector<KeptRowMeta>& keptMeta) {
    std::vector<policy::DepotHostConfig> rowConfigs;
    rowConfigs.reserve(rowFields.size());
    for (const auto& fields : rowFields) {
        const bool hasDlc = fields.dlcAppId != 0 && fields.dlcAppId != app;
        const bool dlcLicensed =
            policy::IsDlcLicensedBySteam(app, fields.dlcAppId, hasDlc && luadata::IsOwned(fields.dlcAppId),
                                         hasDlc && luadata::IsRealFamilyShare(fields.dlcAppId),
                                         hasDlc && luadata::IsConfigured(fields.dlcAppId), package0Settled);
        const bool dlcDisabled = hasDlc && hostStrings.userCfg.IsDlcDisabled(fields.dlcAppId);
        rowConfigs.push_back(policy::DepotHostConfig{fields.osList, fields.osArch, fields.osCpu, fields.steamDeck,
                                                     fields.realm, fields.lowViolence, fields.language, fields.dlcAppId,
                                                     dlcLicensed, dlcDisabled});
    }
    if (filterCtx.filterLanguageByHost)
        filterCtx.useEnglishLanguageFallback = !policy::HasPreferredLanguageDepot(rowConfigs, filterCtx);

    struct ExcludedDepotLog {
        AppId depotId = 0;
        policy::DepotRejectReason reason = policy::DepotRejectReason::Keep;
        gamename::DepotHostFields fields;
        bool dlcLicensed = false;
        bool dlcDisabled = false;
    };
    std::vector<policy::PinnedDepot> keptRows;
    std::vector<ExcludedDepotLog> excluded;
    keptRows.reserve(rows.size());
    keptMeta.reserve(rows.size());
    for (std::size_t i = 0; i < rows.size(); ++i) {
        const policy::DepotRejectReason reason = policy::CheckDepotEligibility(rowConfigs[i], filterCtx);
        if (reason == policy::DepotRejectReason::Keep) {
            keptRows.push_back(rows[i]);
            keptMeta.push_back({rowConfigs[i].dlcAppId, rowConfigs[i].dlcLicensedBySteam});
        } else {
            excluded.push_back({rows[i].depotId, reason, rowFields[i], rowConfigs[i].dlcLicensedBySteam,
                                rowConfigs[i].dlcDisabledByUser});
        }
    }
    rows.swap(keptRows);
    if (!excluded.empty()) {
        std::ostringstream os;
        os << '[';
        for (std::size_t i = 0; i < excluded.size(); ++i) {
            if (i)
                os << ", ";
            os << excluded[i].depotId << ':' << policy::DepotRejectReasonText(excluded[i].reason) << "(os='"
               << excluded[i].fields.osList << "',arch='" << excluded[i].fields.osArch << "',cpu='"
               << excluded[i].fields.osCpu << "',deck='" << excluded[i].fields.steamDeck << "',realm='"
               << excluded[i].fields.realm << "',lv='" << excluded[i].fields.lowViolence << "',lang='"
               << excluded[i].fields.language << "',dlc=" << excluded[i].fields.dlcAppId
               << ",lic=" << (excluded[i].dlcLicensed ? 1 : 0) << ",dis=" << (excluded[i].dlcDisabled ? 1 : 0) << ')';
        }
        os << ']';
        AC_LOG_INFO_ONCE(
            kModule,
            "Depot plan for app %u excluded %zu candidate(s) (source=%s steam_own=%u pkg0_settled=%d drop_dlc=%d "
            "user_dis_dlc=%zu app_lang='%s' has64=%d arm_host=%d deck_host=%d realm_host=%.*s lv_host=%d "
            "steam_lang='%s' win_lang='%s' lang_fallback_en=%d): %s.",
            app, excluded.size(), sourceLabel, steamOwnCount, package0Settled ? 1 : 0,
            filterCtx.dropUnplannedDlcDepots ? 1 : 0, hostStrings.userCfg.disabledDlcs.size(),
            hostStrings.userCfg.language.c_str(), filterCtx.has64BitDepot ? 1 : 0, filterCtx.hostIsArm ? 1 : 0,
            filterCtx.hostIsSteamDeck ? 1 : 0, static_cast<int>(filterCtx.hostRealm.size()), filterCtx.hostRealm.data(),
            filterCtx.hostAllowLowViolence ? 1 : 0, hostStrings.steamLang.c_str(), hostStrings.windowsLang.c_str(),
            filterCtx.useEnglishLanguageFallback ? 1 : 0, os.str().c_str());
    }
    if (rows.empty() && !excluded.empty()) {
        AC_LOG_DEBUG_ONCE(
            kModule, "Depot plan for app %u has no remaining rows to append (source=%s steam_own=%u pkg0_settled=%d).",
            app, sourceLabel, steamOwnCount, package0Settled ? 1 : 0);
    }
}

bool AppendRowsWithGrow(AppId app, bool recordedSource, bool package0Settled,
                        const std::vector<policy::PinnedDepot>& rows, const std::vector<KeptRowMeta>& keptMeta,
                        CUtlVector<DepotEntry>* vec) {
    // Steam's rows are kept: an installed app's plan carries depots whose
    // content is on disk, and dropping one makes the client account that content
    // away on the next validate. The pinned rows are appended instead.
    const std::uint32_t oldSize = vec->size;
    const std::uint32_t wanted = static_cast<std::uint32_t>(rows.size());
    const std::uint32_t total = oldSize + wanted;
    if (vec->mem.allocationCount < total) {
        if (!o_CUtlMemoryGrow) {
            // Without the helper the rows cannot be reserved; a plan that omits
            // a recorded depot must not be stored, so the caller refuses it.
            AC_LOG_ERROR(kModule, "Depot plan refill for app %u has no CUtlMemoryGrow.", app);
            return !recordedSource;
        }
        std::vector<DepotEntry> kept;
        if (oldSize)
            kept.assign(vec->mem.memory, vec->mem.memory + oldSize);

        o_CUtlMemoryGrow(vec, static_cast<int>(policy::GrowSlotsFor(total)));
        if (!vec->mem.memory || !policy::GrowCoversRows(vec->mem.allocationCount, total)) {
            // Leave the table as Steam built it rather than a half-grown one.
            // o_CUtlMemoryGrow copies four bytes per existing row, so restore
            // the full kept rows when the buffer still fits oldSize; otherwise
            // clear size so Steam never reads truncated rows.
            if (vec->mem.memory && policy::GrowCoversRows(vec->mem.allocationCount, oldSize)) {
                vec->size = oldSize;
                for (std::uint32_t i = 0; i < oldSize; ++i)
                    vec->mem.memory[i] = kept[i];
            } else {
                vec->size = 0;
            }
            AC_LOG_ERROR(kModule, "Depot plan refill could not reserve room for app %u (alloc=%d total=%u).", app,
                         vec->mem.allocationCount, total);
            return !recordedSource;
        }
        // The helper counted uint32 slots on both sides: it reserved four bytes
        // per slot, put the requested count on the tail and copied four bytes
        // per existing row. Undo the tail, express the capacity in rows and
        // write the rows it truncated back.
        vec->size = oldSize;
        vec->mem.allocationCount = total;
        for (std::uint32_t i = 0; i < oldSize; ++i)
            vec->mem.memory[i] = kept[i];
    }

    for (std::uint32_t i = 0; i < wanted; ++i) {
        DepotEntry entry{};
        entry.depotId = rows[i].depotId;
        entry.appId = app;
        entry.manifestGid = rows[i].gid;
        // The pin's size describes the build it selected, the ACF's size what is
        // installed, and AppInfo's size the public branch: a zero-sized row is an
        // install the client sizes at 0 B, so the first known value is used.
        entry.manifestSize = policy::RowSize(rows[i], gamename::PublicDepotSize(app, rows[i].depotId));
        vec->mem.memory[oldSize + i] = entry;
    }
    vec->size = total;
    std::ostringstream appendedOs;
    appendedOs << '[';
    for (std::uint32_t i = 0; i < wanted; ++i) {
        if (i)
            appendedOs << ", ";
        appendedOs << rows[i].depotId << ':' << rows[i].gid;
        if (keptMeta[i].dlcAppId != 0)
            appendedOs << "(dlc=" << keptMeta[i].dlcAppId << ",lic=" << (keptMeta[i].dlcLicensed ? 1 : 0) << ')';
    }
    appendedOs << ']';
    if (recordedSource) {
        AC_LOG_INFO_ONCE(kModule,
                         "Depot plan for app %u carried %u of its own depots; restored %u the appmanifest records "
                         "(pkg0_settled=%d): %s.",
                         app, oldSize, wanted, package0Settled ? 1 : 0, appendedOs.str().c_str());
    } else {
        AC_LOG_INFO_ONCE(kModule,
                         "Depot plan for app %u carried %u of its own depots; planned %u from the .lua pins "
                         "(pkg0_settled=%d): %s.",
                         app, oldSize, wanted, package0Settled ? 1 : 0, appendedOs.str().c_str());
    }
    return true;
}

// `true` when the plan no longer misses anything Aether knows the app has;
// `false` when rows were needed and could not be appended, so the caller must
// refuse the answer rather than store a plan that omits a recorded depot.
bool RefillDepotPlan(AppId app, const std::vector<policy::RecordedDepot>& recorded, CUtlVector<DepotEntry>* vec) {
    if (!vec || (!vec->mem.memory && vec->size != 0))
        return true;

    const std::vector<AppId> ids = luadata::IdsForApp(app);
    const policy::RefillSource source = policy::DecideRefill(!recorded.empty(), static_cast<std::uint32_t>(ids.size()),
                                                             luadata::IsRealFamilyShare(app));
    if (source == policy::RefillSource::None) {
        AC_LOG_DEBUG_ONCE(kModule,
                          "Depot plan refill skipped for app %u (real_family_share=%d recorded=%zu lua_ids=%zu).", app,
                          luadata::IsRealFamilyShare(app) ? 1 : 0, recorded.size(), ids.size());
        return true;
    }
    const bool recordedSource = source == policy::RefillSource::Recorded;
    const char* sourceLabel = recordedSource ? "recorded" : "pins";

    if (const auto reason = abi::guard::CheckDepotVector(vec); !abi::guard::Passed(reason)) {
        // The table is not shaped the way this build is documented to shape it:
        // leave Steam's answer alone rather than write into it.
        abi::guard::CountRejection("DepotEntry table before refill", reason);
        return !recordedSource;
    }

    std::vector<AppId> planned;
    planned.reserve(vec->size);
    for (std::uint32_t i = 0; i < vec->size; ++i)
        planned.push_back(vec->mem.memory[i].depotId);

    std::vector<policy::PinnedDepot> rows = BuildCandidateRows(app, recordedSource, ids, planned, recorded);
    if (rows.empty())
        return true;

    // A `.lua` lists every depot the store has. A depot for another OS, an
    // obsolete 32-bit build when a 64-bit sibling exists, a Steam Deck depot on
    // desktop, or an extra language pack omitted by Steam when it already
    // planned the app would either bloat the install or overwrite shared root
    // files (e.g. UnityPlayer.dll). Steam's own rows are never filtered.
    const std::uint32_t steamOwnCount = vec->size;
    std::vector<gamename::DepotHostFields> rowFields;
    rowFields.reserve(rows.size());
    bool has64BitDepot = false;
    if (vec->mem.memory) {
        for (std::uint32_t i = 0; i < vec->size; ++i) {
            const gamename::DepotHostFields plannedFields =
                gamename::ReadDepotHostFields(app, vec->mem.memory[i].depotId);
            if (policy::Is64BitArch(plannedFields.osArch))
                has64BitDepot = true;
        }
    }
    for (const policy::PinnedDepot& row : rows) {
        gamename::DepotHostFields fields = gamename::ReadDepotHostFields(app, row.depotId);
        if (policy::Is64BitArch(fields.osArch))
            has64BitDepot = true;
        rowFields.push_back(std::move(fields));
    }

    HostFilterStrings hostStrings;
    hostStrings.userCfg = ReadUserAppConfig(app);
    hostStrings.steamLang =
        !recordedSource && steamOwnCount == 0
            ? (!hostStrings.userCfg.language.empty() ? hostStrings.userCfg.language : HostSteamLanguage())
            : std::string{};
    hostStrings.windowsLang = !recordedSource && steamOwnCount == 0 && hostStrings.userCfg.language.empty()
                                  ? HostWindowsLanguage()
                                  : std::string{};

    const bool package0Settled = g_state.package0Published.load(std::memory_order_acquire) &&
                                 !g_state.licenseWorkPending.load(std::memory_order_acquire) &&
                                 !g_state.licenseRefreshPending.load(std::memory_order_acquire) &&
                                 !g_state.licenseRebuildPending.load(std::memory_order_acquire);

    policy::HostFilterContext filterCtx =
        BuildHostFilterContext(recordedSource, steamOwnCount, has64BitDepot, hostStrings);
    std::vector<KeptRowMeta> keptMeta;
    FilterEligibleRows(app, sourceLabel, steamOwnCount, package0Settled, hostStrings, rowFields, filterCtx, rows,
                       keptMeta);
    if (rows.empty())
        return true;

    return AppendRowsWithGrow(app, recordedSource, package0Settled, rows, keptMeta, vec);
}

bool h_BuildDepotDependency(void* mgr, AppId app, void* cfg, CUtlVector<DepotEntry>* depots,
                            CUtlVector<DepotEntry>* shared, void* steamApp, std::uint32_t* buildId,
                            bool* betaFallback) {
    // The app manager every plan is built for. The update check Aether asks for
    // when a pin moves is a method of this object, and this hook is the only
    // place the DLL is handed it.
    g_state.overview.clientAppManager.store(mgr, std::memory_order_release);
    bool result = o_BuildDepotDependency(mgr, app, cfg, depots, shared, steamApp, buildId, betaFallback);

    const bool managed = luadata::IsConfigured(app);
    // One read of the installed record per call: the log, the refill and the
    // promotion all look at the same appmanifest.
    const std::vector<policy::RecordedDepot> recorded =
        managed ? RecordedDepots(app) : std::vector<policy::RecordedDepot>{};
    if (managed)
        LogDependencyCall(app, mgr, cfg, steamApp, depots, shared, buildId, betaFallback, recorded);

    const bool licensePending = !g_state.package0Published.load(std::memory_order_acquire) ||
                                g_state.licenseRebuildPending.load(std::memory_order_acquire);
    if (policy::ShouldDeferPlanForLicenseRebuild(result, managed, !recorded.empty(), licensePending)) {
        AC_LOG_INFO_ONCE(kModule,
                         "BuildDepotDependency: deferring plan for installed app %u while Package 0 license rebuild "
                         "is pending so Steam keeps its stored depot/dependency config.",
                         app);
        return false;
    }

    std::uint32_t before = depots ? depots->size : 0;
    bool whole = true;
    if (result && managed) {
        whole = RefillDepotPlan(app, recorded, depots);
        if (depots)
            before = depots->size;
    }

    // A managed app whose own vector is still empty after the refill: the plan
    // is what the caller stores, and an empty one is an install with nothing to
    // download - 0 B, a commit that writes no file, and the app still stamped
    // Fully Installed. The library then shows no size and PLAY looks for an
    // executable nobody downloaded. The AppInfo being mid-swap is the common
    // cause (a PICS refresh drops the old depot set before the new one lands),
    // but an ACF that cannot be read or names no usable depot ends the same way.
    // Refusing here makes that caller keep the depot config Steam already
    // stored; the next pass plans the app again once the data it needs is there.
    //
    // Only the app's own vector decides. The shared/dependency vector carries
    // rows of other apps (redistributables, launcher redirects), so a row there
    // cannot make an empty own list look planned.
    const policy::PlanAnswer plan{
        .ownRows = before,
        .managed = managed,
        .steamOk = result,
    };
    if (!whole) {
        AC_LOG_WARN_ONCE(kModule,
                         "BuildDepotDependency: app %u still misses a depot its appmanifest records; refusing the "
                         "plan so Steam keeps the depot config it already stored.",
                         app);
        return false;
    }
    if (policy::DecidePlan(plan) == policy::PlanVerdict::Refuse) {
        AC_LOG_WARN_ONCE(kModule,
                         "BuildDepotDependency: app %u answered with no depot rows and the refill had nothing usable "
                         "to put back; refusing the plan so Steam keeps the depot config it already stored.",
                         app);
        // The caller discards the whole answer, so the overrides and the
        // manifest prefetch below are not worth running on it: the next pass,
        // with the AppInfo in place, runs them on a real plan.
        return false;
    }

    std::vector<ManifestPatchLog> patches;
    std::vector<ManifestPatchLog> promoted;
    ApplyManifestOverrides(depots, &recorded, patches, promoted);
    ApplyManifestOverrides(shared, nullptr, patches, promoted);
    std::vector<ManifestPatchLog> retargeted;
    RetargetUnpinnedDepots(app, recorded, depots, retargeted);
    if (!promoted.empty()) {
        AC_LOG_INFO_ONCE(kModule, "Pinned depots made update targets for app %u: %s.", app,
                         ManifestPatchArray(promoted).c_str());
    }
    if (!patches.empty()) {
        // Once per unique line (app + patch set) per game session — the
        // logger's dedup handles the suppression.
        AC_LOG_INFO_ONCE(kModule, "Manifest overrides for app %u: %s.", app, ManifestPatchArray(patches).c_str());
    }
    if (!retargeted.empty()) {
        AC_LOG_INFO_ONCE(kModule, "Depot plan for app %u retargeted unpinned depot(s) to public build: %s.", app,
                         ManifestPatchArray(retargeted).c_str());
    }

    // Proactive trigger: route every managed depot/GID straight into the
    // local-first/Hubcap pipeline so the exact manifest is already on disk when
    // Steam asks for a request code (hooks/wire/ManifestBridge.cpp). The
    // per-depot call is cheap when the manifest exists and async when it not.
    LogSteamSelectedManifests(app, depots);
    LogSteamSelectedManifests(app, shared);
    if (managed)
        LogFinalPlan(app, depots, recorded);
    EnsureSelectedManifests(app, depots);
    EnsureSelectedManifests(app, shared);
    return result;
}

} // namespace

void RegisterDepotHooks(HMODULE steamclient) {
    if (!steamclient) {
        AC_LOG_ERROR(kModule, "Steamclient module not loaded.");
        return;
    }
    AC_LOG_INFO(kModule, "Registering depot hooks.");
    o_CUtlMemoryGrow =
        reinterpret_cast<CUtlMemoryGrow_t>(pattern::ResolveAddress("CUtlMemoryGrow", "steamclient", steamclient));
    g_state.hookManager.TryHook("LoadDepotDecryptionKey", "steamclient", steamclient, o_LoadDepotDecryptionKey,
                                h_LoadDepotDecryptionKey);
    g_state.hookManager.TryHook("BuildDepotDependency", "steamclient", steamclient, o_BuildDepotDependency,
                                h_BuildDepotDependency);

    // The per-app update check the launch path calls. Optional on its own: a
    // table without it leaves the card on the action of the state Steam last
    // computed (see AppOverviewHooks::DrainRechecks), while the pins still reach
    // the next plan.
    void* check = pattern::ResolveAddress("CheckAppForUpdate", "steamclient", steamclient);
    g_state.overview.clientCheckAppForUpdate.store(check, std::memory_order_release);
    if (check != nullptr)
        AC_LOG_INFO(kModule, "Per-app update check resolved at 0x%p.", check);
    else
        AC_LOG_WARN_ONCE(kModule, "CheckAppForUpdate unresolved: a moved pin will not offer UPDATE until Steam checks "
                                  "the app on its own.");
}

} // namespace ac::hooks
