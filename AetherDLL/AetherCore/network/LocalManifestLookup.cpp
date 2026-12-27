#include "pch.h"
#include "network/LocalManifestLookup.h"

#include <chrono>
#include <mutex>

#include "core/AetherCoreState.h"
#include "core/Logger.h"
#include "hooks/wire/BackupIo.h"
#include "network/DepotCachePublisher.h"
#include "network/ManifestFetchState.h"
#include "network/ManifestIndex.h"
#include "utils/WinFile.h"

namespace ac::manifestfetch::detail {
namespace {

constexpr const char* kModule = "ManifestFetch";

// ---------------------------------------------------------------------------
// Lookup memo for the local-first policy below (BuildDepotDependency hot
// path: ~1000+ events per session):
//   * POSITIVE entry: known path, re-verified with a stat on every hit;
//   * NEGATIVE entry with TTL: recent misses skip the backup consult.
// The backup TREE index lives in ManifestIndex, publication in
// DepotCachePublisher; this TU keeps only policy, and all mutable state lives
// in g_state.manifestFetch.
// ---------------------------------------------------------------------------
constexpr auto kNegativeTtl = std::chrono::seconds(30);

} // namespace

// A manifest already present on disk is authoritative: Steam's depotcache (or
// the per-game AetherData backup published into depotcache) satisfies the
// dependency without any request-code round-trip, so this local-first lookup
// is the primary acquisition path.
std::optional<std::filesystem::path> FindLocalManifest(std::uint64_t gid, std::uint32_t depotId) {
    namespace fs = std::filesystem;
    const std::string filename = std::to_string(depotId) + "_" + std::to_string(gid) + ".manifest";
    const fs::path steamRoot = winfile::ToPath(g_state.steamInstallPath);
    fs::path primaryCandidate = steamRoot / "depotcache" / filename;
    if (publisher::IsUsableManifestFile(primaryCandidate))
        return primaryCandidate;

    // Third-party tools sometimes leave manifests in Steam\config\depotcache.
    // Publish any valid manifest into Steam\depotcache before claiming a local
    // hit so Steam's downloader can actually read it without an HTTP round-trip.
    const fs::path secondaryCandidate = steamRoot / "config" / "depotcache" / filename;
    if (publisher::IsUsableManifestFile(secondaryCandidate)) {
        if (const auto published = publisher::Publish(secondaryCandidate, steamRoot, filename)) {
            AC_LOG_INFO(kModule, "Published manifest %s from config\\depotcache into depotcache.", filename.c_str());
            return published;
        }
    }

    // Memo: positive hit (re-verified), negative hit inside the TTL = skip.
    auto& mf = g_state.manifestFetch;
    const auto now = std::chrono::steady_clock::now();
    {
        std::lock_guard<std::mutex> lock(mf.localManifestMutex);
        auto it = mf.localManifestCache.find(filename);
        if (it != mf.localManifestCache.end()) {
            if (it->second.positive) {
                if (publisher::IsUsableManifestFile(it->second.path))
                    return it->second.path;
                mf.localManifestCache.erase(it); // file gone: recompute
            } else if (now < it->second.expires) {
                return std::nullopt; // recent miss: skip the backup consult
            } else {
                mf.localManifestCache.erase(it);
            }
        }
    }

    // The targeted ACF-removal restore may be racing with this request, or the
    // DLL may be running before its restore worker has copied the file back.
    // Consult the per-game AetherData backup (inverted index: one full walk
    // per session, then O(1) per lookup) and publish that exact file into
    // Steam/depotcache before claiming a hit.
    const std::string deskData = backup::io::CachedDeskDataDir();
    if (!deskData.empty()) {
        if (const auto candidate = index::FindInBackup(winfile::ToPath(deskData) / "backup", filename)) {
            if (const auto published = publisher::Publish(*candidate, steamRoot, filename)) {
                std::lock_guard<std::mutex> lock(mf.localManifestMutex);
                mf.localManifestCache[filename] = LocalManifestCacheEntry{*published, true, {}};
                AC_LOG_DEBUG(kModule, "Local manifest index: cached positive entry for %s.", filename.c_str());
                return published;
            }
        }
    }
    {
        std::lock_guard<std::mutex> lock(mf.localManifestMutex);
        mf.localManifestCache[filename] = LocalManifestCacheEntry{{}, false, now + kNegativeTtl};
    }
    AC_LOG_DEBUG(kModule, "Local manifest index: %s not on disk; skipping backup lookup for %lld s.", filename.c_str(),
                 static_cast<long long>(kNegativeTtl.count()));
    return std::nullopt;
}

void InvalidateLocalManifestCache(const std::string& filename) {
    std::lock_guard<std::mutex> lock(g_state.manifestFetch.localManifestMutex);
    g_state.manifestFetch.localManifestCache.erase(filename);
}

void ClearLocalManifestCache() {
    std::lock_guard<std::mutex> lock(g_state.manifestFetch.localManifestMutex);
    g_state.manifestFetch.localManifestCache.clear();
}

} // namespace ac::manifestfetch::detail
