#pragma once

#include <chrono>
#include <condition_variable>
#include <cstddef>
#include <cstdint>
#include <deque>
#include <mutex>
#include <unordered_map>
#include <unordered_set>
#include <utility>
#include <vector>

#include "core/SteamTypes.h"
#include "core/Workers.h"

namespace ac::hooks::AchievementBackup {

enum class JobType {
    Unlock,      // refresh the JSON snapshot + copy the .bins (forced)
    BinCopy,     // copy only the .bins (e.g. session's first 818/151/5466)
    StatsUpdate, // refresh the JSON snapshot's stats section
    StartupScan, // initial snapshot of every .bin + playtime (once/process)
};

using SteadyClock = std::chrono::steady_clock;

struct BackupJob {
    JobType type = JobType::Unlock;
    steam::AppId appId = 0;
    std::uint32_t accountId = 0;
    std::uint64_t steamId64 = 0;
    std::uint32_t achievementId = 0;
    std::uint32_t unlockTime = 0;
    std::vector<std::pair<std::uint32_t, std::uint32_t>> stats;
    bool force = false;              // skip the copy rate-limit
    SteadyClock::time_point runAt{}; // epoch = run immediately
};

struct BackupState {
    mutable std::mutex workerMutex;
    std::condition_variable workerCv;
    std::deque<BackupJob> jobs;
    bool stopping = false;
    std::size_t failedJobs = 0;       // worker-owned; read only after completion
    workers::WorkerCompletion worker; // registry owns the thread; flush waits on completion

    // Worker-exclusive ownership (no lock needed).
    std::unordered_map<steam::AppId, std::unordered_set<std::uint32_t>> touched;

    // TouchSession per-process dedup: a single BinCopy per app per Steam session.
    mutable std::mutex touchMutex;
    std::unordered_set<steam::AppId> sessionTouched;
};

} // namespace ac::hooks::AchievementBackup
