#include "pch.h"
#include "hooks/wire/AchievementPrefetch.h"

#include <algorithm>
#include <ctime>
#include <fstream>
#include <iterator>
#include <thread>
#include <vector>

#include "core/AetherCoreState.h"
#include "core/Constants.h"
#include "core/Logger.h"
#include "core/Workers.h"
#include "credentials/CredentialStore.h"
#include "diagnostics/StatusWriter.h"
#include "hooks/wire/AchievementPrefetchPolicy.h"
#include "hooks/wire/AchievementUiState.h"
#include "hooks/wire/PacketRouter.h"
#include "scripting/LuaData.h"
#include "steam_messages.pb.h"
#include "utils/WinFile.h"

namespace ac::achieve {
namespace prefetch = ac::hooks::wire::prefetch;
namespace {

constexpr const char* kModule = "AchieveUI";

State& S() { return detail::UiState(); }

// --- Catalog prefetch -------------------------------------------------------
//
// The client fixes an app's schema before its first GetUserStats request of the
// session and does not re-read the file, so a catalog transcribed from a later
// page open only helps the next start. Asking the CM for it at startup means the
// file is in place before the client looks, and a session that starts after a
// full wipe (cache and backup) can still unlock.
//
// Each answer is a normal GetGameAchievements reply: OnRecvSchema captures it and
// PublishSchemaFile writes cache, backup and marker. The client never asked for
// these job ids and ignores the replies.

constexpr auto kPrefetchSpacing = std::chrono::milliseconds(150);
constexpr auto kPrefetchSlice = std::chrono::milliseconds(250);
// The send path composes from a captured frame and the first seconds of a
// session have none: wait for it instead of losing the whole batch.
constexpr int kPrefetchReadySlices = 240; // 60 s at kPrefetchSlice
// A request composed while the session is still logging on is never answered;
// one retry pass covers that window.
constexpr auto kPrefetchRetryGap = std::chrono::seconds(8);

// One id range for the calls this module composes itself. The client's job ids
// come from CJobMgr; the high seed keeps the two apart.
std::string PrefetchPath() {
    return g_state.aetherCoreDir.empty() ? std::string() : g_state.aetherCoreDir + "\\achievement_prefetch.txt";
}

prefetch::Markers LoadPrefetchMarkers() {
    const std::string path = PrefetchPath();
    if (path.empty())
        return {};
    std::ifstream file(winfile::ToPath(path), std::ios::binary);
    if (!file.is_open())
        return {};
    const std::string text((std::istreambuf_iterator<char>(file)), std::istreambuf_iterator<char>());
    return prefetch::ParseMarkers(text);
}

void SavePrefetchMarkers(const prefetch::Markers& markers) {
    const std::string path = PrefetchPath();
    if (path.empty())
        return;
    winfile::WriteTextAtomically(path, prefetch::EncodeMarkers(markers));
}

// The schema is written under the language the client asked for plus English.
// A prefetch has no request to borrow the language from, so read the same
// setting the client does; English is the safe fallback.
std::string SteamLanguage() {
    const std::string narrow = ac::credential::ReadSteamLanguage();
    return narrow.empty() ? "english" : narrow;
}

std::uint64_t MonotonicNowMs() {
    return static_cast<std::uint64_t>(
        std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::steady_clock::now().time_since_epoch())
            .count());
}

// Sleeps in slices so the worker stops promptly on shutdown.
bool WaitPrefetch(std::atomic<bool>& stop, std::chrono::milliseconds howLong) {
    for (auto waited = std::chrono::milliseconds(0); waited < howLong; waited += kPrefetchSlice) {
        if (stop)
            return false;
        std::this_thread::sleep_for(std::min(kPrefetchSlice, howLong - waited));
    }
    return !stop;
}

bool SendPrefetch(std::uint32_t appId, const std::string& language) {
    CPlayer_GetGameAchievements_Request request;
    request.set_appid(appId);
    request.set_language(language);
    std::string body;
    body.resize(static_cast<std::size_t>(request.ByteSizeLong()));
    if (!request.SerializeToArray(body.data(), static_cast<int>(body.size())))
        return false;

    Pending pending;
    pending.userCall = false;
    pending.prefetch = true;
    pending.appId = appId;
    pending.language = language;
    const std::uint64_t jobId = S().prefetchJobSeed.fetch_add(1, std::memory_order_relaxed);
    detail::RememberPending(jobId, pending);
    if (!ac::hooks::SendClientServiceCall(constants::job_hash::kGetGameAchievementsName, jobId,
                                          reinterpret_cast<const std::uint8_t*>(body.data()),
                                          static_cast<std::uint32_t>(body.size()))) {
        detail::ForgetPending(jobId);
        return false;
    }
    return true;
}

void PrefetchOnWorker(std::atomic<bool>& stop) {
    bool ready = false;
    for (int slice = 0; slice < kPrefetchReadySlices && !stop; ++slice) {
        if (ac::hooks::CanSendServiceCall()) {
            ready = true;
            break;
        }
        std::this_thread::sleep_for(kPrefetchSlice);
    }
    if (!ready) {
        std::size_t abandoned = 0;
        {
            std::lock_guard<std::mutex> lock(S().mutex);
            abandoned = S().prefetchQueue.PendingCount();
            S().prefetchQueue.AbandonPending();
            S().prefetchWorkerActive = false;
        }
        AC_LOG_INFO(kModule, "Prefetch: send path never became usable within 60 s; released %zu pending app(s).",
                    abandoned);
        return;
    }

    const std::string language = SteamLanguage();
    const std::uint64_t retryGapMs =
        static_cast<std::uint64_t>(std::chrono::duration_cast<std::chrono::milliseconds>(kPrefetchRetryGap).count());
    std::size_t sentPass1 = 0;
    std::size_t sentPass2 = 0;
    std::size_t resolvedBeforeRetry = 0;

    while (!stop) {
        std::uint32_t appId = 0;
        std::uint8_t attempt = 0;
        std::uint64_t waitMs = 0;
        bool hasDue = false;
        {
            std::lock_guard<std::mutex> lock(S().mutex);
            hasDue = S().prefetchQueue.NextDue(MonotonicNowMs(), appId, attempt, waitMs);
            if (!hasDue && waitMs == 0) {
                S().prefetchWorkerActive = false;
                break;
            }
        }
        if (!hasDue) {
            const auto slice = std::chrono::milliseconds(
                std::min<std::uint64_t>(waitMs, static_cast<std::uint64_t>(kPrefetchSlice.count())));
            if (!WaitPrefetch(stop, slice))
                break;
            continue;
        }

        // Drop apps that resolved while waiting (schema landed from pass 1 or a
        // page open, or CM already answered empty).
        bool alreadyResolved = winfile::Exists(detail::StatsSchemaPath(appId));
        if (!alreadyResolved) {
            std::lock_guard<std::mutex> lock(S().mutex);
            alreadyResolved = S().schemas.contains(appId) || S().prefetchEmpty.contains(appId);
        }
        if (alreadyResolved) {
            {
                std::lock_guard<std::mutex> lock(S().mutex);
                S().prefetchQueue.MarkResolved(appId);
            }
            ++resolvedBeforeRetry;
            AC_LOG_DEBUG(kModule, "Prefetch: app %u already resolved before pass %u/%u; skipping.", appId,
                         static_cast<unsigned>(attempt + 1), static_cast<unsigned>(prefetch::kMaxPrefetchPasses));
            continue;
        }

        if (SendPrefetch(appId, language)) {
            if (attempt == 0)
                ++sentPass1;
            else
                ++sentPass2;
            S().prefetchRequests.fetch_add(1, std::memory_order_relaxed);
            AC_LOG_DEBUG(kModule, "Prefetch: requested catalog for app %u (pass %u/%u, lang=%s).", appId,
                         static_cast<unsigned>(attempt + 1), static_cast<unsigned>(prefetch::kMaxPrefetchPasses),
                         language.c_str());
        } else {
            AC_LOG_DEBUG(kModule, "Prefetch: send failed for app %u (pass %u/%u).", appId,
                         static_cast<unsigned>(attempt + 1), static_cast<unsigned>(prefetch::kMaxPrefetchPasses));
        }

        {
            std::lock_guard<std::mutex> lock(S().mutex);
            S().prefetchQueue.ScheduleRetry(appId, attempt, MonotonicNowMs(), retryGapMs);
        }

        if (!WaitPrefetch(stop, kPrefetchSpacing))
            break;
    }

    if (stop) {
        std::lock_guard<std::mutex> lock(S().mutex);
        S().prefetchWorkerActive = false;
    }
    if (sentPass1 + sentPass2 != 0)
        ac::status::Write();
    AC_LOG_INFO(kModule, "Prefetch: worker finished (pass1=%zu, pass2=%zu, resolved_before_retry=%zu).", sentPass1,
                sentPass2, resolvedBeforeRetry);
}

} // namespace

namespace detail {

// The CM listed no achievement for this app: remember it in memory immediately
// (so pass 2 never repeats the question) and persist off-thread so Steam's
// network thread never touches disk.
void NoteEmptyAnswer(std::uint32_t appId) {
    {
        std::lock_guard<std::mutex> lock(S().mutex);
        S().prefetchEmpty.insert(appId);
        S().prefetchQueue.MarkResolved(appId);
    }
    if (!workers::Submit([appId] {
            std::lock_guard<std::mutex> fileLock(S().prefetchFileMutex);
            prefetch::Markers markers = LoadPrefetchMarkers();
            markers[appId] = static_cast<std::uint64_t>(std::time(nullptr));
            SavePrefetchMarkers(markers);
        })) {
        AC_LOG_DEBUG(kModule, "Prefetch: skipped persisting empty marker for app %u (workers shut down).", appId);
    }
}

} // namespace detail

void PrefetchApps(const std::vector<steam::AppId>& appIds, const char* source) {
    if (!Enabled() || detail::StatsDir().empty() || g_state.steamInstallPath.empty() || appIds.empty())
        return;
    const char* tag = (source && *source) ? source : "manual";

    prefetch::Markers markers;
    {
        std::lock_guard<std::mutex> fileLock(S().prefetchFileMutex);
        markers = LoadPrefetchMarkers();
    }
    const std::uint64_t now = static_cast<std::uint64_t>(std::time(nullptr));

    std::vector<steam::AppId> candidates;
    candidates.reserve(appIds.size());
    std::size_t onDisk = 0;
    std::size_t emptyCached = 0;
    for (const steam::AppId appId : appIds) {
        if (appId == 0)
            continue;
        if (winfile::Exists(detail::StatsSchemaPath(appId))) {
            ++onDisk;
            continue; // Steam's own download, or an earlier transcription
        }
        const auto it = markers.find(appId);
        const bool answerFresh = it != markers.end() && prefetch::IsAnswerFresh(it->second, now);
        if (!prefetch::ShouldAsk(false, answerFresh)) {
            ++emptyCached;
            continue;
        }
        candidates.push_back(appId);
    }

    std::size_t enqueued = 0;
    std::size_t dedup = 0;
    bool startWorker = false;
    {
        std::lock_guard<std::mutex> lock(S().mutex);
        for (const steam::AppId appId : candidates) {
            if (S().schemas.contains(appId)) {
                ++onDisk;
                continue;
            }
            if (S().prefetchEmpty.contains(appId)) {
                ++emptyCached;
                continue;
            }
            if (S().prefetchQueue.Enqueue(appId))
                ++enqueued;
            else
                ++dedup;
        }
        if (enqueued != 0 && !S().prefetchWorkerActive) {
            S().prefetchWorkerActive = true;
            startWorker = true;
        }
    }

    if (enqueued == 0) {
        AC_LOG_DEBUG(kModule, "Prefetch (%s): nothing to ask (total=%zu, on_disk=%zu, empty_cached=%zu, dedup=%zu).",
                     tag, appIds.size(), onDisk, emptyCached, dedup);
        return;
    }

    AC_LOG_INFO(kModule,
                "Prefetch (%s): queued %zu app(s) without a schema (total=%zu, on_disk=%zu, empty_cached=%zu, "
                "dedup=%zu, worker=%s).",
                tag, enqueued, appIds.size(), onDisk, emptyCached, dedup, startWorker ? "starting" : "already-running");

    if (!startWorker)
        return;
    if (!workers::StartWorker("achievement_prefetch", [](std::atomic<bool>& stop) { PrefetchOnWorker(stop); })) {
        std::lock_guard<std::mutex> lock(S().mutex);
        S().prefetchWorkerActive = false;
        AC_LOG_DEBUG(kModule, "Prefetch: worker refused (registry stopped).");
    }
}

void PrefetchMissingSchemas() { PrefetchApps(ac::luadata::LibraryAppIds(), "startup"); }

} // namespace ac::achieve
