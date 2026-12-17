#include "pch.h"
#include "network/HubcapQuota.h"

#include <atomic>
#include <chrono>
#include <cstdio>
#include <cstring>
#include <ctime>
#include <filesystem>
#include <fstream>
#include <optional>
#include <string>
#include <thread>

#include "core/Constants.h"
#include "core/Logger.h"
#include "hooks/wire/BackupIo.h"
#include "utils/JsonStringField.h"
#include "utils/WinFile.h"

namespace ac::hubcapquota {
namespace {

constexpr const char* kModule = "HubcapQuota";
// Shared values live in core/Constants.h (contract twins in
// docs/shared_contracts.md §4); aliases keep call sites short.
constexpr std::uint64_t kMaxGamePerDay = constants::kHubcapMaxGamePerDay;
constexpr int kLockStaleAfterSec = constants::kHubcapLockStaleAfterSec;
constexpr int kLockTimeoutSec = constants::kHubcapLockTimeoutSec;
constexpr int kLockRetryMs = constants::kHubcapLockRetryMs;

std::string QuotaPath() {
    const std::string dataDir = backup::io::CachedDeskDataDir();
    if (dataDir.empty())
        return std::string();
    return (std::filesystem::path(dataDir) / "state" / "hubcap_generation_quota.json").string();
}

// Fixed UTC-5 calendar day ("YYYY-MM-DD") — the same contract as AetherDesk's
// est_day_from_unix: the provider resets the budget at midnight EST, never at
// the host's local midnight, so DST must never shift the boundary.
std::string CurrentEstDay() {
    const std::int64_t now = static_cast<std::int64_t>(std::time(nullptr));
    const std::int64_t days = (now - 5LL * 3600) / 86'400;
    // Howard Hinnant's civil_from_days, with a Unix epoch offset (twin of the
    // Rust helper — keep the two in sync).
    const std::int64_t z = days + 719'468;
    const std::int64_t era = (z >= 0 ? z : z - 146'096) / 146'097;
    const std::int64_t doe = z - era * 146'097;
    const std::int64_t yoe = (doe - doe / 1'460 + doe / 36'524 - doe / 146'096) / 365;
    const std::int64_t y = yoe + era * 400;
    const std::int64_t doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    const std::int64_t mp = (5 * doy + 2) / 153;
    const std::int64_t d = doy - (153 * mp + 2) / 5 + 1;
    const std::int64_t m = mp + (mp < 10 ? 3 : -9);
    const std::int64_t year = y + (m <= 2 ? 1 : 0);
    char day[16] = {};
    // Fixed-width date (10 chars into 16): truncation cannot occur.
    (void)std::snprintf(day, sizeof(day), "%04lld-%02lld-%02lld", static_cast<long long>(year),
                        static_cast<long long>(m), static_cast<long long>(d));
    return day;
}

struct QuotaState {
    std::string day;
    std::uint64_t gameUsed = 0;
    std::uint64_t workshopUsed = 0;
};

// Reads the shared quota, resetting it when the fixed-EST day rolled over.
//
// Fail-closed by design: a MISSING file is a fresh install (start at zero,
// allowed), but a PRESENT file that cannot be parsed is never silently
// reset to zero — that would restore the full daily budget to whoever
// corrupts one JSON file. Callers refuse the generation and keep a
// timestamped .corrupt copy plus a diagnostic for status.json.
std::optional<QuotaState> ReadQuota(const std::string& path) {
    const std::string today = CurrentEstDay();

    std::error_code ec;
    if (!std::filesystem::exists(winfile::ToPath(path), ec) || ec) {
        QuotaState fresh;
        fresh.day = today;
        return fresh;
    }

    std::ifstream input(winfile::ToPath(path), std::ios::binary);
    if (!input)
        return std::nullopt;

    const std::string body((std::istreambuf_iterator<char>(input)), std::istreambuf_iterator<char>());
    QuotaState state;
    state.day = today;
    bool parsed = false;
    std::string day;
    if (ac::jsonutil::PullStringField(body, "day", day)) {
        state.day = day;
        parsed = true;
    }
    std::uint64_t value = 0;
    if (ac::jsonutil::PullUIntField(body, "game_used", value)) {
        state.gameUsed = value;
        parsed = true;
    }
    if (ac::jsonutil::PullUIntField(body, "workshop_used", value)) {
        state.workshopUsed = value;
        parsed = true;
    }
    if (!parsed)
        return std::nullopt;
    if (state.day != today) {
        state = QuotaState{};
        state.day = today;
    }
    return state;
}

void PreserveCorruptCopy(const std::string& path) {
    std::string backup;
    if (winfile::PreserveCorruptCopy(path, &backup))
        AC_LOG_WARN(kModule, "Preserved unreadable quota file as %s.", backup.c_str());
}

bool WriteQuota(const std::string& path, const QuotaState& state) {
    char body[96] = {};
    const int written = std::snprintf(body, sizeof(body), "{\"day\":\"%s\",\"game_used\":%llu,\"workshop_used\":%llu}",
                                      state.day.c_str(), static_cast<unsigned long long>(state.gameUsed),
                                      static_cast<unsigned long long>(state.workshopUsed));
    if (written <= 0 || written >= static_cast<int>(sizeof(body)))
        return false;
    return winfile::WriteTextAtomically(path, std::string(body, static_cast<std::size_t>(written)),
                                        /*createParents=*/true);
}

bool AcquireQuotaLock(winfile::ScopedFileLock& lock, const std::string& quotaPath) {
    const std::string lockPath = winfile::LockPathFor(quotaPath);
    bool brokeStale = false;
    DWORD err = 0;
    const auto status = lock.Acquire(lockPath, kLockTimeoutSec, kLockStaleAfterSec, kLockRetryMs, &brokeStale, &err);
    if (brokeStale)
        AC_LOG_WARN(kModule, "Broke stale Hubcap quota lock %s.", lockPath.c_str());
    if (status == winfile::LockAcquireStatus::Acquired)
        return true;
    if (status == winfile::LockAcquireStatus::TimedOut) {
        AC_LOG_ERROR(kModule, "Hubcap quota lock stayed busy for %d s: %s.", kLockTimeoutSec, lockPath.c_str());
    } else {
        AC_LOG_ERROR(kModule, "Quota lock create failed (error=%lu).", err);
    }
    return false;
}

} // namespace

bool TryReserveGameGeneration(std::string* outReservedDay) {
    if (outReservedDay)
        outReservedDay->clear();
    const std::string quotaPath = QuotaPath();
    if (quotaPath.empty()) {
        // No AetherData: nothing to account against locally. Generation is
        // still gated by the provider key and by the server's own limits.
        AC_LOG_DEBUG(kModule, "Shared quota unavailable (AetherData not configured).");
        return true;
    }

    winfile::ScopedFileLock lock;
    if (!AcquireQuotaLock(lock, quotaPath))
        return false;

    auto quotaOpt = ReadQuota(quotaPath);
    if (!quotaOpt) {
        // Present but unreadable: fail closed (never reset the budget) and
        // keep evidence. Delete or repair the file to resume generating.
        AC_LOG_WARN(kModule, "Shared quota file unreadable, refusing generation (see %s.corrupt-*).",
                    quotaPath.c_str());
        PreserveCorruptCopy(quotaPath);
        diag::Record("quota_corrupt", quotaPath);
        return false;
    }
    QuotaState quota = *quotaOpt;
    if (quota.gameUsed >= kMaxGamePerDay) {
        AC_LOG_WARN(kModule, "Shared game-manifest budget exhausted (%llu/%llu; resets at midnight EST).",
                    static_cast<unsigned long long>(quota.gameUsed), static_cast<unsigned long long>(kMaxGamePerDay));
        return false;
    }
    quota.gameUsed += 1;
    if (!WriteQuota(quotaPath, quota)) {
        AC_LOG_WARN(kModule, "Could not persist the shared quota; blocking generation.");
        return false;
    }
    if (outReservedDay)
        *outReservedDay = quota.day;
    AC_LOG_INFO(kModule, "sm=hubcap_quota event=reserved day=%s used=%llu/%llu",
                quota.day.c_str(), static_cast<unsigned long long>(quota.gameUsed),
                static_cast<unsigned long long>(kMaxGamePerDay));
    return true;
}

void ReleaseGameGeneration(const std::string& reservedDay) {
    const std::string quotaPath = QuotaPath();
    if (quotaPath.empty())
        return;

    winfile::ScopedFileLock lock;
    if (!AcquireQuotaLock(lock, quotaPath))
        return; // already logged

    auto quotaOpt = ReadQuota(quotaPath);
    if (!quotaOpt) {
        AC_LOG_WARN(kModule, "Shared quota file unreadable, skipping release (see %s.corrupt-*).", quotaPath.c_str());
        PreserveCorruptCopy(quotaPath);
        diag::Record("quota_corrupt", quotaPath);
        return;
    }
    QuotaState quota = *quotaOpt;
    if (!reservedDay.empty() && quota.day != reservedDay) {
        AC_LOG_INFO(kModule, "sm=hubcap_quota event=release_skipped_rollover reserved_day=%s current_day=%s",
                    reservedDay.c_str(), quota.day.c_str());
        return;
    }
    if (quota.gameUsed > 0)
        quota.gameUsed -= 1;
    if (!WriteQuota(quotaPath, quota)) {
        AC_LOG_WARN(kModule, "Could not persist the shared quota release.");
    } else {
        AC_LOG_INFO(kModule, "sm=hubcap_quota event=released day=%s used=%llu",
                    quota.day.c_str(), static_cast<unsigned long long>(quota.gameUsed));
    }
}

} // namespace ac::hubcapquota
