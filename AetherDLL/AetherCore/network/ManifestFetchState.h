#pragma once

#include <chrono>
#include <condition_variable>
#include <cstddef>
#include <cstdint>
#include <deque>
#include <filesystem>
#include <mutex>
#include <string>
#include <unordered_map>

namespace ac::manifestfetch {

struct LookupKey {
    std::uint64_t gid = 0;
    std::uint32_t appId = 0;
    std::uint32_t depotId = 0;

    bool operator==(const LookupKey&) const = default;
};

struct LookupKeyHash {
    std::size_t operator()(const LookupKey& key) const noexcept {
        return static_cast<std::size_t>(key.gid) ^ (static_cast<std::size_t>(key.gid >> 32) << 1) ^
               (static_cast<std::size_t>(key.appId) << 2) ^ (static_cast<std::size_t>(key.depotId) << 3);
    }
};

struct LocalManifestCacheEntry {
    std::filesystem::path path; // valid for positive entries only
    bool positive = false;
    std::chrono::steady_clock::time_point expires{};
};

struct MirrorCircuitState {
    enum class Phase { Closed, Open };

    Phase phase = Phase::Closed;
    int consecutiveFailures = 0;
    std::chrono::steady_clock::time_point cooldownUntil{};
};

enum class ProactivePhase {
    Idle,
    Queued,
    InFlight,
    Backoff,
    Exhausted,
};

struct ProactiveState {
    ProactivePhase phase = ProactivePhase::Idle;
    int attempts = 0;
    std::chrono::steady_clock::time_point nextEligible{};
};

struct ManifestFetchState {
    mutable std::mutex localManifestMutex;
    std::unordered_map<std::string, LocalManifestCacheEntry> localManifestCache;

    mutable std::mutex mirrorMutex;
    MirrorCircuitState mirrorCircuit;

    mutable std::mutex proactiveMutex;
    std::condition_variable proactiveCv;
    std::condition_variable proactiveDoneCv;
    std::deque<LookupKey> proactiveQueue;
    std::unordered_map<LookupKey, ProactiveState, LookupKeyHash> proactiveStates;
    bool proactiveWorkerStarted = false;
};

} // namespace ac::manifestfetch
