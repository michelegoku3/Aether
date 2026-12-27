#pragma once

#include <string>

#include "core/Logger.h"
#include "utils/WinFile.h"

namespace ac::statefile {

inline bool AcquireLock(winfile::ScopedFileLock& lock, const std::string& statePath, int timeoutSec, int staleAfterSec,
                        int retryMs, const char* logModule, const char* label) {
    const std::string lockPath = winfile::LockPathFor(statePath);
    bool brokeStale = false;
    DWORD err = 0;
    const auto status = lock.Acquire(lockPath, timeoutSec, staleAfterSec, retryMs, &brokeStale, &err);
    if (brokeStale)
        AC_LOG_WARN(logModule, "Broke stale %s lock %s.", label, lockPath.c_str());
    if (status == winfile::LockAcquireStatus::Acquired)
        return true;
    if (status == winfile::LockAcquireStatus::TimedOut) {
        AC_LOG_ERROR(logModule, "%s lock stayed busy for %d s: %s.", label, timeoutSec, lockPath.c_str());
    } else {
        AC_LOG_ERROR(logModule, "%s lock create failed (error=%lu).", label, err);
    }
    return false;
}

inline void PreserveCorruptCopy(const std::string& path, const char* logModule, const char* label) {
    std::string backup;
    if (winfile::PreserveCorruptCopy(path, &backup))
        AC_LOG_WARN(logModule, "Preserved corrupt %s as %s.", label, backup.c_str());
}

} // namespace ac::statefile
