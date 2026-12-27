#include "pch.h"
#include "hooks/wire/CrackAchievementIngest.h"

#include <windows.h>

#include <atomic>
#include <ctime>
#include <fstream>
#include <mutex>
#include <string>
#include <vector>

#include "core/AetherCoreState.h"
#include "core/Logger.h"
#include "core/PayloadConfig.h"
#include "core/Workers.h"
#include "credentials/CredentialStore.h"
#include "hooks/steamclient/OwnershipHooks.h"
#include "hooks/wire/AchievementBackup.h"
#include "hooks/wire/AchievementStatsSchema.h"
#include "hooks/wire/AchievementUi.h"
#include "hooks/wire/AchievementUserState.h"
#include "hooks/wire/BackupIo.h"
#include "hooks/wire/CrackAchievementPolicy.h"
#include "utils/WinFile.h"

namespace ac::hooks::CrackAchievementIngest {
namespace {

constexpr const char* kModule = "CrackAch";

// Pipe server stop event (private service lifecycle, allowed per ARCHITECTURE.md).
std::mutex s_pipeStopMutex;
HANDLE s_pipeStopEvent = nullptr;

std::string StatsDir() {
    if (g_state.steamInstallPath.empty())
        return {};
    return g_state.steamInstallPath + "\\appcache\\stats";
}

std::string SchemaPath(std::uint32_t appId) {
    const std::string dir = StatsDir();
    if (dir.empty())
        return {};
    return dir + "\\UserGameStatsSchema_" + std::to_string(appId) + ".bin";
}

std::string UserStatsPath(std::uint32_t accountId, std::uint32_t appId) {
    const std::string dir = StatsDir();
    if (dir.empty())
        return {};
    return dir + "\\UserGameStats_" + std::to_string(accountId) + "_" + std::to_string(appId) + ".bin";
}

bool ReadBytes(const std::string& path, std::vector<std::uint8_t>& out) {
    std::ifstream in(winfile::ToPath(path), std::ios::binary | std::ios::ate);
    if (!in.is_open())
        return false;
    const auto sz = in.tellg();
    if (sz <= 0 || sz > static_cast<std::streamoff>(16LL * 1024 * 1024))
        return false;
    out.resize(static_cast<std::size_t>(sz));
    in.seekg(0);
    return static_cast<bool>(in.read(reinterpret_cast<char*>(out.data()), sz));
}

bool WriteBytesAtomically(const std::string& path, const std::vector<std::uint8_t>& bytes) {
    if (path.empty() || bytes.empty())
        return false;
    static std::atomic<std::uint64_t> s_seq{0};
    const std::string tmp =
        path + ".tmp." + std::to_string(GetCurrentProcessId()) + "." + std::to_string(s_seq.fetch_add(1));
    {
        std::ofstream out(winfile::ToPath(tmp), std::ios::binary | std::ios::trunc);
        if (!out.is_open())
            return false;
        out.write(reinterpret_cast<const char*>(bytes.data()), static_cast<std::streamsize>(bytes.size()));
        if (!out.good())
            return false;
    }
    if (!winfile::MoveReplace(tmp, path)) {
        winfile::Delete(tmp);
        return false;
    }
    return true;
}

bool ResolveAccount(std::uint32_t& outAccountId, std::uint64_t& outSteamId64) {
    std::uint64_t sid = 0;
    {
        std::lock_guard<std::mutex> lock(g_state.presence.mutex);
        sid = g_state.presence.selfSteamId;
    }
    if (sid != 0u) {
        outSteamId64 = sid;
        outAccountId = static_cast<std::uint32_t>(sid & 0xFFFFFFFFull);
        return outAccountId != 0u;
    }
    const std::uint32_t active = credential::ReadActiveUserId();
    if (active != 0u) {
        outAccountId = active;
        outSteamId64 = 0x0110000100000000ull | static_cast<std::uint64_t>(active);
        return true;
    }
    return false;
}

bool LoadSchemaForApp(std::uint32_t appId, achieve::StatsSchema& out) {
    std::vector<std::uint8_t> bytes;
    const std::string livePath = SchemaPath(appId);
    if (!livePath.empty() && ReadBytes(livePath, bytes)) {
        achieve::ParseStatsSchema(bytes.data(), bytes.size(), out);
        return !out.achievementKeyByName.empty() || !out.statIdByName.empty();
    }
    const std::string backupDir = backup::io::BackupDirForApp(appId);
    if (!backupDir.empty()) {
        const std::string bakPath = backupDir + "\\UserGameStatsSchema_" + std::to_string(appId) + ".bin";
        if (ReadBytes(bakPath, bytes)) {
            achieve::ParseStatsSchema(bytes.data(), bytes.size(), out);
            return !out.achievementKeyByName.empty() || !out.statIdByName.empty();
        }
    }
    return false;
}

std::uint64_t DedupKey(std::uint32_t appId, std::uint32_t internalKey) noexcept {
    return (static_cast<std::uint64_t>(appId) << 32) | static_cast<std::uint64_t>(internalKey);
}

void TriggerSchemaPrefetchIfNeeded(std::uint32_t appId) {
    bool shouldPrefetch = false;
    {
        std::lock_guard<std::mutex> lock(g_state.achievements.crack.mutex);
        shouldPrefetch = g_state.achievements.crack.pending.MarkPrefetchRequested(appId);
    }
    if (shouldPrefetch) {
        AC_LOG_INFO(kModule, "App %u: schema missing on disk; requesting AchievementUi prefetch.", appId);
        achieve::PrefetchApps({appId}, "crack_ach");
    }
}

void CommitUnlockOnWorker(std::uint32_t appId, const std::string& apiName, std::uint32_t unlockTime,
                          const std::string& source) {
    auto& st = g_state.achievements.crack;

    std::uint32_t accountId = 0;
    std::uint64_t steamId64 = 0;
    if (!ResolveAccount(accountId, steamId64)) {
        bool added = false;
        {
            std::lock_guard<std::mutex> lock(st.mutex);
            added = st.pending.BufferUnlock(appId, apiName, unlockTime, source.c_str());
        }
        if (added) {
            st.bufferedCount.fetch_add(1, std::memory_order_relaxed);
            AC_LOG_INFO(kModule, "App %u: buffered unlock '%s' (source=%s, reason=no_account).", appId, apiName.c_str(),
                        source.c_str());
        }
        return;
    }

    achieve::StatsSchema schema;
    if (!LoadSchemaForApp(appId, schema)) {
        bool added = false;
        {
            std::lock_guard<std::mutex> lock(st.mutex);
            added = st.pending.BufferUnlock(appId, apiName, unlockTime, source.c_str());
        }
        if (added) {
            st.bufferedCount.fetch_add(1, std::memory_order_relaxed);
            AC_LOG_INFO(kModule, "App %u: buffered unlock '%s' (source=%s, reason=schema_missing).", appId,
                        apiName.c_str(), source.c_str());
        }
        TriggerSchemaPrefetchIfNeeded(appId);
        return;
    }

    const auto it = schema.achievementKeyByName.find(apiName);
    if (it == schema.achievementKeyByName.end()) {
        AC_LOG_WARN(kModule, "App %u: achievement '%s' not found in schema (%zu known; source=%s).", appId,
                    apiName.c_str(), schema.achievementKeyByName.size(), source.c_str());
        return;
    }

    const std::uint32_t internalKey = it->second;
    const std::uint32_t effectiveTime = unlockTime != 0u ? unlockTime : static_cast<std::uint32_t>(std::time(nullptr));

    {
        std::lock_guard<std::mutex> lock(st.mutex);
        const auto dIt = st.committedUnlocks.find(DedupKey(appId, internalKey));
        if (dIt != st.committedUnlocks.end() && dIt->second != 0u && dIt->second <= effectiveTime) {
            st.dedupSkipped.fetch_add(1, std::memory_order_relaxed);
            AC_LOG_DEBUG(kModule, "App %u: dedup-skipped unlock '%s' key=%u (source=%s).", appId, apiName.c_str(),
                         internalKey, source.c_str());
            return;
        }
    }

    // Serialize read-modify-write across Level 1 IPC and Level 2 watcher.
    bool wroteFile = false;
    std::uint32_t finalTime = effectiveTime;
    {
        std::lock_guard<std::mutex> ioLock(st.commitMutex);
        const std::string livePath = UserStatsPath(accountId, appId);
        if (livePath.empty()) {
            AC_LOG_WARN(kModule, "App %u: Steam stats dir unavailable; cannot commit '%s'.", appId, apiName.c_str());
            return;
        }

        achieve::UserState merged;
        std::vector<std::uint8_t> liveBytes;
        if (ReadBytes(livePath, liveBytes)) {
            achieve::ParseUserState(liveBytes.data(), liveBytes.size(), merged);
        }
        const std::string backupDir = backup::io::BackupDirForApp(appId);
        if (!backupDir.empty()) {
            const std::string bakPath =
                backupDir + "\\UserGameStats_" + std::to_string(accountId) + "_" + std::to_string(appId) + ".bin";
            std::vector<std::uint8_t> bakBytes;
            if (ReadBytes(bakPath, bakBytes)) {
                achieve::UserState bakState;
                achieve::ParseUserState(bakBytes.data(), bakBytes.size(), bakState);
                achieve::MergeUserState(merged, bakState);
            }
        }

        const auto existing = merged.unlocked.find(internalKey);
        if (existing != merged.unlocked.end() && existing->second != 0u && existing->second <= effectiveTime) {
            finalTime = existing->second;
        } else {
            merged.unlocked[internalKey] = effectiveTime;
            const std::vector<std::uint8_t> encoded = achieve::SerializeUserState(merged);
            winfile::CreateDir(StatsDir());
            wroteFile = WriteBytesAtomically(livePath, encoded);
            if (!wroteFile) {
                AC_LOG_WARN(kModule, "App %u: failed atomic write to %s for '%s'.", appId, livePath.c_str(),
                            apiName.c_str());
                return;
            }
        }
    }

    {
        std::lock_guard<std::mutex> lock(st.mutex);
        st.committedUnlocks[DedupKey(appId, internalKey)] = finalTime;
    }

    if (!wroteFile) {
        st.dedupSkipped.fetch_add(1, std::memory_order_relaxed);
        AC_LOG_DEBUG(kModule, "App %u: unlock '%s' already present on disk (time=%u, source=%s).", appId,
                     apiName.c_str(), finalTime, source.c_str());
        return;
    }

    st.ingestedUnlocks.fetch_add(1, std::memory_order_relaxed);
    AchievementBackup::RecordUnlock(appId, steamId64, internalKey, finalTime);
    achieve::InvalidateCachedState(appId, accountId);

    const std::uint32_t bucket = internalKey / 256u;
    const std::uint32_t bit = internalKey % 256u;
    AC_LOG_INFO(kModule,
                "*** CRACK ACHIEVEMENT COMMITTED *** app=%u api='%s' key=%u (bucket=%u bit=%u) time=%u source=%s",
                appId, apiName.c_str(), internalKey, bucket, bit, finalTime, source.c_str());

    if (achieve::crack::ShouldEmitToastForSource(source)) {
        hooks::EmitAchievementStoredToUi(appId, apiName);
    }
}

void CommitStatOnWorker(std::uint32_t appId, const std::string& statName, float value, bool isFloat,
                        const std::string& source) {
    auto& st = g_state.achievements.crack;

    std::uint32_t accountId = 0;
    std::uint64_t steamId64 = 0;
    if (!ResolveAccount(accountId, steamId64)) {
        std::lock_guard<std::mutex> lock(st.mutex);
        st.pending.BufferStat(appId, statName, value, isFloat, source.c_str());
        return;
    }

    achieve::StatsSchema schema;
    if (!LoadSchemaForApp(appId, schema)) {
        {
            std::lock_guard<std::mutex> lock(st.mutex);
            st.pending.BufferStat(appId, statName, value, isFloat, source.c_str());
        }
        TriggerSchemaPrefetchIfNeeded(appId);
        return;
    }

    const auto it = schema.statIdByName.find(statName);
    if (it == schema.statIdByName.end()) {
        AC_LOG_DEBUG(kModule, "App %u: stat '%s' not found in schema (source=%s).", appId, statName.c_str(),
                     source.c_str());
        return;
    }

    const std::uint32_t statId = it->second;
    bool changed = false;
    {
        std::lock_guard<std::mutex> ioLock(st.commitMutex);
        const std::string livePath = UserStatsPath(accountId, appId);
        if (livePath.empty())
            return;

        achieve::UserState merged;
        std::vector<std::uint8_t> liveBytes;
        if (ReadBytes(livePath, liveBytes))
            achieve::ParseUserState(liveBytes.data(), liveBytes.size(), merged);

        const auto cur = merged.values.find(statId);
        if (cur == merged.values.end() || cur->second != value) {
            merged.values[statId] = value;
            if (isFloat)
                merged.floatStats.insert(statId);
            else
                merged.floatStats.erase(statId);
            const std::vector<std::uint8_t> encoded = achieve::SerializeUserState(merged);
            winfile::CreateDir(StatsDir());
            changed = WriteBytesAtomically(livePath, encoded);
        }
    }

    if (changed) {
        st.ingestedStats.fetch_add(1, std::memory_order_relaxed);
        achieve::InvalidateCachedState(appId, accountId);
        AC_LOG_DEBUG(kModule, "App %u: stat '%s' (id=%u) updated to %.2f (source=%s).", appId, statName.c_str(), statId,
                     static_cast<double>(value), source.c_str());
    }
}

void HandleBridgeLine(std::string_view line) {
    achieve::crack::BridgeMessage msg;
    if (!achieve::crack::ParseBridgeMessage(line, msg)) {
        AC_LOG_DEBUG(kModule, "Bridge: ignored malformed message (%zu bytes).", line.size());
        return;
    }
    g_state.achievements.crack.pipeEvents.fetch_add(1, std::memory_order_relaxed);
    switch (msg.kind) {
    case achieve::crack::BridgeMsgKind::Achievement:
        IngestUnlock(msg.appId, std::move(msg.name), msg.unlockTime, "level1_hook");
        break;
    case achieve::crack::BridgeMsgKind::StatInt:
        IngestStat(msg.appId, std::move(msg.name), static_cast<float>(msg.intValue), false, "level1_hook");
        break;
    case achieve::crack::BridgeMsgKind::StatFloat:
        IngestStat(msg.appId, std::move(msg.name), msg.floatValue, true, "level1_hook");
        break;
    case achieve::crack::BridgeMsgKind::Store:
        AC_LOG_DEBUG(kModule, "Bridge: StoreStats signal received for app=%u.", msg.appId);
        break;
    case achieve::crack::BridgeMsgKind::Invalid:
        break;
    }
}

void BridgeServerLoop(std::atomic<bool>& stop, HANDLE stopEvent) {
    AC_LOG_INFO(kModule, "Bridge pipe server started on \\\\.\\pipe\\AetherAchievementBridge.");

    while (!stop.load(std::memory_order_acquire)) {
        HANDLE pipe = CreateNamedPipeW(payloadcfg::kAchievementPipeName, PIPE_ACCESS_INBOUND | FILE_FLAG_OVERLAPPED,
                                       PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT, PIPE_UNLIMITED_INSTANCES, 0,
                                       4096, 0, nullptr);
        if (pipe == INVALID_HANDLE_VALUE) {
            AC_LOG_WARN(kModule, "Bridge: CreateNamedPipeW failed (err=%lu).", GetLastError());
            WaitForSingleObject(stopEvent, 1000);
            continue;
        }

        OVERLAPPED ov{};
        ov.hEvent = CreateEventW(nullptr, TRUE, FALSE, nullptr);
        if (!ov.hEvent) {
            CloseHandle(pipe);
            break;
        }

        bool connected = false;
        if (ConnectNamedPipe(pipe, &ov)) {
            connected = true;
        } else {
            const DWORD err = GetLastError();
            if (err == ERROR_PIPE_CONNECTED) {
                connected = true;
            } else if (err == ERROR_IO_PENDING) {
                HANDLE waits[2] = {stopEvent, ov.hEvent};
                const DWORD w = WaitForMultipleObjects(2, waits, FALSE, INFINITE);
                if (w == WAIT_OBJECT_0 + 1) {
                    DWORD dummy = 0;
                    connected = GetOverlappedResult(pipe, &ov, &dummy, FALSE) != FALSE;
                } else {
                    CancelIoEx(pipe, &ov);
                }
            }
        }

        if (connected && !stop.load(std::memory_order_acquire)) {
            std::string pendingBuf;
            char chunk[1024];
            while (!stop.load(std::memory_order_acquire)) {
                ResetEvent(ov.hEvent);
                DWORD bytesRead = 0;
                BOOL ok = ReadFile(pipe, chunk, sizeof(chunk), &bytesRead, &ov);
                if (!ok) {
                    const DWORD err = GetLastError();
                    if (err == ERROR_IO_PENDING) {
                        HANDLE waits[2] = {stopEvent, ov.hEvent};
                        const DWORD w = WaitForMultipleObjects(2, waits, FALSE, 2000);
                        if (w == WAIT_OBJECT_0 + 1) {
                            ok = GetOverlappedResult(pipe, &ov, &bytesRead, FALSE);
                        } else {
                            CancelIoEx(pipe, &ov);
                            break;
                        }
                    }
                }
                if (!ok || bytesRead == 0)
                    break;
                pendingBuf.append(chunk, bytesRead);
                std::size_t nl = std::string::npos;
                while ((nl = pendingBuf.find('\n')) != std::string::npos) {
                    HandleBridgeLine(std::string_view(pendingBuf.data(), nl));
                    pendingBuf.erase(0, nl + 1);
                }
                if (pendingBuf.size() > achieve::crack::kMaxBridgeLineLen * 2u) {
                    pendingBuf.clear();
                    break;
                }
            }
            if (!pendingBuf.empty())
                HandleBridgeLine(pendingBuf);
            DisconnectNamedPipe(pipe);
        }

        CloseHandle(ov.hEvent);
        CloseHandle(pipe);
    }

    AC_LOG_INFO(kModule, "Bridge pipe server stopped.");
}

} // namespace

void StartBridgeServer() {
    HANDLE stopEvt = nullptr;
    {
        std::lock_guard<std::mutex> lock(s_pipeStopMutex);
        if (s_pipeStopEvent != nullptr)
            return;
        s_pipeStopEvent = CreateEventW(nullptr, TRUE, FALSE, nullptr);
        stopEvt = s_pipeStopEvent;
    }
    if (!stopEvt)
        return;
    if (!workers::StartWorker("crack_ach_bridge",
                              [stopEvt](std::atomic<bool>& stop) { BridgeServerLoop(stop, stopEvt); })) {
        AC_LOG_WARN(kModule, "Bridge pipe server could not start (worker registry stopped).");
    }
}

void Shutdown() {
    std::lock_guard<std::mutex> lock(s_pipeStopMutex);
    if (s_pipeStopEvent) {
        SetEvent(s_pipeStopEvent);
    }
}

void IngestUnlock(std::uint32_t appId, std::string apiName, std::uint32_t unlockTime, const char* source) {
    if (appId == 0u || apiName.empty())
        return;
    std::string src = source ? source : "unknown";
    workers::Submit([appId, name = std::move(apiName), unlockTime, src = std::move(src)] {
        CommitUnlockOnWorker(appId, name, unlockTime, src);
    });
}

void IngestStat(std::uint32_t appId, std::string statName, float value, bool isFloat, const char* source) {
    if (appId == 0u || statName.empty())
        return;
    std::string src = source ? source : "unknown";
    workers::Submit([appId, name = std::move(statName), value, isFloat, src = std::move(src)] {
        CommitStatOnWorker(appId, name, value, isFloat, src);
    });
}

void OnSchemaReady(std::uint32_t appId) {
    if (appId == 0u)
        return;
    achieve::crack::DrainedPending drained;
    {
        std::lock_guard<std::mutex> lock(g_state.achievements.crack.mutex);
        drained = g_state.achievements.crack.pending.TakeForApp(appId);
    }
    if (drained.unlocks.empty() && drained.stats.empty())
        return;
    AC_LOG_INFO(kModule, "App %u: schema ready — flushing %zu buffered unlock(s) and %zu stat(s).", appId,
                drained.unlocks.size(), drained.stats.size());
    for (auto& u : drained.unlocks) {
        IngestUnlock(appId, std::move(u.apiName), u.unlockTime, u.source.c_str());
    }
    for (auto& s : drained.stats) {
        IngestStat(appId, std::move(s.statName), s.value, s.isFloat, s.source.c_str());
    }
}

} // namespace ac::hooks::CrackAchievementIngest
