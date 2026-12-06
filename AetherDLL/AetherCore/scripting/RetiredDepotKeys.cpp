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
constexpr auto kLockRetryInterval = std::chrono::milliseconds(constants::kRetiredKeysLockRetryMs);
constexpr DWORD kDeleteOnClose = 0x04000000; // FILE_FLAG_DELETE_ON_CLOSE

std::string StorePath() {
    const std::string dataDir = backup::io::CachedDeskDataDir();
    if (dataDir.empty())
        return std::string();
    return (std::filesystem::path(dataDir) / "state" / "retired_depot_keys.json").string();
}

std::string LockPathFor(const std::string& storePath) {
    std::filesystem::path lock(storePath);
    lock.replace_extension(".lock");
    return lock.string();
}

class ScopedStateLock {
  public:
    ScopedStateLock() = default;
    ScopedStateLock(const ScopedStateLock&) = delete;
    ScopedStateLock& operator=(const ScopedStateLock&) = delete;

    ~ScopedStateLock() {
        if (handle_ != INVALID_HANDLE_VALUE)
            CloseHandle(handle_);
    }

    bool Acquire(const std::string& path) {
        const std::filesystem::path target = winfile::ToPath(path);
        if (!target.parent_path().empty() && !winfile::CreateDirPath(target.parent_path()))
            return false;

        const std::wstring wide = target.wstring();
        const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(kLockTimeoutSec);
        while (true) {
            HANDLE h = CreateFileW(wide.c_str(), GENERIC_WRITE, 0, nullptr, CREATE_NEW,
                                   FILE_ATTRIBUTE_NORMAL | kDeleteOnClose, nullptr);
            if (h != INVALID_HANDLE_VALUE) {
                handle_ = h;
                return true;
            }
            const DWORD err = GetLastError();
            if (err != ERROR_FILE_EXISTS && err != ERROR_ACCESS_DENIED) {
                AC_LOG_ERROR(kModule, "Retired keys lock create failed (error=%lu).", err);
                return false;
            }

            // Break a stale lock left behind by a crashed holder. With
            // dwShareMode=0 on both Desk and DLL, DeleteFileW only succeeds
            // once the previous holder's handle is gone.
            WIN32_FILE_ATTRIBUTE_DATA attr = {};
            if (GetFileAttributesExW(wide.c_str(), GetFileExInfoStandard, &attr)) {
                FILETIME nowFt = {};
                GetSystemTimeAsFileTime(&nowFt);
                const auto toU64 = [](FILETIME ft) {
                    return (static_cast<std::uint64_t>(ft.dwHighDateTime) << 32) | ft.dwLowDateTime;
                };
                const std::uint64_t nowTicks = toU64(nowFt);
                const std::uint64_t writeTicks = toU64(attr.ftLastWriteTime);
                if (nowTicks > writeTicks &&
                    (nowTicks - writeTicks) > static_cast<std::uint64_t>(kLockStaleAfterSec) * 10'000'000ULL &&
                    DeleteFileW(wide.c_str()) != 0) {
                    AC_LOG_WARN(kModule, "Broke stale retired depot keys lock %s.", path.c_str());
                    continue;
                }
            }

            if (std::chrono::steady_clock::now() >= deadline) {
                AC_LOG_ERROR(kModule, "Retired depot keys lock stayed busy for %d s: %s.", kLockTimeoutSec,
                             path.c_str());
                return false;
            }
            std::this_thread::sleep_for(kLockRetryInterval);
        }
    }

  private:
    HANDLE handle_ = INVALID_HANDLE_VALUE;
};

void PreserveCorruptCopy(const std::string& path) {
    try {
        const std::string backup = path + ".corrupt-" + std::to_string(std::time(nullptr));
        std::error_code ec;
        std::filesystem::copy_file(winfile::ToPath(path), winfile::ToPath(backup),
                                   std::filesystem::copy_options::none, ec);
        if (!ec)
            AC_LOG_WARN(kModule, "Preserved corrupt retired depot keys store as %s.", backup.c_str());
        // Forensics copy is best-effort; failure must not alter the abort path.
        // NOLINTNEXTLINE(bugprone-empty-catch)
    } catch (...) {
    }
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
    const std::filesystem::path target = winfile::ToPath(path);
    if (!target.parent_path().empty() && !winfile::CreateDirPath(target.parent_path()))
        return false;

    const std::string body = SerializeJson(keys);
    static std::atomic<std::uint64_t> s_tmpSeq{0};
    const std::uint64_t seq = s_tmpSeq.fetch_add(1, std::memory_order_relaxed);
    const std::string temporary =
        path + ".tmp." + std::to_string(GetCurrentProcessId()) + "." + std::to_string(seq);
    {
        std::ofstream output(winfile::ToPath(temporary), std::ios::binary | std::ios::trunc);
        if (!output)
            return false;
        output.write(body.data(), static_cast<std::streamsize>(body.size()));
        if (!output) {
            output.close();
            winfile::Delete(temporary);
            return false;
        }
    }
    if (!backup::io::AtomicReplace(temporary, path)) {
        winfile::Delete(temporary);
        return false;
    }
    return true;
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

    ScopedStateLock lock;
    if (!lock.Acquire(LockPathFor(path))) {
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

    ScopedStateLock lock;
    if (!lock.Acquire(LockPathFor(path))) {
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

    ScopedStateLock lock;
    if (!lock.Acquire(LockPathFor(path))) {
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
