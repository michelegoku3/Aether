#pragma once

#include <cstddef>
#include <cstdint>
#include <string>
#include <vector>

#include "core/SteamTypes.h"
#include "core/UninstallCleanupPolicy.h"

// ---------------------------------------------------------------------------
// Automatic post-uninstall leftover game folder cleanup.
//
// Steam removes appmanifest_<id>.acf and its own tracked files on uninstall,
// leaving behind external files (OFME, UCOnline2, Steamless backups, cracks).
// This module caches (appId -> steamapps/installdir) while games are installed
// and, after DirWatch observes an ACF removal, verifies safety invariants on a
// worker thread (debounce against atomic ACF rewrites, canonical containment
// under steamapps/common, no other active ACF sharing the folder) before
// removing the leftover directory.
// ---------------------------------------------------------------------------
namespace ac::hooks::UninstallCleanup {

struct CleanupSummary {
    std::size_t removedDirs = 0;
    std::size_t removedFiles = 0;
    std::uint64_t removedBytes = 0;
    std::size_t skipped = 0;
    std::size_t errors = 0;
};

// Scans all Steam libraries (primary + libraryfolders.vdf) and refreshes the
// cached appId -> installdir map. Safe to call at startup and on manifest writes.
void IndexInstalledAcfs();

// Schedules debounced leftover-folder verification and removal for `appId` on
// the worker pool. Never performs blocking I/O on DirWatch's thread.
void OnAppManifestRemoved(steam::AppId appId);

// Synchronous test seam: runs the exact verification + deletion pass against
// caller-supplied library paths and candidate locations without debounce sleep.
CleanupSummary CleanupAppNowForTest(steam::AppId appId, const std::vector<std::string>& steamAppsDirs,
                                    const std::vector<ac::cleanup::policy::InstalledLocation>& candidates);

} // namespace ac::hooks::UninstallCleanup
