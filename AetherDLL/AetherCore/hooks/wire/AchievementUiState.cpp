#include "pch.h"
#include "hooks/wire/AchievementUiState.h"

#include <algorithm>
#include <filesystem>
#include <fstream>
#include <iterator>
#include <system_error>
#include <utility>
#include <vector>

#include "core/AetherCoreState.h"
#include "core/Logger.h"
#include "core/Workers.h"
#include "diagnostics/StatusWriter.h"
#include "hooks/wire/AchievementSchemaExport.h"
#include "hooks/wire/AchievementUserState.h"
#include "hooks/wire/BackupIo.h"
#include "hooks/wire/SchemaCache.h"
#include "scripting/LuaData.h"
#include "utils/GameNameResolver.h"
#include "utils/WinFile.h"

namespace ac::achieve {
namespace {

constexpr const char* kModule = "AchieveUI";
// Bounds. A page open asks for one app, while startup/hot-reload prefetch can
// have many library apps in flight; the oldest entry leaves first.
constexpr std::size_t kMaxSchemas = 64;
constexpr std::size_t kMaxPending = 256;
constexpr std::size_t kMaxStates = 64;
constexpr std::size_t kMaxStatsSchemas = 64;

State& S() { return detail::UiState(); }

void ErasePendingOrderLocked(State& s, std::uint64_t jobId) {
    const auto order = std::find(s.pendingOrder.begin(), s.pendingOrder.end(), jobId);
    if (order != s.pendingOrder.end())
        s.pendingOrder.erase(order);
}

template <typename Key, typename Value>
void StoreBoundedLocked(std::unordered_map<Key, Value>& map, std::deque<Key>& order, std::size_t maxEntries, Key key,
                        Value value) {
    if (!map.contains(key))
        order.push_back(key);
    map[key] = std::move(value);
    while (order.size() > maxEntries) {
        map.erase(order.front());
        order.pop_front();
    }
}

std::string UserBinPath(std::uint32_t accountId, std::uint32_t appId) {
    return backup::io::UserStatsBinPath(detail::StatsDir(), accountId, appId);
}

// Size and write time of a stats file. The worker uses them to tell whether the
// cached parse still matches the file Steam wrote.
struct FileStamp {
    bool present = false;
    std::uintmax_t size = 0;
    std::int64_t writeTime = 0;
};

FileStamp StatFile(const std::string& path) {
    FileStamp stamp;
    std::error_code ec;
    const auto fsPath = winfile::ToPath(path);
    stamp.size = std::filesystem::file_size(fsPath, ec);
    if (ec)
        return stamp;
    const auto time = std::filesystem::last_write_time(fsPath, ec);
    if (ec)
        return stamp;
    stamp.present = true;
    stamp.writeTime = static_cast<std::int64_t>(time.time_since_epoch().count());
    return stamp;
}

bool ReadFileBytes(const std::string& path, std::vector<std::uint8_t>& out) {
    std::ifstream file(winfile::ToPath(path), std::ios::binary);
    if (!file.is_open())
        return false;
    out.assign(std::istreambuf_iterator<char>(file), std::istreambuf_iterator<char>());
    return true;
}

// Aether's own copy of the same stats file, or "" when AetherDesk is absent.
std::string SnapshotBinPath(std::uint32_t accountId, std::uint32_t appId) {
    const std::string dir = ac::backup::io::BackupDirForApp(appId);
    if (dir.empty())
        return {};
    return dir + "\\UserGameStats_" + std::to_string(accountId) + "_" + std::to_string(appId) + ".bin";
}

// Reads Aether's own copy of the same stats file (AchievementBackup.h). Steam
// rewrites the client cache for an app the account does not own, and what it
// writes can be empty; this copy is what outlives that, so the page reads both
// and lets MergeUserState decide per key.
bool ReadSnapshotState(std::uint32_t accountId, std::uint32_t appId, UserState& out) {
    const std::string path = SnapshotBinPath(accountId, appId);
    if (path.empty())
        return false;
    std::vector<std::uint8_t> bytes;
    if (!ReadFileBytes(path, bytes) || bytes.empty())
        return false;
    return ParseUserState(bytes.data(), bytes.size(), out);
}

// Puts Aether's copy back where the client reads it.
//
// The game page's achievements block is built from this file, not from the reply
// this module rewrites: a page whose file Steam emptied cannot be repaired by
// answering, because the client caches what the file says and draws the section
// from it. The staging file keeps the replacement atomic, so the client never
// reads a half-written copy.
bool RestoreSnapshotFile(std::uint32_t accountId, std::uint32_t appId) {
    const std::string source = SnapshotBinPath(accountId, appId);
    const std::string target = UserBinPath(accountId, appId);
    if (source.empty() || target.empty() || source == target)
        return false;
    const std::string staging = ac::backup::io::UniqueStagingPath(target);
    std::error_code ec;
    std::filesystem::copy_file(winfile::ToPath(source), winfile::ToPath(staging),
                               std::filesystem::copy_options::overwrite_existing, ec);
    if (ec) {
        AC_LOG_DEBUG(kModule, "App %u: recovered stats cache not staged (%d).", appId, ec.value());
        return false;
    }
    if (!ac::backup::io::AtomicReplace(staging, target)) {
        std::filesystem::remove(winfile::ToPath(staging), ec);
        return false;
    }
    return true;
}

bool CopyStatsSchema(std::uint32_t appId, CachedStatsSchema& out) {
    State& s = S();
    std::lock_guard<std::mutex> lock(s.mutex);
    const auto it = s.statsSchemas.find(appId);
    if (it == s.statsSchemas.end())
        return false;
    out = it->second;
    return true;
}

void StoreStatsSchema(std::uint32_t appId, CachedStatsSchema schema) {
    State& s = S();
    std::lock_guard<std::mutex> lock(s.mutex);
    StoreBoundedLocked(s.statsSchemas, s.statsSchemaOrder, kMaxStatsSchemas, appId, std::move(schema));
}

// Worker body: read the stats file and the schema that names its counters,
// publish the parsed result. Disk and KV1 walking run here, never on a Steam
// thread.
void ReadStateNow(std::uint64_t key, std::uint32_t accountId, std::uint32_t appId) {
    CachedState fresh;
    fresh.loaded = true;

    const std::string userPath = UserBinPath(accountId, appId);
    const FileStamp userFile = StatFile(userPath);
    UserState state;
    if (userFile.present && userFile.size > 0) {
        std::vector<std::uint8_t> bytes;
        if (ReadFileBytes(userPath, bytes)) {
            fresh.known = ParseUserState(bytes.data(), bytes.size(), state);
            fresh.size = bytes.size();
            fresh.writeTime = userFile.writeTime;
        }
    }
    if (UserState snapshot; ReadSnapshotState(accountId, appId, snapshot)) {
        // The client builds the page from this file, so put back what Steam
        // emptied before the page answers.
        if (HasUnlockMissingFrom(snapshot, state) && RestoreSnapshotFile(accountId, appId)) {
            AC_LOG_INFO(kModule, "App %u: put %zu unlock(s) back into Steam's stats cache.", appId,
                        snapshot.unlocked.size());
        }
        const std::size_t before = state.unlocked.size();
        MergeUserState(state, snapshot);
        if (state.unlocked.size() > before) {
            AC_LOG_DEBUG(kModule, "App %u: %zu unlock(s) came from Aether's snapshot, not Steam's cache.", appId,
                         state.unlocked.size() - before);
        }
    }

    // Which stat drives an achievement's counter is the game schema's to say.
    // The parse is cached per app and re-run only when Steam rewrites the file.
    CachedStatsSchema statsSchema;
    const bool cached = CopyStatsSchema(appId, statsSchema);
    const FileStamp schemaFile = StatFile(detail::StatsSchemaPath(appId));
    if (schemaFile.present &&
        (!cached || statsSchema.size != schemaFile.size || statsSchema.writeTime != schemaFile.writeTime)) {
        std::vector<std::uint8_t> bytes;
        if (ReadFileBytes(detail::StatsSchemaPath(appId), bytes)) {
            CachedStatsSchema parsed;
            parsed.size = schemaFile.size;
            parsed.writeTime = schemaFile.writeTime;
            ParseStatsSchema(bytes.data(), bytes.size(), parsed.schema);
            AC_LOG_DEBUG(kModule, "App %u: game schema read, %zu achievement(s) with a counter.", appId,
                         parsed.schema.progressStat.size());
            statsSchema = parsed;
            StoreStatsSchema(appId, std::move(parsed));
        } else {
            statsSchema = CachedStatsSchema{};
        }
    }

    for (const auto& [achievementKey, statId] : statsSchema.schema.progressStat) {
        const auto value = state.values.find(statId);
        if (value != state.values.end())
            fresh.progress[achievementKey] = value->second;
    }
    fresh.unlocked = std::move(state.unlocked);

    {
        State& s = S();
        std::lock_guard<std::mutex> lock(s.mutex);
        s.states[key] = std::move(fresh);
        if (s.states.size() > kMaxStates) {
            // Drop the entry that is not this one and was inserted earliest.
            // The map has no order, so a state that is not the current key may
            // leave: the next page open re-reads it.
            for (auto it = s.states.begin(); it != s.states.end(); ++it) {
                if (it->first != key) {
                    s.states.erase(it);
                    break;
                }
            }
        }
        s.refreshing.erase(key);
    }
    // A reply parked waiting for this read can now be answered.
    detail::FlushHeld(appId);
    ac::status::Write();
}

} // namespace

namespace detail {

State& UiState() { return g_state.achievements.ui; }

std::uint32_t AccountIdFromSteamId(std::uint64_t steamId) {
    if (steamId < steam::kSteamId64IndividualBase)
        return 0;
    const std::uint64_t id = steamId - steam::kSteamId64IndividualBase;
    return id > 0xFFFFFFFFull ? 0 : static_cast<std::uint32_t>(id);
}

std::string StatsDir() { return backup::io::SteamStatsDir(g_state.steamInstallPath); }

std::string StatsSchemaPath(std::uint32_t appId) { return backup::io::StatsSchemaBinPath(StatsDir(), appId); }

std::uint64_t StateKey(std::uint32_t appId, std::uint32_t accountId) {
    return (static_cast<std::uint64_t>(appId) << 32) | accountId;
}

void SetReason(const char* reason) {
    {
        std::lock_guard<std::mutex> lock(S().mutex);
        S().lastReason = reason;
    }
    // status.json is a snapshot the writer only refreshes on request, and these
    // counters are the only way to see what the page decided without a log.
    ac::status::Write();
}

void RememberPending(std::uint64_t jobId, const Pending& pending) {
    State& s = S();
    std::lock_guard<std::mutex> lock(s.mutex);
    if (!s.pending.emplace(jobId, pending).second)
        return;
    s.pendingOrder.push_back(jobId);
    while (s.pendingOrder.size() > kMaxPending) {
        s.pending.erase(s.pendingOrder.front());
        s.pendingOrder.pop_front();
    }
}

bool TakePending(std::uint64_t jobId, Pending& out) {
    State& s = S();
    std::lock_guard<std::mutex> lock(s.mutex);
    const auto it = s.pending.find(jobId);
    if (it == s.pending.end())
        return false;
    out = it->second;
    s.pending.erase(it);
    ErasePendingOrderLocked(s, jobId);
    return true;
}

// Drops a send that never went out: a failed SendClientServiceCall would
// otherwise leave a pending entry for a reply that cannot arrive.
void ForgetPending(std::uint64_t jobId) {
    State& s = S();
    std::lock_guard<std::mutex> lock(s.mutex);
    if (s.pending.erase(jobId) == 0)
        return;
    ErasePendingOrderLocked(s, jobId);
}

void StoreSchema(std::uint32_t appId, CapturedSchema schema) {
    State& s = S();
    std::lock_guard<std::mutex> lock(s.mutex);
    StoreBoundedLocked(s.schemas, s.schemaOrder, kMaxSchemas, appId, std::move(schema));
}

bool CopySchema(std::uint32_t appId, CapturedSchema& out) {
    State& s = S();
    std::lock_guard<std::mutex> lock(s.mutex);
    const auto it = s.schemas.find(appId);
    if (it == s.schemas.end())
        return false;
    out = it->second;
    return true;
}

bool CopyState(std::uint64_t key, CachedState& out) {
    State& s = S();
    std::lock_guard<std::mutex> lock(s.mutex);
    const auto it = s.states.find(key);
    if (it == s.states.end())
        return false;
    out = it->second;
    return true;
}

// game read (<steam>\appcache\stats\UserGameStatsSchema_<appid>.bin).
//
// The legacy stats path takes its schema from a donor whose account owns the
// game (AchievementModule), so for a managed app the file never appears: the
// client then answers the game with no achievement list at all and Shift+Tab
// shows an empty, disabled tab. The page reply already carries the same
// achievements, so this writes the tree the client would have downloaded.
//
// An existing file is never replaced unless it is Aether's own transcription
// (SchemaCache::StoreTranscribed): a real Steam download stays authoritative,
// while a game that adds achievements bumps the schema version and the
// transcription follows.
void PublishSchemaFile(std::uint32_t appId, CapturedSchema schema) {
    if (StatsDir().empty() || !ac::luadata::HasDepot(appId))
        return;

    SchemaFileInput in;
    in.appId = appId;
    in.version = schema.version;
    in.language = schema.language;
    in.gameName = ac::gamename::ForApp(appId);
    in.entries = std::move(schema.entries);
    const std::size_t count = in.entries.size();
    const std::string bytes = EncodeSchemaFile(in);
    if (bytes.empty())
        return;

    const bool existed = winfile::Exists(detail::StatsSchemaPath(appId));
    ac::hooks::wire::schemacache::SchemaWrite applied = ac::hooks::wire::schemacache::SchemaWrite::Skip;
    if (!ac::hooks::wire::schemacache::StoreTranscribed(appId, bytes, StatsDir(),
                                                        ac::backup::io::BackupDirForApp(appId), in.version,
                                                        static_cast<std::uint32_t>(count), &applied)) {
        AC_LOG_WARN(kModule, "App %u: failed to write transcribed schema into %s.", appId, StatsDir().c_str());
        return;
    }
    if (applied != ac::hooks::wire::schemacache::SchemaWrite::Write)
        return; // already current, or the file is Steam's and not ours to touch
    S().schemaFilesWritten.fetch_add(1, std::memory_order_relaxed);
    ac::status::Write();
    AC_LOG_INFO(kModule,
                "App %u: achievement schema %s in appcache\\stats (%zu achievement(s), v%d, %zu byte): "
                "the overlay reads it at game start.",
                appId, existed ? "rewritten" : "transcribed", count, in.version, bytes.size());
}

// Schedules a read for (app, account). At most one is in flight per pair, so a
// page refresh loop cannot queue unbounded work.
void RequestStateRead(std::uint32_t appId, std::uint32_t accountId) {
    if (accountId == 0 || g_state.steamInstallPath.empty())
        return;
    const std::uint64_t key = StateKey(appId, accountId);
    {
        State& s = S();
        std::lock_guard<std::mutex> lock(s.mutex);
        if (!s.refreshing.insert(key).second)
            return;
    }
    const bool queued = workers::Submit([key, accountId, appId] { ReadStateNow(key, accountId, appId); });
    if (!queued) {
        // Shutdown: leave the cache cold, the held reply times out.
        std::lock_guard<std::mutex> lock(S().mutex);
        S().refreshing.erase(key);
    }
}

} // namespace detail

void RestoreTranscribedSchemas() {
    const std::string root = ac::backup::io::CachedDeskDataDir();
    if (root.empty() || g_state.steamInstallPath.empty())
        return; // no AetherDesk, so nowhere the capture could have been kept
    const std::string statsDir = detail::StatsDir();
    // Win32 matches no wildcard in a directory component, so the walk is one
    // level at a time: every "<backup>\<appid>" folder, then its schema file.
    const std::string pattern = root + "\\backup\\*";
    WIN32_FIND_DATAA fd{};
    HANDLE find = FindFirstFileA(pattern.c_str(), &fd);
    if (find == INVALID_HANDLE_VALUE)
        return; // nothing transcribed yet
    std::size_t restored = 0;
    do {
        if ((fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) == 0)
            continue;
        const std::uint32_t appId = ac::hooks::wire::schemacache::AppIdFromBackupDir(fd.cFileName);
        // The lua file may have been removed since the capture: an app Aether no
        // longer manages is not Aether's to prepare.
        if (appId == 0 || !ac::luadata::HasDepot(appId))
            continue;
        // A cache file Steam wrote itself is authoritative; Restore would leave
        // it alone anyway, this only avoids walking the backup for nothing.
        if (winfile::Exists(detail::StatsSchemaPath(appId)))
            continue;
        if (ac::hooks::wire::schemacache::Restore(appId, statsDir, ac::backup::io::BackupDirForApp(appId))) {
            ++restored;
            AC_LOG_INFO(kModule,
                        "Backup: put the transcribed achievement schema for app %u back into Steam's stats cache.",
                        appId);
        }
    } while (FindNextFileA(find, &fd));
    FindClose(find);
    if (restored != 0)
        ac::status::Write();
}

} // namespace ac::achieve
