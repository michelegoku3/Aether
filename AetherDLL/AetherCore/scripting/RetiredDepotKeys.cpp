#include "pch.h"
#include "scripting/RetiredDepotKeys.h"

#include <atomic>
#include <chrono>
#include <ctime>
#include <filesystem>
#include <fstream>
#include <iterator>
#include <optional>
#include <string>
#include <thread>
#include <unordered_map>
#include <unordered_set>
#include <vector>

#include "core/AetherCoreState.h"
#include "core/Constants.h"
#include "core/Logger.h"
#include "hooks/wire/BackupIo.h"
#include "scripting/LuaData.h"
#include "scripting/RetiredDepotKeysCodec.h"
#include "utils/SteamLibraryPaths.h"
#include "utils/Strings.h"
#include "utils/WinFile.h"

namespace ac::retiredkeys {
namespace {

constexpr const char* kModule = "RetiredKeys";
constexpr int kLockStaleAfterSec = constants::kRetiredKeysLockStaleAfterSec;
constexpr int kLockTimeoutSec = constants::kRetiredKeysLockTimeoutSec;
constexpr int kLockRetryMs = constants::kRetiredKeysLockRetryMs;

std::string StorePath() {
    const std::string dataDir = backup::io::CachedDeskDataDir();
    if (dataDir.empty())
        return std::string();
    return (std::filesystem::path(dataDir) / "state" / "retired_depot_keys.json").string();
}

bool AcquireStoreLock(winfile::ScopedFileLock& lock, const std::string& storePath) {
    const std::string lockPath = winfile::LockPathFor(storePath);
    bool brokeStale = false;
    DWORD err = 0;
    const auto status = lock.Acquire(lockPath, kLockTimeoutSec, kLockStaleAfterSec, kLockRetryMs, &brokeStale, &err);
    if (brokeStale)
        AC_LOG_WARN(kModule, "Broke stale retired depot keys lock %s.", lockPath.c_str());
    if (status == winfile::LockAcquireStatus::Acquired)
        return true;
    if (status == winfile::LockAcquireStatus::TimedOut) {
        AC_LOG_ERROR(kModule, "Retired depot keys lock stayed busy for %d s: %s.", kLockTimeoutSec, lockPath.c_str());
    } else {
        AC_LOG_ERROR(kModule, "Retired keys lock create failed (error=%lu).", err);
    }
    return false;
}

void PreserveCorruptCopy(const std::string& path) {
    std::string backup;
    if (winfile::PreserveCorruptCopy(path, &backup))
        AC_LOG_WARN(kModule, "Preserved corrupt retired depot keys store as %s.", backup.c_str());
}

// Reads the JSON store strictly for read-modify-write safety: missing file ->
// empty map; present but unreadable or corrupt file -> preserve a .corrupt-*
// copy and return std::nullopt so callers never overwrite and wipe prior keys.
std::optional<std::unordered_map<steam::AppId, std::string>> ReadStoreStrict(const std::string& path) {
    std::error_code ec;
    if (!std::filesystem::exists(winfile::ToPath(path), ec) || ec)
        return std::unordered_map<steam::AppId, std::string>{};

    std::ifstream input(winfile::ToPath(path), std::ios::binary);
    if (!input) {
        AC_LOG_WARN(kModule, "Failed to open %s; refusing destructive overwrite.", path.c_str());
        PreserveCorruptCopy(path);
        return std::nullopt;
    }
    const std::string body((std::istreambuf_iterator<char>(input)), std::istreambuf_iterator<char>());
    const auto parsed = ParseJson(body);
    if (!parsed) {
        AC_LOG_WARN(kModule, "Failed to parse %s; preserving corrupt store and skipping write.", path.c_str());
        PreserveCorruptCopy(path);
        return std::nullopt;
    }
    return *parsed;
}

bool WriteStoreAtomic(const std::string& path, const std::unordered_map<steam::AppId, std::string>& keys) {
    return winfile::WriteTextAtomically(path, SerializeJson(keys), /*createParents=*/true);
}

// Collects every depot id referenced in InstalledDepots or MountedDepots across
// every Steam library's `appmanifest_*.acf`.
// Returns std::nullopt if any ACF cannot be read (e.g. Steam is mid-write) so
// callers never prune retired keys prematurely.
std::optional<std::unordered_set<steam::AppId>> CollectAllAcfReferencedDepots() {
    if (g_state.steamInstallPath.empty())
        return std::nullopt;

    std::unordered_set<steam::AppId> referenced;
    for (const std::string& steamappsDir : steamlibrary::SteamAppsDirs(g_state.steamInstallPath)) {
        std::error_code ec;
        if (!std::filesystem::exists(winfile::ToPath(steamappsDir), ec) || ec)
            continue;
        std::filesystem::directory_iterator it(winfile::ToPath(steamappsDir), ec);
        if (ec)
            return std::nullopt;
        const std::filesystem::directory_iterator end;
        for (; it != end; it.increment(ec)) {
            if (ec)
                return std::nullopt;
            if (!it->is_regular_file(ec) || ec)
                continue;
            const std::string name = ac::strings::Narrow(it->path().filename().wstring());
            if (name.size() <= 16 || name.rfind("appmanifest_", 0) != 0 ||
                name.compare(name.size() - 4, 4, ".acf") != 0)
                continue;
            std::ifstream input(it->path(), std::ios::binary);
            if (!input.is_open()) {
                AC_LOG_DEBUG(kModule, "Aborting ACF scan: could not read %s (Steam may be writing).", name.c_str());
                return std::nullopt;
            }
            const std::string content((std::istreambuf_iterator<char>(input)), std::istreambuf_iterator<char>());
            if (!input.good() && !input.eof())
                return std::nullopt;
            ExtractAcfReferencedDepots(content, referenced);
        }
    }
    return referenced;
}

} // namespace

void LoadAndPruneAtStartup() {
    const std::string path = StorePath();
    if (path.empty())
        return;

    winfile::ScopedFileLock lock;
    if (!AcquireStoreLock(lock, path)) {
        AC_LOG_WARN(kModule, "Could not acquire lock on %s at startup; skipping retired key load.", path.c_str());
        return;
    }

    auto storedOpt = ReadStoreStrict(path);
    if (!storedOpt || storedOpt->empty())
        return;
    auto stored = std::move(*storedOpt);

    const std::size_t loadedCount = stored.size();
    luadata::SeedRetiredDepotKeys(stored);

    std::size_t prunedCount = 0;
    if (const auto referenced = CollectAllAcfReferencedDepots()) {
        prunedCount = luadata::PruneRetiredDepotKeys(*referenced);
    }

    const auto remaining = luadata::RetiredDepotKeysSnapshot();
    if (remaining.size() != loadedCount) {
        (void)WriteStoreAtomic(path, remaining);
    }

    AC_LOG_INFO(kModule, "Startup retired depot keys: loaded=%zu pruned=%zu active_for_teardown=%zu.", loadedCount,
                prunedCount, remaining.size());
}

void PersistFromMemory() {
    const auto inMemory = luadata::RetiredDepotKeysSnapshot();
    if (inMemory.empty())
        return;

    const std::string path = StorePath();
    if (path.empty())
        return;

    winfile::ScopedFileLock lock;
    if (!AcquireStoreLock(lock, path)) {
        AC_LOG_WARN(kModule, "Could not acquire lock on %s to persist %zu retired key(s).", path.c_str(),
                    inMemory.size());
        return;
    }

    auto mergedOpt = ReadStoreStrict(path);
    if (!mergedOpt)
        return;
    auto merged = std::move(*mergedOpt);
    std::size_t added = 0;
    for (const auto& [depotId, hexKey] : inMemory) {
        const auto it = merged.find(depotId);
        if (it == merged.end() || it->second != hexKey) {
            merged[depotId] = hexKey;
            ++added;
        }
    }
    if (added == 0)
        return;

    if (WriteStoreAtomic(path, merged)) {
        AC_LOG_INFO(kModule, "Persisted %zu retired depot key(s) (total=%zu) to %s.", added, merged.size(),
                    path.c_str());
    } else {
        AC_LOG_WARN(kModule, "Failed to write %s.", path.c_str());
    }
}

void PruneAgainstInstalledAcfs() {
    const auto before = luadata::RetiredDepotKeysSnapshot();
    if (before.empty())
        return;

    const auto referenced = CollectAllAcfReferencedDepots();
    if (!referenced) {
        AC_LOG_DEBUG(kModule, "Skipped retired key prune: ACF scan was incomplete.");
        return;
    }

    const std::size_t pruned = luadata::PruneRetiredDepotKeys(*referenced);
    if (pruned == 0)
        return;

    const auto remaining = luadata::RetiredDepotKeysSnapshot();
    AC_LOG_INFO(kModule, "Pruned %zu retired depot key(s) no longer referenced by Steam ACFs (remaining=%zu).", pruned,
                remaining.size());

    const std::string path = StorePath();
    if (path.empty())
        return;

    winfile::ScopedFileLock lock;
    if (!AcquireStoreLock(lock, path)) {
        AC_LOG_WARN(kModule, "Could not acquire lock on %s to prune %zu key(s) on disk.", path.c_str(), pruned);
        return;
    }

    auto storedOpt = ReadStoreStrict(path);
    if (!storedOpt)
        return;
    auto stored = std::move(*storedOpt);
    std::size_t diskRemoved = 0;
    for (auto it = stored.begin(); it != stored.end();) {
        if (referenced->count(it->first) == 0) {
            it = stored.erase(it);
            ++diskRemoved;
        } else {
            ++it;
        }
    }
    if (diskRemoved > 0)
        (void)WriteStoreAtomic(path, stored);
}

} // namespace ac::retiredkeys
