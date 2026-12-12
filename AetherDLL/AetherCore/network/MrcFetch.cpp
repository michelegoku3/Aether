#include "pch.h"
#include "network/MrcFetch.h"

#include <atomic>
#include <chrono>
#include <condition_variable>
#include <deque>
#include <exception>
#include <mutex>
#include <string>

#include "core/Logger.h"
#include "core/Workers.h"
#include "network/ManifestFetch.h"
#include "network/MrcCache.h"
#include "network/RuntimeHttp.h"

namespace ac::mrcfetch {
namespace {

constexpr const char* kModule = "MrcFetch";
constexpr int kRequestTimeoutSec = 4;
constexpr const char* kManifestDexBaseUrl = "https://manifest.manifestdex.com/";
constexpr std::wstring_view kManifestDexUserAgent = L"ManifestDeX/1.0";

struct PendingJob {
    std::uint32_t appId = 0;
    std::uint32_t depotId = 0;
    std::uint64_t gid = 0;
};

std::optional<std::uint64_t> FetchFromManifestDex(std::uint64_t gid) {
    const std::string url = std::string(kManifestDexBaseUrl) + std::to_string(gid);
    const http::Response response = http::GetUnchecked(url, kRequestTimeoutSec, kManifestDexUserAgent);
    if (response.networkError || response.status != 200) {
        AC_LOG_DEBUG(kModule, "ManifestDeX miss for gid=%llu (network=%d HTTP=%d).",
                     static_cast<unsigned long long>(gid), response.networkError ? 1 : 0, response.status);
        return std::nullopt;
    }
    const auto parsed = mrccache::ParseMrcResponse(response.body);
    if (!parsed) {
        AC_LOG_DEBUG(kModule, "ManifestDeX returned unparseable body for gid=%llu (len=%zu).",
                     static_cast<unsigned long long>(gid), response.body.size());
    }
    return parsed;
}

std::mutex s_mutex;
std::condition_variable s_cv;
std::condition_variable s_doneCv;
std::deque<PendingJob> s_queue;
mrccache::MrcCache s_cache;
bool s_workerStarted = false;
std::atomic<FetchFn> s_fetcher{&FetchFromManifestDex};
std::atomic<EscalateFn> s_escalator{&manifestfetch::EnsureManifestAvailable};

void MrcWorkerLoop(std::atomic<bool>& stop) {
    while (!stop.load()) {
        PendingJob job{};
        {
            std::unique_lock<std::mutex> lock(s_mutex);
            s_cv.wait_for(lock, std::chrono::milliseconds(100), [&] { return stop.load() || !s_queue.empty(); });
            if (stop.load())
                return;
            if (s_queue.empty())
                continue;
            job = s_queue.front();
            s_queue.pop_front();
        }

        try {
            if (manifestfetch::HasLocalManifest(job.gid, job.depotId)) {
                {
                    std::lock_guard<std::mutex> lock(s_mutex);
                    s_cache.Invalidate(job.gid);
                }
                s_doneCv.notify_all();
                continue;
            }

            const FetchFn fetcher = s_fetcher.load();
            const std::optional<std::uint64_t> mrc = fetcher ? fetcher(job.gid) : std::nullopt;
            const auto now = mrccache::MrcCache::Clock::now();
            if (mrc && *mrc != 0) {
                {
                    std::lock_guard<std::mutex> lock(s_mutex);
                    s_cache.CompleteSuccess(job.gid, *mrc, now);
                }
                s_doneCv.notify_all();
                AC_LOG_INFO(kModule, "ManifestDeX MRC ready: app=%u depot=%u gid=%llu.", job.appId, job.depotId,
                            static_cast<unsigned long long>(job.gid));
            } else {
                {
                    std::lock_guard<std::mutex> lock(s_mutex);
                    s_cache.CompleteFailure(job.gid, now);
                }
                s_doneCv.notify_all();
                AC_LOG_DEBUG(kModule, "ManifestDeX unavailable for depot=%u gid=%llu; escalating to manifest fallback.",
                             job.depotId, static_cast<unsigned long long>(job.gid));
                if (const EscalateFn escalateFn = s_escalator.load()) {
                    escalateFn(job.appId, job.depotId, job.gid);
                }
            }
        } catch (const std::exception& e) {
            AC_LOG_ERROR(kModule, "MRC worker failed: %s", e.what());
        } catch (...) {
            AC_LOG_ERROR(kModule, "MRC worker failed with unknown exception.");
        }
    }
}

} // namespace

void RequestOrEscalate(std::uint32_t appId, std::uint32_t depotId, std::uint64_t gid) {
    if (depotId == 0 || gid == 0)
        return;

    bool escalate = false;
    {
        std::lock_guard<std::mutex> lock(s_mutex);
        const auto decision = s_cache.OnSend(gid, mrccache::MrcCache::Clock::now());
        switch (decision) {
        case mrccache::SendDecision::StartFetch:
            s_queue.push_back(PendingJob{appId, depotId, gid});
            if (!s_workerStarted) {
                s_workerStarted = true;
                if (!workers::StartWorker("mrc_fetch", MrcWorkerLoop)) {
                    s_workerStarted = false;
                    s_queue.pop_back();
                    s_cache.CompleteFailure(gid, mrccache::MrcCache::Clock::now());
                    escalate = true;
                }
            }
            s_cv.notify_one();
            break;
        case mrccache::SendDecision::WaitInFlight:
        case mrccache::SendDecision::AlreadyReady:
            break;
        case mrccache::SendDecision::EscalateFallback:
            escalate = true;
            break;
        }
    }

    if (escalate) {
        if (const EscalateFn escalateFn = s_escalator.load()) {
            escalateFn(appId, depotId, gid);
        }
    }
}

std::optional<std::uint64_t> TryServe(std::uint64_t gid) {
    std::lock_guard<std::mutex> lock(s_mutex);
    return s_cache.TryServe(gid, mrccache::MrcCache::Clock::now());
}

std::optional<std::uint64_t> TryServeWithWait(std::uint64_t gid, std::chrono::milliseconds maxWait) {
    std::unique_lock<std::mutex> lock(s_mutex);
    if (const auto mrc = s_cache.TryServe(gid, mrccache::MrcCache::Clock::now()))
        return mrc;
    if (maxWait.count() <= 0 || !s_cache.IsFetching(gid))
        return std::nullopt;
    s_doneCv.wait_for(lock, maxWait, [&] { return !s_cache.IsFetching(gid); });
    return s_cache.TryServe(gid, mrccache::MrcCache::Clock::now());
}

void Invalidate(std::uint64_t gid) {
    {
        std::lock_guard<std::mutex> lock(s_mutex);
        s_cache.Invalidate(gid);
    }
    s_doneCv.notify_all();
}

void SetFetcherForTest(FetchFn fn) { s_fetcher.store(fn ? fn : &FetchFromManifestDex); }

void SetEscalatorForTest(EscalateFn fn) { s_escalator.store(fn ? fn : &manifestfetch::EnsureManifestAvailable); }

void ResetForTest() {
    s_fetcher.store(&FetchFromManifestDex);
    s_escalator.store(&manifestfetch::EnsureManifestAvailable);
    std::lock_guard<std::mutex> lock(s_mutex);
    s_queue.clear();
    s_cache.Clear();
}

} // namespace ac::mrcfetch
