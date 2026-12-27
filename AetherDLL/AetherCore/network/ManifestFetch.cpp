#include "pch.h"
#include "core/Workers.h"
#include "network/ManifestFetch.h"
#include "network/ManifestIdentity.h"

#include <algorithm>
#include <atomic>
#include <cctype>
#include <chrono>
#include <condition_variable>
#include <cstddef>
#include <deque>
#include <exception>
#include <filesystem>
#include <fstream>
#include <memory>
#include <mutex>
#include <optional>
#include <string>
#include <string_view>
#include <thread>
#include <unordered_map>
#include <vector>

#include "core/AetherCoreState.h"
#include "core/Logger.h"
#include "hooks/wire/BackupIo.h"
#include "hooks/wire/ManifestRestore.h"
#include "network/DepotCachePublisher.h"
#include "network/HubcapQuota.h"
#include "network/ManifestIndex.h"
#include "network/RuntimeHttp.h"
#include "security/HubcapKeyCheck.h"
#include "security/ProviderCredentials.h"
#include "utils/JsonStringField.h"
#include "utils/WinFile.h"

namespace ac::manifestfetch {
namespace {

constexpr const char* kModule = "ManifestFetch";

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

// ---------------------------------------------------------------------------
// Lookup memo for the local-first policy below (BuildDepotDependency hot
// path: ~1000+ events per session):
//   * POSITIVE entry: known path, re-verified with a stat on every hit;
//   * NEGATIVE entry with TTL: recent misses skip the backup consult.
// The backup TREE index lives in ManifestIndex, publication in
// DepotCachePublisher; this TU keeps only policy + memo. Module-private
// lookup cache, not domain (same standing as the g_proactive* buffers).
// ---------------------------------------------------------------------------
struct LocalManifestCacheEntry {
    std::filesystem::path path; // valid for positive entries only
    bool positive = false;
    std::chrono::steady_clock::time_point expires{};
};
// Private lookup memo, not domain state (allowed service-local lifecycle per
// docs/ARCHITECTURE.md: single-module cache with its own mutex). s_* prefix
// keeps the g_* grep rule reserved for g_state.
std::mutex s_localManifestMutex;
std::unordered_map<std::string, LocalManifestCacheEntry> s_localManifestCache;
constexpr auto kNegativeTtl = std::chrono::seconds(30);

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
    const auto now = std::chrono::steady_clock::now();
    {
        std::lock_guard<std::mutex> lock(s_localManifestMutex);
        auto it = s_localManifestCache.find(filename);
        if (it != s_localManifestCache.end()) {
            if (it->second.positive) {
                if (publisher::IsUsableManifestFile(it->second.path))
                    return it->second.path;
                s_localManifestCache.erase(it); // file gone: recompute
            } else if (now < it->second.expires) {
                return std::nullopt; // recent miss: skip the backup consult
            } else {
                s_localManifestCache.erase(it);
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
                std::lock_guard<std::mutex> lock(s_localManifestMutex);
                s_localManifestCache[filename] = LocalManifestCacheEntry{*published, true, {}};
                AC_LOG_DEBUG(kModule, "Local manifest index: cached positive entry for %s.", filename.c_str());
                return published;
            }
        }
    }
    {
        std::lock_guard<std::mutex> lock(s_localManifestMutex);
        s_localManifestCache[filename] = LocalManifestCacheEntry{{}, false, now + kNegativeTtl};
    }
    AC_LOG_DEBUG(kModule, "Local manifest index: %s not on disk; skipping backup lookup for %lld s.", filename.c_str(),
                 static_cast<long long>(kNegativeTtl.count()));
    return std::nullopt;
}

} // namespace

// NoteLocalManifestAdded needs external linkage (declared in ManifestFetch.h
// for backup writers); the anonymous block reopens right below so everything
// after it stays anonymous-internal.
void NoteLocalManifestAdded(const std::string& filename, const std::filesystem::path& backupLuaDir) {
    index::NoteFileAdded(filename, backupLuaDir);
    std::lock_guard<std::mutex> lock(s_localManifestMutex);
    s_localManifestCache.erase(filename);
}

namespace {

// Mirrors AetherDesk's ensure_generation_available: asks the provider whether
// the authenticated account may generate right now. A definitive "no" fails
// the lookup before any shared budget is spent; a network/parse failure only
// skips the check — the probe runs on the background worker and fails open;
// the server enforces its own limits anyway.
bool HubcapGenerationAllowed(const std::string& apiKey) {
    // Tight budget: the probe precedes the generation on the serialized
    // worker, so a hung connection must not stall the queue.
    constexpr int kUsageProbeTimeoutSec = 2;
    const http::Response response =
        http::GetUncheckedWithHeaders("https://hubcapmanifest.com/api/v1/generate/usage", kUsageProbeTimeoutSec,
                                      {"Authorization: Bearer " + apiKey}, L"AetherCore/HubcapManifest/1.0");
    if (response.networkError || response.status != 200) {
        AC_LOG_DEBUG(kModule, "Generation usage probe unavailable (network=%d HTTP=%d); proceeding.",
                     response.networkError ? 1 : 0, response.status);
        return true;
    }
    bool serviceReady = true;
    if (ac::jsonutil::PullBoolField(response.body, "steam_service_ready", serviceReady) && !serviceReady) {
        AC_LOG_WARN(kModule, "Hubcap reports the Steam generation service is not ready.");
        return false;
    }
    // The payload carries one bucket per kind (single/bundle/workshop); only
    // the "single" bucket applies to depot-manifest lookups.
    const std::size_t bucket = response.body.find("\"single\"");
    if (bucket != std::string::npos) {
        const std::size_t open = response.body.find('{', bucket);
        const std::size_t close = response.body.find('}', bucket);
        if (open != std::string::npos && close != std::string::npos && close > open) {
            const std::string_view single(response.body.data() + open, close - open);
            std::uint64_t remaining = 0;
            if (ac::jsonutil::PullUIntField(single, "remaining", remaining) && remaining == 0) {
                AC_LOG_WARN(kModule, "Hubcap single-manifest generation quota is exhausted.");
                return false;
            }
        }
    }
    return true;
}

constexpr const char* kLuaToolsPublicMirrorBaseUrl = "https://manifest.luastools.xyz/m/";
constexpr std::wstring_view kLuaToolsPublicMirrorUserAgent = L"OpenSteamTool/1.0";
constexpr int kLuaToolsPublicMirrorTimeoutSec = 5;
constexpr int kMirrorTransientFailureThreshold = 3;
constexpr auto kMirrorTransientCooldown = std::chrono::seconds(60);
constexpr auto kMirrorBlockedCooldown = std::chrono::seconds(120);

struct MirrorCircuit {
    enum class Phase { Closed, Open };

    Phase phase = Phase::Closed;
    int consecutiveFailures = 0;
    std::chrono::steady_clock::time_point cooldownUntil{};

    bool IsOpen(std::chrono::steady_clock::time_point now, std::int64_t* remainingSecOut = nullptr) {
        if (phase == Phase::Open) {
            if (now < cooldownUntil) {
                if (remainingSecOut) {
                    *remainingSecOut = std::chrono::duration_cast<std::chrono::seconds>(cooldownUntil - now).count();
                }
                return true;
            }
            phase = Phase::Closed;
            cooldownUntil = {};
            AC_LOG_INFO(kModule, "sm=luatools_mirror event=closed from=open to=closed");
        }
        return false;
    }

    void RecordSuccess() { consecutiveFailures = 0; }

    bool RecordTransientFailure(std::chrono::steady_clock::time_point now) {
        consecutiveFailures += 1;
        if (consecutiveFailures >= kMirrorTransientFailureThreshold) {
            phase = Phase::Open;
            cooldownUntil = now + kMirrorTransientCooldown;
            consecutiveFailures = 0;
            AC_LOG_WARN(kModule, "sm=luatools_mirror event=opened from=closed to=open reason=transient cooldown_s=60");
            return true;
        }
        return false;
    }

    void RecordBlocked(std::chrono::steady_clock::time_point now) {
        const char* prev = (phase == Phase::Open) ? "open" : "closed";
        phase = Phase::Open;
        cooldownUntil = now + kMirrorBlockedCooldown;
        consecutiveFailures = 0;
        AC_LOG_WARN(kModule, "sm=luatools_mirror event=opened from=%s to=open reason=blocked cooldown_s=120", prev);
    }

    void Reset() {
        phase = Phase::Closed;
        consecutiveFailures = 0;
        cooldownUntil = {};
    }
};

std::mutex s_mirrorMutex;
MirrorCircuit s_mirrorCircuit;

http::Response DefaultFetchFromLuaToolsPublicMirror(std::uint32_t depotId, std::uint64_t gid) {
    const std::string url =
        std::string(kLuaToolsPublicMirrorBaseUrl) + std::to_string(depotId) + "/" + std::to_string(gid);
    return http::GetUncheckedWithHeaders(url, kLuaToolsPublicMirrorTimeoutSec, {}, kLuaToolsPublicMirrorUserAgent);
}

std::atomic<PublicMirrorFetchFn> s_publicMirrorFetcher{&DefaultFetchFromLuaToolsPublicMirror};

bool ValidateAndInstallManifestBytes(std::string_view body, std::uint64_t gid, std::uint32_t depotId,
                                     const char* sourceLabel) {
    if (body.empty())
        return false;
    if (!manifestidentity::ManifestIdentityMatches(body, depotId, gid)) {
        AC_LOG_WARN(kModule, "Manifest identity mismatch from %s for depot=%u gid=%llu.", sourceLabel, depotId,
                    static_cast<unsigned long long>(gid));
        return false;
    }

    // Native paths throughout (UTF-8 in, *W at the boundary); the commit reuses
    // the shared atomic replace helper with a process-unique staging name
    // (never a fixed ".aether-tmp").
    namespace fs = std::filesystem;
    const std::string filename = std::to_string(depotId) + "_" + std::to_string(gid) + ".manifest";
    const fs::path destination = winfile::ToPath(g_state.steamInstallPath) / "depotcache" / filename;
    const std::string temporary = backup::io::UniqueStagingPath(destination.string());
    std::error_code dirEc;
    if (!fs::create_directories(destination.parent_path(), dirEc) && dirEc) {
        AC_LOG_WARN(kModule, "Could not create Steam depotcache for %s manifest.", sourceLabel);
        return false;
    }
    std::ofstream output(winfile::ToPath(temporary), std::ios::binary | std::ios::trunc);
    output.write(body.data(), static_cast<std::streamsize>(body.size()));
    output.close();
    if (!output || !backup::io::AtomicReplace(temporary, destination.string())) {
        winfile::Delete(temporary);
        AC_LOG_WARN(kModule, "Could not atomically install %s manifest depot=%u gid=%llu.", sourceLabel, depotId,
                    static_cast<unsigned long long>(gid));
        return false;
    }
    std::error_code sizeEc;
    const auto installedSize = fs::file_size(destination, sizeEc);
    if (sizeEc || installedSize != body.size()) {
        winfile::Delete(destination.string());
        AC_LOG_WARN(kModule, "Manifest post-install verification failed for %s.", sourceLabel);
        return false;
    }
    {
        std::lock_guard<std::mutex> lock(s_localManifestMutex);
        s_localManifestCache.erase(filename);
    }
    AC_LOG_INFO(kModule, "Manifest installed via %s: depot=%u gid=%llu bytes=%llu.", sourceLabel, depotId,
                static_cast<unsigned long long>(gid), static_cast<unsigned long long>(body.size()));
    // Immediately archive the acquired manifest into the AetherData backups of
    // referencing apps: deterministically, even with AetherDesk closed (the
    // startup backup would only run at the next Steam launch). Best-effort.
    ac::hooks::ManifestRestore::BackupManifestAfterGeneration(depotId, gid);
    return true;
}

bool InstallLuaToolsPublicManifest(std::uint64_t gid, std::uint32_t depotId) {
    const auto now = std::chrono::steady_clock::now();
    {
        std::lock_guard<std::mutex> lock(s_mirrorMutex);
        std::int64_t remainingSec = 0;
        if (s_mirrorCircuit.IsOpen(now, &remainingSec)) {
            AC_LOG_DEBUG(kModule,
                         "LuaTools public mirror in cooldown (%lld s remaining); skipping for depot=%u gid=%llu.",
                         static_cast<long long>(remainingSec), depotId, static_cast<unsigned long long>(gid));
            return false;
        }
    }

    const auto start = std::chrono::steady_clock::now();
    const PublicMirrorFetchFn fetcher = s_publicMirrorFetcher.load();
    const http::Response response = fetcher ? fetcher(depotId, gid) : http::Response{};
    const auto elapsedMs =
        std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::steady_clock::now() - start).count();

    if (response.networkError) {
        bool openedCooldown = false;
        {
            std::lock_guard<std::mutex> lock(s_mirrorMutex);
            openedCooldown = s_mirrorCircuit.RecordTransientFailure(std::chrono::steady_clock::now());
        }
        AC_LOG_WARN(kModule, "LuaTools public mirror network error for depot=%u gid=%llu elapsed_ms=%lld%s.", depotId,
                    static_cast<unsigned long long>(gid), static_cast<long long>(elapsedMs),
                    openedCooldown ? " (cooldown opened 60s)" : "");
        return false;
    }

    if (response.status == 404) {
        {
            std::lock_guard<std::mutex> lock(s_mirrorMutex);
            s_mirrorCircuit.RecordSuccess();
        }
        AC_LOG_INFO(kModule,
                    "LuaTools public mirror miss (HTTP 404) for depot=%u gid=%llu elapsed_ms=%lld; "
                    "falling back to Hubcap.",
                    depotId, static_cast<unsigned long long>(gid), static_cast<long long>(elapsedMs));
        return false;
    }

    if (response.status == 403 || response.status == 429) {
        {
            std::lock_guard<std::mutex> lock(s_mirrorMutex);
            s_mirrorCircuit.RecordBlocked(std::chrono::steady_clock::now());
        }
        AC_LOG_WARN(kModule,
                    "LuaTools public mirror returned HTTP=%d for depot=%u gid=%llu elapsed_ms=%lld; "
                    "cooldown opened for 120s.",
                    response.status, depotId, static_cast<unsigned long long>(gid), static_cast<long long>(elapsedMs));
        return false;
    }

    if (response.status == 200 && !response.body.empty()) {
        {
            std::lock_guard<std::mutex> lock(s_mirrorMutex);
            s_mirrorCircuit.RecordSuccess();
        }
        const bool installed = ValidateAndInstallManifestBytes(response.body, gid, depotId, "luatools_public_mirror");
        if (installed) {
            AC_LOG_INFO(kModule, "LuaTools public mirror hit: depot=%u gid=%llu elapsed_ms=%lld bytes=%llu.", depotId,
                        static_cast<unsigned long long>(gid), static_cast<long long>(elapsedMs),
                        static_cast<unsigned long long>(response.body.size()));
        }
        return installed;
    }

    bool openedCooldown = false;
    {
        std::lock_guard<std::mutex> lock(s_mirrorMutex);
        openedCooldown = s_mirrorCircuit.RecordTransientFailure(std::chrono::steady_clock::now());
    }
    AC_LOG_WARN(kModule, "LuaTools public mirror returned HTTP=%d (len=%zu) for depot=%u gid=%llu elapsed_ms=%lld%s.",
                response.status, response.body.size(), depotId, static_cast<unsigned long long>(gid),
                static_cast<long long>(elapsedMs), openedCooldown ? " (cooldown opened 60s)" : "");
    return false;
}

// Performs the authenticated generation request and atomically installs the
// verified manifest into depotcache. Runs on the background worker only (never
// on the wire thread) with a dedicated, short per-attempt budget — observed
// live generations complete in ~1 s — so a hung connection cannot monopolize
// the serialized queue. Persistence across failures comes from the proactive
// backoff schedule, not from long in-pass retries.
bool FetchAndInstallManifest(const std::string& url, const std::vector<std::string>& headers, std::uint64_t gid,
                             std::uint32_t depotId) {
    constexpr int kGenerationAttempts = 2;
    constexpr int kGenerationAttemptTimeoutSec = 6;
    for (int attempt = 0; attempt < kGenerationAttempts; ++attempt) {
        const http::Response response =
            http::GetUncheckedWithHeaders(url, kGenerationAttemptTimeoutSec, headers, L"AetherCore/HubcapManifest/1.0");
        if (response.networkError) {
            AC_LOG_WARN(kModule, "Hubcap manifest request failed for depot=%u gid=%llu (network).", depotId,
                        static_cast<unsigned long long>(gid));
        } else if (response.status == 200 && !response.body.empty()) {
            return ValidateAndInstallManifestBytes(response.body, gid, depotId, "hubcap");
        } else if (!response.networkError) {
            AC_LOG_WARN(kModule, "Hubcap manifest request HTTP=%d for depot=%u gid=%llu.", response.status, depotId,
                        static_cast<unsigned long long>(gid));
            if (response.status != 408 && response.status != 425 && response.status != 429 && response.status < 500)
                return false;
        }
        if (attempt + 1 < kGenerationAttempts)
            std::this_thread::sleep_for(std::chrono::milliseconds(750));
    }
    return false;
}

bool InstallHubcapManifest(std::uint64_t gid, std::uint32_t depotId) {
    const auto apiKey = security::ReadHubcapApiKey();
    if (!apiKey) {
        AC_LOG_DEBUG(kModule, "Hubcap skipped: encrypted provider credentials unavailable.");
        return false;
    }
    if (!HubcapGenerationAllowed(*apiKey))
        return false;
    // The daily generation budget is shared with AetherDesk through
    // <AetherData>\state\hubcap_generation_quota.json; a failed request gives
    // the reserved unit back only if the EST day has not rolled over.
    std::string reservedDay;
    if (!hubcapquota::TryReserveGameGeneration(&reservedDay))
        return false;

    const std::string url = "https://hubcapmanifest.com/api/v1/generate/manifest?depot_id=" + std::to_string(depotId) +
                            "&manifest_id=" + std::to_string(gid);
    const std::vector<std::string> headers = {"Authorization: Bearer " + *apiKey};
    const bool installed = FetchAndInstallManifest(url, headers, gid, depotId);
    if (!installed) {
        hubcapquota::ReleaseGameGeneration(reservedDay);
    }
    return installed;
}

// --- Proactive manifest pipeline (dependency-build trigger) -----------------
// Steam assembles its depot dependency list before every install, update and
// verify pass. That moment is the earliest build-independent point where the
// DLL knows exactly which depot/GID Steam is about to need, so it doubles as
// the default acquisition trigger: local first, then one serialized Hubcap
// generation at a time (mirrors the Desk-side scheduler philosophy and
// protects the shared daily quota from parallel request storms).
constexpr std::size_t kMaxTrackedProactiveKeys = 4096;
// Failed fetches are retried in the background with this backoff schedule:
// the dependency hook refires while Steam downloads/retries and every
// requeue is gated by nextEligible, so a transiently unavailable manifest
// (Hubcap lag/down/quota) is reattempted automatically without request storms.
constexpr int kMaxProactiveRetries = 6;
constexpr int kProactiveBackoffSec[kMaxProactiveRetries] = {30, 60, 120, 300, 600, 900};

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

std::mutex g_proactiveMutex;
std::condition_variable g_proactiveCv;
std::condition_variable g_proactiveDoneCv;
std::deque<LookupKey> g_proactiveQueue;
std::unordered_map<LookupKey, ProactiveState, LookupKeyHash> g_proactiveStates;
bool g_proactiveWorkerStarted = false;

bool IsProactiveActiveLocked(std::uint32_t appId, std::uint32_t depotId, std::uint64_t manifestGid) {
    const LookupKey exact{manifestGid, appId, depotId};
    if (const auto it = g_proactiveStates.find(exact); it != g_proactiveStates.end()) {
        if (it->second.phase == ProactivePhase::Queued || it->second.phase == ProactivePhase::InFlight)
            return true;
    }
    for (const auto& [key, state] : g_proactiveStates) {
        if (key.depotId == depotId && key.gid == manifestGid &&
            (state.phase == ProactivePhase::Queued || state.phase == ProactivePhase::InFlight)) {
            return true;
        }
    }
    return false;
}

void RecordProactiveFailure(const LookupKey& key) {
    int attempts = 0;
    bool exhausted = false;
    {
        std::lock_guard<std::mutex> lock(g_proactiveMutex);
        auto it = g_proactiveStates.find(key);
        if (it != g_proactiveStates.end()) {
            const int idx = std::min(it->second.attempts, kMaxProactiveRetries - 1);
            it->second.attempts += 1;
            attempts = it->second.attempts;
            if (attempts >= kMaxProactiveRetries) {
                it->second.phase = ProactivePhase::Exhausted;
                exhausted = true;
            } else {
                it->second.phase = ProactivePhase::Backoff;
                it->second.nextEligible =
                    std::chrono::steady_clock::now() + std::chrono::seconds(kProactiveBackoffSec[idx]);
            }
        }
    }
    AC_LOG_WARN(kModule, "sm=proactive_manifest event=failed depot=%u gid=%llu attempt=%d/%d next_phase=%s",
                key.depotId, static_cast<unsigned long long>(key.gid), attempts, kMaxProactiveRetries,
                exhausted ? "Exhausted" : "Backoff");
    g_proactiveDoneCv.notify_all();
}

void ProactiveWorkerLoop(std::atomic<bool>& stop) {
    while (!stop.load()) {
        LookupKey key{};
        {
            std::unique_lock<std::mutex> lock(g_proactiveMutex);
            // Bounded wait prevents shutdown deadlock when workers::Shutdown()
            // sets `stop` without knowing about this module's private CV.
            g_proactiveCv.wait_for(lock, std::chrono::milliseconds(200),
                                   [&] { return stop.load() || !g_proactiveQueue.empty(); });
            if (stop.load()) {
                g_proactiveQueue.clear();
                for (auto it = g_proactiveStates.begin(); it != g_proactiveStates.end();) {
                    if (it->second.phase == ProactivePhase::Queued || it->second.phase == ProactivePhase::InFlight) {
                        it = g_proactiveStates.erase(it);
                    } else {
                        ++it;
                    }
                }
                g_proactiveWorkerStarted = false;
                lock.unlock();
                g_proactiveDoneCv.notify_all();
                return;
            }
            if (g_proactiveQueue.empty())
                continue;
            key = g_proactiveQueue.front();
            g_proactiveQueue.pop_front();
            if (auto it = g_proactiveStates.find(key); it != g_proactiveStates.end()) {
                it->second.phase = ProactivePhase::InFlight;
            }
        }
        try {
            // Another path (ManifestRestore, AetherDesk) may have installed
            // the manifest meanwhile: re-check before spending shared quota.
            if (HasLocalManifest(key.gid, key.depotId)) {
                {
                    std::lock_guard<std::mutex> lock(g_proactiveMutex);
                    g_proactiveStates.erase(key);
                }
                g_proactiveDoneCv.notify_all();
                AC_LOG_DEBUG(kModule, "sm=proactive_manifest event=local_hit_skip depot=%u gid=%llu", key.depotId,
                             static_cast<unsigned long long>(key.gid));
                continue;
            }
            const char* installedBy = nullptr;
            if (InstallLuaToolsPublicManifest(key.gid, key.depotId)) {
                installedBy = "luatools_public_mirror";
            } else if (InstallHubcapManifest(key.gid, key.depotId)) {
                installedBy = "hubcap";
            }
            if (installedBy != nullptr) {
                AC_LOG_INFO(kModule, "sm=proactive_manifest event=ready source=%s depot=%u gid=%llu", installedBy,
                            key.depotId, static_cast<unsigned long long>(key.gid));
                {
                    std::lock_guard<std::mutex> lock(g_proactiveMutex);
                    g_proactiveStates.erase(key);
                }
                g_proactiveDoneCv.notify_all();
            } else {
                RecordProactiveFailure(key);
            }
        } catch (const std::exception& e) {
            AC_LOG_ERROR(kModule, "Proactive manifest worker failed: %s", e.what());
            RecordProactiveFailure(key);
        } catch (...) {
            AC_LOG_ERROR(kModule, "Proactive manifest worker failed with unknown exception.");
            RecordProactiveFailure(key);
        }
    }
}

// Queues a background fetch with explicit phase & backoff gating. Call from
// any thread WITHOUT holding g_proactiveMutex or g_state.manifestFetch.mutex.
// Returns true when the key transitioned to Queued.
bool EnqueueProactive(const LookupKey& key) {
    std::lock_guard<std::mutex> lock(g_proactiveMutex);
    auto it = g_proactiveStates.find(key);
    if (it == g_proactiveStates.end()) {
        if (g_proactiveStates.size() >= kMaxTrackedProactiveKeys)
            return false;
        it = g_proactiveStates.emplace(key, ProactiveState{}).first;
    }
    ProactiveState& state = it->second;
    if (state.phase == ProactivePhase::Queued || state.phase == ProactivePhase::InFlight) {
        return false; // already queued or actively fetching
    }
    if (state.phase == ProactivePhase::Exhausted || state.attempts >= kMaxProactiveRetries) {
        state.phase = ProactivePhase::Exhausted;
        AC_LOG_DEBUG_ONCE(kModule, "Proactive retries exhausted for depot=%u gid=%llu this session.", key.depotId,
                          static_cast<unsigned long long>(key.gid));
        return false;
    }
    const auto now = std::chrono::steady_clock::now();
    if (state.phase == ProactivePhase::Backoff && now < state.nextEligible)
        return false; // inside the backoff window
    state.phase = ProactivePhase::Queued;
    g_proactiveQueue.push_back(key);
    AC_LOG_DEBUG(kModule, "sm=proactive_manifest event=queued depot=%u gid=%llu attempts=%d", key.depotId,
                 static_cast<unsigned long long>(key.gid), state.attempts);
    if (!g_proactiveWorkerStarted) {
        g_proactiveWorkerStarted = true;
        if (!workers::StartWorker("manifest_proactive", ProactiveWorkerLoop)) {
            g_proactiveWorkerStarted = false; // retry on the next enqueue
            state.phase = ProactivePhase::Idle;
            g_proactiveQueue.pop_back();
            AC_LOG_WARN(kModule, "Proactive manifest worker rejected (workers shut down).");
            return false;
        }
    }
    g_proactiveCv.notify_one();
    return true;
}

} // namespace

bool HasLocalManifest(std::uint64_t manifestGid, std::uint32_t depotId) {
    return FindLocalManifest(manifestGid, depotId).has_value();
}

void EnsureManifestAvailable(std::uint32_t appId, std::uint32_t depotId, std::uint64_t manifestGid) {
    if (depotId == 0 || manifestGid == 0)
        return;

    const LookupKey key{manifestGid, appId, depotId};

    // Local first: FindLocalManifest also publishes a backup copy into
    // depotcache, so a manifest that exists anywhere on disk never reaches
    // the network. A local hit also clears this key's retry schedule.
    if (FindLocalManifest(manifestGid, depotId)) {
        std::lock_guard<std::mutex> lock(g_proactiveMutex);
        g_proactiveStates.erase(key);
        return;
    }

    // The dependency hook refires repeatedly while Steam downloads/retries;
    // EnqueueProactive gates resubmission with a per-key backoff schedule, so
    // a failed fetch is retried automatically (bounded per session) without
    // request storms.
    if (EnqueueProactive(key)) {
        AC_LOG_INFO(kModule, "Proactive manifest fetch queued: app=%u depot=%u gid=%llu.", appId, depotId,
                    static_cast<unsigned long long>(manifestGid));
    }
}

bool WaitForProactiveManifest(std::uint32_t appId, std::uint32_t depotId, std::uint64_t manifestGid,
                              std::chrono::milliseconds maxWait) {
    if (depotId == 0 || manifestGid == 0 || maxWait.count() <= 0)
        return false;

    const auto start = std::chrono::steady_clock::now();
    bool waited = false;
    {
        std::unique_lock<std::mutex> lock(g_proactiveMutex);
        if (IsProactiveActiveLocked(appId, depotId, manifestGid)) {
            waited = true;
            g_proactiveDoneCv.wait_for(lock, maxWait,
                                       [&] { return !IsProactiveActiveLocked(appId, depotId, manifestGid); });
        }
    }

    const bool ready = HasLocalManifest(manifestGid, depotId);
    if (waited || ready) {
        const auto waitedMs =
            std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::steady_clock::now() - start).count();
        AC_LOG_DEBUG(kModule, "Proactive manifest wait finished: depot=%u gid=%llu ready=%d waited_ms=%lld.", depotId,
                     static_cast<unsigned long long>(manifestGid), ready ? 1 : 0, static_cast<long long>(waitedMs));
    }
    return ready;
}

bool IsRemoteFallbackAvailable() {
    bool mirrorReady = false;
    {
        std::lock_guard<std::mutex> lock(s_mirrorMutex);
        mirrorReady = !s_mirrorCircuit.IsOpen(std::chrono::steady_clock::now());
    }
    if (mirrorReady)
        return true;
    return g_state.hubcapKeyState.load() == static_cast<int>(ac::hubcapkey::State::Active);
}

void SetPublicMirrorFetcherForTest(PublicMirrorFetchFn fn) {
    s_publicMirrorFetcher.store(fn ? fn : &DefaultFetchFromLuaToolsPublicMirror);
}

void ResetForTest() {
    s_publicMirrorFetcher.store(&DefaultFetchFromLuaToolsPublicMirror);
    {
        std::lock_guard<std::mutex> lock(s_mirrorMutex);
        s_mirrorCircuit.Reset();
    }
    {
        std::lock_guard<std::mutex> lock(s_localManifestMutex);
        s_localManifestCache.clear();
    }
    {
        std::lock_guard<std::mutex> lock(g_proactiveMutex);
        g_proactiveQueue.clear();
        g_proactiveStates.clear();
        g_proactiveWorkerStarted = false;
    }
    g_proactiveDoneCv.notify_all();
}

} // namespace ac::manifestfetch
