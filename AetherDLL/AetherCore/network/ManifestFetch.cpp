#include "pch.h"
#include "network/ManifestFetch.h"

#include <algorithm>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstddef>
#include <deque>
#include <exception>
#include <mutex>

#include "core/AetherCoreState.h"
#include "core/Logger.h"
#include "core/Workers.h"
#include "network/HubcapManifestClient.h"
#include "network/LocalManifestLookup.h"
#include "network/ManifestFetchState.h"
#include "network/ManifestIndex.h"
#include "network/MirrorClient.h"
#include "security/HubcapKeyCheck.h"

namespace ac::manifestfetch {
namespace {

constexpr const char* kModule = "ManifestFetch";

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

bool IsProactiveActiveLocked(std::uint32_t appId, std::uint32_t depotId, std::uint64_t manifestGid) {
    const auto& states = g_state.manifestFetch.proactiveStates;
    const LookupKey exact{manifestGid, appId, depotId};
    if (const auto it = states.find(exact); it != states.end()) {
        if (it->second.phase == ProactivePhase::Queued || it->second.phase == ProactivePhase::InFlight)
            return true;
    }
    for (const auto& [key, state] : states) {
        if (key.depotId == depotId && key.gid == manifestGid &&
            (state.phase == ProactivePhase::Queued || state.phase == ProactivePhase::InFlight)) {
            return true;
        }
    }
    return false;
}

void RecordProactiveFailure(const LookupKey& key) {
    auto& mf = g_state.manifestFetch;
    int attempts = 0;
    bool exhausted = false;
    {
        std::lock_guard<std::mutex> lock(mf.proactiveMutex);
        auto it = mf.proactiveStates.find(key);
        if (it != mf.proactiveStates.end()) {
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
    mf.proactiveDoneCv.notify_all();
}

void ProactiveWorkerLoop(std::atomic<bool>& stop) {
    auto& mf = g_state.manifestFetch;
    while (!stop.load()) {
        LookupKey key{};
        {
            std::unique_lock<std::mutex> lock(mf.proactiveMutex);
            // Bounded wait prevents shutdown deadlock when workers::Shutdown()
            // sets `stop` without knowing about this module's private CV.
            mf.proactiveCv.wait_for(lock, std::chrono::milliseconds(200),
                                    [&] { return stop.load() || !mf.proactiveQueue.empty(); });
            if (stop.load()) {
                mf.proactiveQueue.clear();
                for (auto it = mf.proactiveStates.begin(); it != mf.proactiveStates.end();) {
                    if (it->second.phase == ProactivePhase::Queued || it->second.phase == ProactivePhase::InFlight) {
                        it = mf.proactiveStates.erase(it);
                    } else {
                        ++it;
                    }
                }
                mf.proactiveWorkerStarted = false;
                lock.unlock();
                mf.proactiveDoneCv.notify_all();
                return;
            }
            if (mf.proactiveQueue.empty())
                continue;
            key = mf.proactiveQueue.front();
            mf.proactiveQueue.pop_front();
            if (auto it = mf.proactiveStates.find(key); it != mf.proactiveStates.end()) {
                it->second.phase = ProactivePhase::InFlight;
            }
        }
        try {
            // Another path (ManifestRestore, AetherDesk) may have installed
            // the manifest meanwhile: re-check before spending shared quota.
            if (HasLocalManifest(key.gid, key.depotId)) {
                {
                    std::lock_guard<std::mutex> lock(mf.proactiveMutex);
                    mf.proactiveStates.erase(key);
                }
                mf.proactiveDoneCv.notify_all();
                AC_LOG_DEBUG(kModule, "sm=proactive_manifest event=local_hit_skip depot=%u gid=%llu", key.depotId,
                             static_cast<unsigned long long>(key.gid));
                continue;
            }
            const char* installedBy = nullptr;
            if (detail::InstallLuaToolsPublicManifest(key.gid, key.depotId)) {
                installedBy = "luatools_public_mirror";
            } else if (detail::InstallHubcapManifest(key.gid, key.depotId)) {
                installedBy = "hubcap";
            }
            if (installedBy != nullptr) {
                AC_LOG_INFO(kModule, "sm=proactive_manifest event=ready source=%s depot=%u gid=%llu", installedBy,
                            key.depotId, static_cast<unsigned long long>(key.gid));
                {
                    std::lock_guard<std::mutex> lock(mf.proactiveMutex);
                    mf.proactiveStates.erase(key);
                }
                mf.proactiveDoneCv.notify_all();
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
// any thread WITHOUT holding g_state.manifestFetch.proactiveMutex.
// Returns true when the key transitioned to Queued.
bool EnqueueProactive(const LookupKey& key) {
    auto& mf = g_state.manifestFetch;
    std::lock_guard<std::mutex> lock(mf.proactiveMutex);
    auto it = mf.proactiveStates.find(key);
    if (it == mf.proactiveStates.end()) {
        if (mf.proactiveStates.size() >= kMaxTrackedProactiveKeys)
            return false;
        it = mf.proactiveStates.emplace(key, ProactiveState{}).first;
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
    mf.proactiveQueue.push_back(key);
    AC_LOG_DEBUG(kModule, "sm=proactive_manifest event=queued depot=%u gid=%llu attempts=%d", key.depotId,
                 static_cast<unsigned long long>(key.gid), state.attempts);
    if (!mf.proactiveWorkerStarted) {
        mf.proactiveWorkerStarted = true;
        if (!workers::StartWorker("manifest_proactive", ProactiveWorkerLoop)) {
            mf.proactiveWorkerStarted = false; // retry on the next enqueue
            state.phase = ProactivePhase::Idle;
            mf.proactiveQueue.pop_back();
            AC_LOG_WARN(kModule, "Proactive manifest worker rejected (workers shut down).");
            return false;
        }
    }
    mf.proactiveCv.notify_one();
    return true;
}

} // namespace

void NoteLocalManifestAdded(const std::string& filename, const std::filesystem::path& backupLuaDir) {
    index::NoteFileAdded(filename, backupLuaDir);
    detail::InvalidateLocalManifestCache(filename);
}

bool HasLocalManifest(std::uint64_t manifestGid, std::uint32_t depotId) {
    return detail::FindLocalManifest(manifestGid, depotId).has_value();
}

void EnsureManifestAvailable(std::uint32_t appId, std::uint32_t depotId, std::uint64_t manifestGid) {
    if (depotId == 0 || manifestGid == 0)
        return;

    const LookupKey key{manifestGid, appId, depotId};

    // Local first: FindLocalManifest also publishes a backup copy into
    // depotcache, so a manifest that exists anywhere on disk never reaches
    // the network. A local hit also clears this key's retry schedule.
    if (detail::FindLocalManifest(manifestGid, depotId)) {
        std::lock_guard<std::mutex> lock(g_state.manifestFetch.proactiveMutex);
        g_state.manifestFetch.proactiveStates.erase(key);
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

    auto& mf = g_state.manifestFetch;
    const auto start = std::chrono::steady_clock::now();
    bool waited = false;
    {
        std::unique_lock<std::mutex> lock(mf.proactiveMutex);
        if (IsProactiveActiveLocked(appId, depotId, manifestGid)) {
            waited = true;
            mf.proactiveDoneCv.wait_for(lock, maxWait,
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
    if (detail::IsPublicMirrorReady())
        return true;
    return g_state.hubcapKeyState.load() == static_cast<int>(ac::hubcapkey::State::Active);
}

void SetPublicMirrorFetcherForTest(PublicMirrorFetchFn fn) { detail::SetPublicMirrorFetcher(fn); }

void ResetForTest() {
    auto& mf = g_state.manifestFetch;
    detail::ResetPublicMirrorState();
    detail::ClearLocalManifestCache();
    {
        std::lock_guard<std::mutex> lock(mf.proactiveMutex);
        mf.proactiveQueue.clear();
        mf.proactiveStates.clear();
        mf.proactiveWorkerStarted = false;
    }
    mf.proactiveDoneCv.notify_all();
}

} // namespace ac::manifestfetch
