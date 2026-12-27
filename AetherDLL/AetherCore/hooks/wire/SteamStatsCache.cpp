#include "pch.h"
#include "hooks/wire/SteamStatsCache.h"

#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <fstream>
#include <functional>
#include <mutex>
#include <unordered_map>

#include "core/AetherCoreState.h"
#include "core/Logger.h"
#include "hooks/wire/AchievementUserState.h"
#include "hooks/wire/BackupIo.h"
#include "hooks/wire/SchemaBuckets.h"
#include "hooks/wire/StatsBinPolicy.h"
#include "hooks/wire/UserStatsSnapshot.h"
#include "utils/KeyValues.h"
#include "utils/WinFile.h"

namespace ac::backup::statscache {
namespace {

constexpr const char* kModule = "Wire.Achievement";

// ---------------------------------------------------------------------------
// Copy of the Steam cache .bins (account stats + schema).
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// SCHEMA-DRIVEN interpretation of bitfield stats.
//
// The safe way to know whether a stat is an achievement bucket is reading
// the game schema (appcache\stats\UserGameStatsSchema_<appid>.bin): the
// "stats" section holds one dictionary per bucket, and buckets with a
// "bits" sub-dictionary are achievement bitfields. This removes every
// heuristic: Stanley uses bucket 3 with bits 0-4 (ignored by the fast-log
// "bit >= 8" threshold), Spider-Man uses buckets 0/200/201.
//
// Per-app cache shared by the 5466 path (Steam's network thread) and the backup
// worker, so every access goes through g_schemaMutex. SchemaBucketsFor hands out
// a copy: a set can be replaced in the same session when a missing schema
// appears, so a reference into the map would not stay valid across threads.
// ---------------------------------------------------------------------------
std::mutex g_schemaMutex;
std::unordered_map<steam::AppId, std::unordered_set<std::uint32_t>> g_schemaBuckets;
std::unordered_set<steam::AppId> g_schemaParsed;
std::unordered_set<steam::AppId> g_schemaCorruptLogged;

bool ParseSchemaBuckets(const std::string& path, std::unordered_set<std::uint32_t>& out, std::size_t& outBytes) {
    outBytes = 0;
    std::ifstream f(winfile::ToPath(path), std::ios::binary);
    if (!f.is_open())
        return false;
    std::vector<std::uint8_t> buf((std::istreambuf_iterator<char>(f)), std::istreambuf_iterator<char>());
    outBytes = buf.size();
    if (buf.empty())
        return false;
    detail::SchemaBucketWalker walker;
    if (!kv1::WalkBinary(buf.data(), buf.size(), walker))
        return false;
    out = std::move(walker.buckets);
    return true;
}

bool IsValidKv1File(const std::string& path) {
    std::ifstream f(winfile::ToPath(path), std::ios::binary);
    if (!f.is_open())
        return false;
    const std::vector<std::uint8_t> buf((std::istreambuf_iterator<char>(f)), std::istreambuf_iterator<char>());
    if (buf.empty())
        return false;
    kv1::Visitor noop;
    return kv1::WalkBinary(buf.data(), buf.size(), noop);
}

bool AtomicCopyFile(const std::string& src, const std::string& dst) {
    const std::string staging = io::UniqueStagingPath(dst);
    return winfile::CopyOverwrite(src, staging) && io::AtomicReplace(staging, dst);
}

// Caller holds g_schemaMutex. A missing or malformed schema is NOT remembered
// as parsed: the file can appear or be repaired later in the same session, and
// the next lookup must then see the real bucket set.
const std::unordered_set<std::uint32_t>& SchemaBucketsLocked(steam::AppId appId) {
    if (!g_schemaParsed.contains(appId)) {
        const std::string path =
            g_state.steamInstallPath + "\\appcache\\stats\\UserGameStatsSchema_" + std::to_string(appId) + ".bin";
        if (winfile::Exists(path)) {
            std::unordered_set<std::uint32_t> buckets;
            std::size_t bytes = 0;
            if (ParseSchemaBuckets(path, buckets, bytes)) {
                g_schemaBuckets[appId] = std::move(buckets);
                g_schemaParsed.insert(appId);
                if (g_schemaCorruptLogged.erase(appId) > 0) {
                    AC_LOG_INFO(kModule, "Backup: schema for AppID %u recovered -> %zu achievement bucket(s).", appId,
                                g_schemaBuckets[appId].size());
                } else {
                    AC_LOG_DEBUG(kModule, "Backup: schema for AppID %u -> %zu achievement bucket(s).", appId,
                                 g_schemaBuckets[appId].size());
                }
            } else if (g_schemaCorruptLogged.insert(appId).second) {
                AC_LOG_WARN(kModule,
                            "Backup: schema UserGameStatsSchema_%u.bin is unreadable or malformed (%zu byte(s)); "
                            "ignoring until replaced.",
                            appId, bytes);
            }
        }
    }
    static const std::unordered_set<std::uint32_t> kEmpty;
    const auto it = g_schemaBuckets.find(appId);
    return it != g_schemaBuckets.end() ? it->second : kEmpty;
}

// ---------------------------------------------------------------------------
// "Richness" evaluation of a UserGameStats file via the shared KV1 parser
// (achieve::ParseUserState). When schemaBuckets is known, filters strictly to
// achievement buckets so numeric counter stats (e.g. 7 -> 8) never trip the
// monotone guard. -1 = unreadable or malformed.
// ---------------------------------------------------------------------------

int CountAchievementsInBinFileImpl(const std::string& path, const std::unordered_set<std::uint32_t>& schemaBuckets) {
    std::ifstream f(winfile::ToPath(path), std::ios::binary);
    if (!f.is_open())
        return -1;
    const std::vector<std::uint8_t> buf((std::istreambuf_iterator<char>(f)), std::istreambuf_iterator<char>());
    if (buf.empty())
        return -1;
    achieve::UserState state;
    if (!achieve::ParseUserState(buf.data(), buf.size(), state))
        return -1;
    if (schemaBuckets.empty())
        return static_cast<int>(state.unlocked.size());
    int count = 0;
    for (const auto& [internalKey, unlockTime] : state.unlocked) {
        (void)unlockTime;
        if (schemaBuckets.contains(internalKey / 256u))
            ++count;
    }
    return count;
}

// Copies the Steam cache .bins (account stats + schema). `force` skips the
// rate-limit (used for shutdown final copies); otherwise the worker limits
// copies of the same (app, account) to one every kBinCopyMinInterval so it
// does not copy the file on every game-saved stat.
constexpr auto kBinCopyMinInterval = std::chrono::seconds(60);

// Worker-exclusive ownership: last copy instant per (app, account).
std::unordered_map<std::uint64_t, std::chrono::steady_clock::time_point> g_lastBinCopy;

void BackupStatsBinsImpl(steam::AppId appId, std::uint32_t accountId, bool force = false) {
    const std::string statsDir = g_state.steamInstallPath + "\\appcache\\stats";
    const std::string dstDir = io::BackupDirForApp(appId);
    if (dstDir.empty())
        return; // backup unavailable (no AetherData)

    if (!force) {
        const std::uint64_t key = (static_cast<std::uint64_t>(appId) << 32) | accountId;
        const auto now = std::chrono::steady_clock::now();
        auto it = g_lastBinCopy.find(key);
        if (it != g_lastBinCopy.end() && now - it->second < kBinCopyMinInterval) {
            return; // recently copied: skip silently
        }
        g_lastBinCopy[key] = now;
    }

    const std::string userBin = "UserGameStats_" + std::to_string(accountId) + "_" + std::to_string(appId) + ".bin";
    const std::string schemaBin = "UserGameStatsSchema_" + std::to_string(appId) + ".bin";
    const std::string srcUserBin = statsDir + "\\" + userBin;
    const std::string dstUserBin = dstDir + "\\" + userBin;
    const std::string srcSchemaBin = statsDir + "\\" + schemaBin;
    const std::string dstSchemaBin = dstDir + "\\" + schemaBin;

    // Sync the schema first so a corrupted Steam schema healed from backup is
    // immediately available to SchemaBucketsFor(appId) below.
    if (winfile::Exists(srcSchemaBin)) {
        const bool srcSchemaValid = IsValidKv1File(srcSchemaBin);
        const bool dstSchemaExists = winfile::Exists(dstSchemaBin);
        const bool dstSchemaValid = dstSchemaExists && IsValidKv1File(dstSchemaBin);
        switch (policy::DecideSchemaBinAction(srcSchemaValid, dstSchemaExists, dstSchemaValid)) {
        case policy::SchemaBinAction::CopyToBackup:
            if (!AtomicCopyFile(srcSchemaBin, dstSchemaBin)) {
                AC_LOG_WARN(kModule, "Backup: copy of %s failed.", schemaBin.c_str());
            }
            break;
        case policy::SchemaBinAction::RestoreFromBackup:
            if (AtomicCopyFile(dstSchemaBin, srcSchemaBin)) {
                AC_LOG_WARN(kModule, "Backup: %s in Steam's cache was unreadable/malformed; restored valid backup.",
                            schemaBin.c_str());
            } else {
                AC_LOG_WARN(kModule, "Backup: %s in Steam's cache is unreadable/malformed and backup restore failed.",
                            schemaBin.c_str());
            }
            break;
        case policy::SchemaBinAction::SkipCorruptSource:
            AC_LOG_WARN(kModule, "Backup: %s in Steam's cache is unreadable/malformed and no backup exists; skipping.",
                        schemaBin.c_str());
            break;
        case policy::SchemaBinAction::SkipBothCorrupt:
            AC_LOG_WARN(kModule, "Backup: both Steam's cache and backup copy of %s are unreadable/malformed; skipping.",
                        schemaBin.c_str());
            break;
        }
    }

    if (winfile::Exists(srcUserBin)) {
        // MONOTONE & CORRUPTION GUARD: never overwrite a valid backup with a
        // corrupt or poorer Steam cache. Restore the valid backup back into
        // Steam's cache instead.
        const auto buckets = SchemaBucketsFor(appId);
        const int srcCount = CountAchievementsInBinFileImpl(srcUserBin, buckets);
        const bool dstExists = winfile::Exists(dstUserBin);
        const int dstCount = dstExists ? CountAchievementsInBinFileImpl(dstUserBin, buckets) : -1;

        switch (policy::DecideStatsBinAction(srcCount, dstExists, dstCount)) {
        case policy::StatsBinAction::RestoreFromBackup:
            if (AtomicCopyFile(dstUserBin, srcUserBin)) {
                if (srcCount < 0) {
                    AC_LOG_WARN(kModule,
                                "Backup: %s in Steam's cache was unreadable/malformed; restored valid backup (%d "
                                "achievement(s)).",
                                userBin.c_str(), dstCount);
                } else {
                    AC_LOG_INFO(kModule,
                                "Backup: %s lost achievements (%d now, %d in the backup); the backup copy is back in "
                                "Steam's cache.",
                                userBin.c_str(), srcCount, dstCount);
                }
            } else if (srcCount < 0) {
                AC_LOG_WARN(kModule,
                            "Backup: %s in Steam's cache is unreadable/malformed and backup restore (%d "
                            "achievement(s)) failed.",
                            userBin.c_str(), dstCount);
            } else {
                AC_LOG_WARN(kModule,
                            "Backup: %s lost achievements (%d now, %d in the backup) and the backup copy could "
                            "not be restored.",
                            userBin.c_str(), srcCount, dstCount);
            }
            break;
        case policy::StatsBinAction::CopyToBackup:
            if (dstExists && dstCount < 0) {
                AC_LOG_WARN(kModule,
                            "Backup: existing backup copy of %s was unreadable/malformed; replacing with Steam's "
                            "valid copy (%d achievement(s)).",
                            userBin.c_str(), srcCount);
            }
            if (AtomicCopyFile(srcUserBin, dstUserBin)) {
                AC_LOG_INFO(kModule, "Backup: copied %s to %s.", userBin.c_str(), dstDir.c_str());
            } else {
                AC_LOG_WARN(kModule, "Backup: copy of %s failed.", userBin.c_str());
            }
            break;
        case policy::StatsBinAction::SkipCorruptSource:
            AC_LOG_WARN(kModule, "Backup: %s in Steam's cache is unreadable/malformed and no backup exists; skipping.",
                        userBin.c_str());
            break;
        case policy::StatsBinAction::SkipBothCorrupt:
            AC_LOG_WARN(kModule, "Backup: both Steam's cache and backup copy of %s are unreadable/malformed; skipping.",
                        userBin.c_str());
            break;
        }
    } else {
        AC_LOG_DEBUG(kModule, "Backup: %s not present yet in appcache\\stats.", userBin.c_str());
    }
}

// Steam writes the unlock date into the stats file a moment AFTER the game's
// commit, so the snapshot written while handling that commit only knows the ids
// (unlock_time 0, "baseline"). The backup copy of the file is the dated one:
// reading it back is what keeps a rebuild from the JSON, and the achievement
// page's local fallback, from losing the real times.
//
// The backup copy is the source of truth here, not Steam's cache: the monotone
// guard may have just restored the richer copy into the cache, and the backup
// is the one that survives a wipe.
void SyncDatesFromStatsBin(steam::AppId appId, std::uint32_t accountId, const std::string& binPath) {
    const std::string snapshotPath = snapshot::SnapshotPath(appId, accountId);
    if (snapshotPath.empty())
        return;
    std::ifstream file(winfile::ToPath(binPath), std::ios::binary);
    if (!file.is_open())
        return;
    const std::vector<std::uint8_t> buf((std::istreambuf_iterator<char>(file)), std::istreambuf_iterator<char>());

    // Rows collected before a truncation stay usable: a partial file can still
    // carry dates for the unlocks it holds.
    achieve::UserState state;
    if (!achieve::ParseUserState(buf.data(), buf.size(), state)) {
        AC_LOG_DEBUG(kModule,
                     "Backup: date sync parsed %s with truncation/errors (%zu byte(s), %zu unlock(s) recovered).",
                     binPath.c_str(), buf.size(), state.unlocked.size());
    }
    if (state.unlocked.empty())
        return;

    snapshot::SnapshotData snap = snapshot::Load(snapshotPath);
    if (snap.unlocks.empty())
        return;

    // Ids still waiting for a date: only these can be adopted, and naming them
    // after the merge is what ties the real time to the achievement in the log.
    std::vector<std::uint32_t> pending;
    for (const auto& entry : snap.unlocks)
        if (entry.unlockTime == 0)
            pending.push_back(entry.id);

    const std::size_t adopted = snapshot::MergeUnlockTimes(snap, state.unlocked);
    if (adopted == 0)
        return; // nothing changed: the snapshot file keeps its bytes and mtime

    // Individual SteamID64 derived from the account id: the snapshot header
    // keeps the same identity the commit path writes.
    constexpr std::uint64_t kIndividualBase = 76561197960265728ull;
    snapshot::Save(snapshotPath, appId, accountId, kIndividualBase + accountId, snap);
    for (const std::uint32_t id : pending) {
        for (const auto& entry : snap.unlocks) {
            if (entry.id != id || entry.unlockTime == 0)
                continue;
            AC_LOG_INFO(kModule, "Backup: achievement %u of app %u unlocked at %s (date read from Steam's stats file).",
                        id, appId, io::FormatUnixTime(entry.unlockTime).c_str());
        }
    }
    AC_LOG_DEBUG(kModule, "Backup: adopted %zu of %zu baseline unlock date(s) for app %u from %s.", adopted,
                 pending.size(), appId, binPath.c_str());
}

} // namespace

void BackupStatsBins(steam::AppId appId, std::uint32_t accountId, bool force) {
    BackupStatsBinsImpl(appId, accountId, force);
    // Dates live in the file, so they are repaired wherever the file is copied:
    // unlock, session start, periodic checkpoint, end of session, startup scan.
    const std::string dstDir = io::BackupDirForApp(appId);
    if (dstDir.empty())
        return;
    SyncDatesFromStatsBin(appId, accountId,
                          dstDir + "\\UserGameStats_" + std::to_string(accountId) + "_" + std::to_string(appId) +
                              ".bin");
}

int CountAchievementsInBinFile(const std::string& path, const std::unordered_set<std::uint32_t>& schemaBuckets) {
    return CountAchievementsInBinFileImpl(path, schemaBuckets);
}

std::unordered_set<std::uint32_t> SchemaBucketsFor(steam::AppId appId) {
    std::lock_guard<std::mutex> lock(g_schemaMutex);
    return SchemaBucketsLocked(appId);
}

} // namespace ac::backup::statscache
