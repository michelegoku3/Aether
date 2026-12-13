#pragma once

#include <array>
#include <atomic>
#include <cstddef>
#include <cstdint>
#include <mutex>
#include <string>

#include "core/Constants.h"
#include "core/SteamTypes.h"
#include "hooks/aetheronline/SpawnEnvPatch.h"

// ---------------------------------------------------------------------------
// HookTelemetry — lock-free per-hook runtime counters (calls, effective,
// anomalies) and pure ABI sanity validators.
//
// Hook installation alone only proves a byte pattern matched an address; it
// cannot detect an outdated hook signature or shifted struct offset (which
// fails silently). Tracking calls vs effective hits and validating expected
// ABI invariants on the first hit exposes silent drift immediately in both
// main.log (WARN) and status.json (hooks_runtime + abi_anomaly_count).
// ---------------------------------------------------------------------------
namespace ac::telemetry {

enum class HookId : std::size_t {
    SpawnProcess = 0,
    BuildSpawnEnvBlock,
    GetAppIDForCurrentPipe,
    SendCallbackToPipe,
    CheckAppOwnership,
    IPCProcessMessage,
    Count
};

inline constexpr std::size_t kHookCount = static_cast<std::size_t>(HookId::Count);

inline const char* HookName(HookId id) {
    switch (id) {
    case HookId::SpawnProcess:
        return "SpawnProcess";
    case HookId::BuildSpawnEnvBlock:
        return "BuildSpawnEnvBlock";
    case HookId::GetAppIDForCurrentPipe:
        return "GetAppIDForCurrentPipe";
    case HookId::SendCallbackToPipe:
        return "SendCallbackToPipe";
    case HookId::CheckAppOwnership:
        return "CheckAppOwnership";
    case HookId::IPCProcessMessage:
        return "IPCProcessMessage";
    case HookId::Count:
        break;
    }
    return "unknown";
}

struct HookCounters {
    std::atomic<std::uint64_t> calls{0};
    std::atomic<std::uint64_t> effective{0};
    std::atomic<std::uint64_t> anomalies{0};
};

struct HookEntrySnapshot {
    const char* name = "";
    std::uint64_t calls = 0;
    std::uint64_t effective = 0;
    std::uint64_t anomalies = 0;
};

struct SnapshotData {
    std::array<HookEntrySnapshot, kHookCount> hooks{};
    std::uint64_t totalAnomalies = 0;
    std::string lastAnomaly;
};

struct State {
    std::array<HookCounters, kHookCount> hooks{};
    std::atomic<std::uint64_t> totalAnomalies{0};
    mutable std::mutex anomalyMutex;
    std::string lastAnomaly;

    void RecordCall(HookId id) {
        const auto idx = static_cast<std::size_t>(id);
        if (idx < kHookCount)
            hooks[idx].calls.fetch_add(1, std::memory_order_relaxed);
    }

    void RecordEffective(HookId id) {
        const auto idx = static_cast<std::size_t>(id);
        if (idx < kHookCount)
            hooks[idx].effective.fetch_add(1, std::memory_order_relaxed);
    }

    void RecordAnomaly(HookId id, const std::string& detail) {
        const auto idx = static_cast<std::size_t>(id);
        if (idx < kHookCount)
            hooks[idx].anomalies.fetch_add(1, std::memory_order_relaxed);
        totalAnomalies.fetch_add(1, std::memory_order_relaxed);
        std::lock_guard<std::mutex> lock(anomalyMutex);
        lastAnomaly = std::string(HookName(id)) + ": " + detail;
    }

    SnapshotData Snapshot() const {
        SnapshotData out;
        for (std::size_t i = 0; i < kHookCount; ++i) {
            out.hooks[i].name = HookName(static_cast<HookId>(i));
            out.hooks[i].calls = hooks[i].calls.load(std::memory_order_relaxed);
            out.hooks[i].effective = hooks[i].effective.load(std::memory_order_relaxed);
            out.hooks[i].anomalies = hooks[i].anomalies.load(std::memory_order_relaxed);
        }
        out.totalAnomalies = totalAnomalies.load(std::memory_order_relaxed);
        std::lock_guard<std::mutex> lock(anomalyMutex);
        out.lastAnomaly = lastAnomaly;
        return out;
    }
};

// Pure ABI sanity validators. Return nullptr when arguments match the expected
// layout, or a short machine-readable reason string on ABI/signature drift.

inline const char* ValidateSpawnProcessArgs(const char* exe, const std::uint64_t* gameId) {
    if (!exe || exe[0] == '\0')
        return "empty-exe";
    if (!gameId)
        return "null-gameid";
    if ((*gameId & constants::kGameIdAppIdMask) == 0)
        return "zero-appid";
    return nullptr;
}

inline const char* ValidateBuildSpawnEnvParams(const presence::SpawnEnvParams* params, steam::AppId expectedRealAppId) {
    if (expectedRealAppId == 0 || expectedRealAppId == constants::kSpacewarAppId)
        return nullptr;
    if (!params)
        return "null-params";
    const auto gameApp = static_cast<steam::AppId>(params->gameId & constants::kGameIdAppIdMask);
    if (gameApp != constants::kSpacewarAppId)
        return "unexpected-gameid";
    const auto overlayApp = static_cast<steam::AppId>(params->overlayGameId & constants::kGameIdAppIdMask);
    if (overlayApp != constants::kSpacewarAppId && overlayApp != expectedRealAppId)
        return "unexpected-overlay-gameid";
    return nullptr;
}

inline const char* ValidateAchievementCallbackArgs(int cb, const void* data, int size) {
    if (!constants::achievement_cb::IsAchievementCallback(cb))
        return nullptr;
    if (!data)
        return "null-data";
    if (size < static_cast<int>(sizeof(std::uint64_t)))
        return "short-payload";
    return nullptr;
}

} // namespace ac::telemetry
