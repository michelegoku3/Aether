#include "pch.h"
#include "network/MrcFetch.h"

#include <array>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <deque>
#include <exception>
#include <mutex>
#include <string>
#include <string_view>
#include <unordered_set>

#include "core/Logger.h"
#include "core/Workers.h"
#include "network/ManifestFetch.h"
#include "network/MrcCache.h"
#include "network/RuntimeHttp.h"

namespace ac::mrcfetch {
namespace {

constexpr const char* kModule = "MrcFetch";
constexpr int kRequestTimeoutSec = 4;
constexpr int kCdnProbeTimeoutSec = 2;
constexpr const char* kManifestDexBaseUrl = "https://manifest.manifestdex.com/";
constexpr std::wstring_view kManifestDexUserAgent = L"ManifestDeX/1.0";
constexpr std::wstring_view kCdnProbeUserAgent = L"Valve/Steam HTTP Client 1.0";
constexpr std::array<std::string_view, 2> kCdnProbeHosts = {
    "cache1-fra1.steamcontent.com",
    "cache1-iad1.steamcontent.com",
};

struct PendingJob {
    std::uint32_t appId = 0;
    std::uint32_t depotId = 0;
    std::uint64_t gid = 0;
};

std::optional<std::uint64_t> FetchFromManifestDex(std::uint64_t gid) {
    const std::string url = std::string(kManifestDexBaseUrl) + std::to_string(gid);
    const auto start = std::chrono::steady_clock::now();
    const http::Response response = http::GetUnchecked(url, kRequestTimeoutSec, kManifestDexUserAgent);
    const auto elapsedMs =
        std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::steady_clock::now() - start).count();
    if (response.networkError || response.status != 200) {
        AC_LOG_INFO(kModule, "ManifestDeX miss for gid=%llu (network=%d HTTP=%d elapsed_ms=%lld).",
                    static_cast<unsigned long long>(gid), response.networkError ? 1 : 0, response.status,
                    static_cast<long long>(elapsedMs));
        return std::nullopt;
    }
    const auto parsed = mrccache::ParseMrcResponse(response.body);
    if (!parsed) {
        AC_LOG_WARN(kModule, "ManifestDeX returned unparseable body for gid=%llu (len=%zu elapsed_ms=%lld).",
                    static_cast<unsigned long long>(gid), response.body.size(), static_cast<long long>(elapsedMs));
    }
    return parsed;
}

// Sends a lightweight HEAD probe to a single Steam CDN host before handing a
// ManifestDeX MRC to Steam. Delivering even one stale MRC causes Steam to hit
// all ~30 content servers with 401 and blacklist its CDN pool for 300 seconds.
MrcProbeResult ValidateMrcOnCdn(std::uint32_t depotId, std::uint64_t gid, std::uint64_t mrc) {
    const std::string path =
        "/depot/" + std::to_string(depotId) + "/manifest/" + std::to_string(gid) + "/5/" + std::to_string(mrc);
    for (const std::string_view host : kCdnProbeHosts) {
        const std::string url = "https://" + std::string(host) + path;
        const auto start = std::chrono::steady_clock::now();
        const http::Response response = http::HeadUnchecked(url, kCdnProbeTimeoutSec, kCdnProbeUserAgent);
        const auto elapsedMs =
            std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::steady_clock::now() - start).count();
        if (!response.networkError && (response.status == 200 || response.status == 206)) {
            AC_LOG_DEBUG(kModule,
                         "CDN pre-check accepted MRC: host=%.*s HTTP=%d elapsed_ms=%lld depot=%u gid=%llu mrc=%llu.",
                         static_cast<int>(host.size()), host.data(), response.status, static_cast<long long>(elapsedMs),
                         depotId, static_cast<unsigned long long>(gid), static_cast<unsigned long long>(mrc));
            return MrcProbeResult::Valid;
        }
        if (!response.networkError && (response.status == 401 || response.status == 403)) {
            AC_LOG_WARN(kModule,
                        "CDN pre-check rejected MRC: host=%.*s HTTP=%d elapsed_ms=%lld depot=%u gid=%llu mrc=%llu.",
                        static_cast<int>(host.size()), host.data(), response.status, static_cast<long long>(elapsedMs),
                        depotId, static_cast<unsigned long long>(gid), static_cast<unsigned long long>(mrc));
            return MrcProbeResult::Rejected;
        }
        AC_LOG_DEBUG(kModule,
                     "CDN pre-check indeterminate: host=%.*s network=%d HTTP=%d elapsed_ms=%lld depot=%u gid=%llu.",
                     static_cast<int>(host.size()), host.data(), response.networkError ? 1 : 0, response.status,
                     static_cast<long long>(elapsedMs), depotId, static_cast<unsigned long long>(gid));
    }
    AC_LOG_DEBUG(kModule, "CDN pre-check inconclusive on all hosts for depot=%u gid=%llu; failing open.", depotId,
                 static_cast<unsigned long long>(gid));
    return MrcProbeResult::Indeterminate;
}

std::mutex s_mutex;
std::condition_variable s_cv;
std::condition_variable s_doneCv;
std::deque<PendingJob> s_queue;
std::unordered_set<std::uint64_t> s_escalating;
mrccache::MrcCache s_cache;
bool s_workerStarted = false;
std::optional<bool> s_fallbackAvailableOverride;
std::atomic<FetchFn> s_fetcher{&FetchFromManifestDex};
std::atomic<ValidateFn> s_validator{&ValidateMrcOnCdn};
std::atomic<EscalateFn> s_escalator{&manifestfetch::EnsureManifestAvailable};

bool IsFallbackAvailableLocked() {
    if (s_fallbackAvailableOverride.has_value())
        return *s_fallbackAvailableOverride;
    return manifestfetch::IsRemoteFallbackAvailable();
}

void MrcWorkerLoop(std::atomic<bool>& stop) {
    while (!stop.load()) {
        PendingJob job{};
        {
            std::unique_lock<std::mutex> lock(s_mutex);
            s_cv.wait_for(lock, std::chrono::milliseconds(100), [&] { return stop.load() || !s_queue.empty(); });
            if (stop.load()) {
                s_queue.clear();
                s_escalating.clear();
                s_workerStarted = false;
                lock.unlock();
                s_doneCv.notify_all();
                return;
            }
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

            const auto fetchStart = std::chrono::steady_clock::now();
            const FetchFn fetcher = s_fetcher.load();
            const std::optional<std::uint64_t> mrc = fetcher ? fetcher(job.gid) : std::nullopt;
            const auto elapsedMs =
                std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::steady_clock::now() - fetchStart)
                    .count();
            const auto now = mrccache::MrcCache::Clock::now();
            if (mrc && *mrc != 0) {
                bool knownRejected = false;
                {
                    std::lock_guard<std::mutex> lock(s_mutex);
                    knownRejected = s_cache.IsRejectedMrc(job.gid, *mrc);
                }
                if (!knownRejected) {
                    const ValidateFn validator = s_validator.load();
                    const MrcProbeResult probe =
                        validator ? validator(job.depotId, job.gid, *mrc) : MrcProbeResult::Indeterminate;
                    if (probe == MrcProbeResult::Rejected) {
                        mrccache::CompleteRejectedResult rej{};
                        {
                            std::lock_guard<std::mutex> lock(s_mutex);
                            rej = s_cache.CompleteRejected(job.gid, *mrc, mrccache::MrcCache::Clock::now(),
                                                           IsFallbackAvailableLocked());
                            s_escalating.insert(job.gid);
                        }
                        if (rej.circuitJustOpened) {
                            AC_LOG_WARN(kModule,
                                        "ManifestDeX circuit breaker opened for %lld s after %d consecutive CDN "
                                        "rejections (last gid=%llu).",
                                        static_cast<long long>(rej.circuitRemaining.count()),
                                        mrccache::MrcCache::kCircuitBreakerThreshold,
                                        static_cast<unsigned long long>(job.gid));
                        }
                        AC_LOG_WARN(kModule,
                                    "ManifestDeX MRC rejected by CDN pre-check: app=%u depot=%u gid=%llu mrc=%llu "
                                    "elapsed_ms=%lld; escalating to manifest fallback (consecutive_rejections=%d).",
                                    job.appId, job.depotId, static_cast<unsigned long long>(job.gid),
                                    static_cast<unsigned long long>(*mrc), static_cast<long long>(elapsedMs),
                                    rej.consecutiveRejections);
                        if (const EscalateFn escalateFn = s_escalator.load()) {
                            escalateFn(job.appId, job.depotId, job.gid);
                        }
                        {
                            std::lock_guard<std::mutex> lock(s_mutex);
                            s_escalating.erase(job.gid);
                        }
                        s_doneCv.notify_all();
                        continue;
                    }
                    if (probe == MrcProbeResult::Indeterminate) {
                        AC_LOG_DEBUG(kModule,
                                     "CDN pre-check indeterminate for app=%u depot=%u gid=%llu mrc=%llu; serving MRC.",
                                     job.appId, job.depotId, static_cast<unsigned long long>(job.gid),
                                     static_cast<unsigned long long>(*mrc));
                    }
                }
                mrccache::CompleteOutcome outcome = mrccache::CompleteOutcome::Invalid;
                {
                    std::lock_guard<std::mutex> lock(s_mutex);
                    outcome = s_cache.CompleteSuccess(job.gid, *mrc, mrccache::MrcCache::Clock::now(),
                                                      IsFallbackAvailableLocked());
                    if (outcome == mrccache::CompleteOutcome::RejectedDuplicate)
                        s_escalating.insert(job.gid);
                }
                if (outcome == mrccache::CompleteOutcome::Ready) {
                    s_doneCv.notify_all();
                    AC_LOG_INFO(kModule, "ManifestDeX MRC ready: app=%u depot=%u gid=%llu mrc=%llu elapsed_ms=%lld.",
                                job.appId, job.depotId, static_cast<unsigned long long>(job.gid),
                                static_cast<unsigned long long>(*mrc), static_cast<long long>(elapsedMs));
                } else {
                    AC_LOG_WARN(kModule,
                                "ManifestDeX returned previously rejected MRC (mrc=%llu) for app=%u depot=%u gid=%llu "
                                "elapsed_ms=%lld; escalating to manifest fallback.",
                                static_cast<unsigned long long>(*mrc), job.appId, job.depotId,
                                static_cast<unsigned long long>(job.gid), static_cast<long long>(elapsedMs));
                    if (const EscalateFn escalateFn = s_escalator.load()) {
                        escalateFn(job.appId, job.depotId, job.gid);
                    }
                    {
                        std::lock_guard<std::mutex> lock(s_mutex);
                        s_escalating.erase(job.gid);
                    }
                    s_doneCv.notify_all();
                }
            } else {
                {
                    std::lock_guard<std::mutex> lock(s_mutex);
                    s_cache.CompleteFailure(job.gid, now);
                    s_escalating.insert(job.gid);
                }
                AC_LOG_INFO(kModule,
                            "ManifestDeX miss for app=%u depot=%u gid=%llu (elapsed_ms=%lld); "
                            "escalating to manifest fallback.",
                            job.appId, job.depotId, static_cast<unsigned long long>(job.gid),
                            static_cast<long long>(elapsedMs));
                if (const EscalateFn escalateFn = s_escalator.load()) {
                    escalateFn(job.appId, job.depotId, job.gid);
                }
                {
                    std::lock_guard<std::mutex> lock(s_mutex);
                    s_escalating.erase(job.gid);
                }
                s_doneCv.notify_all();
            }
        } catch (const std::exception& e) {
            {
                std::lock_guard<std::mutex> lock(s_mutex);
                s_cache.CompleteFailure(job.gid, mrccache::MrcCache::Clock::now());
                s_escalating.erase(job.gid);
            }
            s_doneCv.notify_all();
            AC_LOG_ERROR(kModule, "sm=mrc_fetch event=worker_exception from=fetching to=failed gid=%llu err=%s",
                         static_cast<unsigned long long>(job.gid), e.what());
        } catch (...) {
            {
                std::lock_guard<std::mutex> lock(s_mutex);
                s_cache.CompleteFailure(job.gid, mrccache::MrcCache::Clock::now());
                s_escalating.erase(job.gid);
            }
            s_doneCv.notify_all();
            AC_LOG_ERROR(kModule, "sm=mrc_fetch event=worker_exception from=fetching to=failed gid=%llu err=unknown",
                         static_cast<unsigned long long>(job.gid));
        }
    }
    {
        std::lock_guard<std::mutex> lock(s_mutex);
        s_queue.clear();
        s_escalating.clear();
        s_workerStarted = false;
    }
    s_doneCv.notify_all();
}

} // namespace

void RequestOrEscalate(std::uint32_t appId, std::uint32_t depotId, std::uint64_t gid) {
    if (depotId == 0 || gid == 0)
        return;

    bool escalate = false;
    mrccache::SendResult result{};
    {
        std::lock_guard<std::mutex> lock(s_mutex);
        result = s_cache.EvaluateSend(gid, mrccache::MrcCache::Clock::now(), IsFallbackAvailableLocked());
        switch (result.decision) {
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

    if (result.circuitJustOpened) {
        AC_LOG_WARN(
            kModule,
            "ManifestDeX circuit breaker opened for %lld s after %d consecutive CDN rejections (last gid=%llu).",
            static_cast<long long>(result.circuitRemaining.count()), mrccache::MrcCache::kCircuitBreakerThreshold,
            static_cast<unsigned long long>(gid));
    }

    if (escalate) {
        switch (result.reason) {
        case mrccache::EscalationReason::RejectedMrc:
            AC_LOG_INFO(kModule,
                        "ManifestDeX MRC rejected by CDN (retry while not local): app=%u depot=%u gid=%llu "
                        "rejected_mrc=%llu; escalating to manifest fallback (consecutive_rejections=%d).",
                        appId, depotId, static_cast<unsigned long long>(gid),
                        static_cast<unsigned long long>(result.rejectedMrc), result.consecutiveRejections);
            break;
        case mrccache::EscalationReason::CircuitOpen:
            AC_LOG_INFO(kModule,
                        "ManifestDeX circuit breaker open (%lld s remaining): app=%u depot=%u gid=%llu; escalating "
                        "directly to manifest fallback.",
                        static_cast<long long>(result.circuitRemaining.count()), appId, depotId,
                        static_cast<unsigned long long>(gid));
            break;
        case mrccache::EscalationReason::NegativeCooldown:
            AC_LOG_DEBUG(kModule,
                         "ManifestDeX in negative cooldown: app=%u depot=%u gid=%llu; escalating to manifest fallback.",
                         appId, depotId, static_cast<unsigned long long>(gid));
            break;
        case mrccache::EscalationReason::InvalidGid:
        case mrccache::EscalationReason::None:
            break;
        }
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
    const auto waiting = [&] { return s_cache.IsFetching(gid) || s_escalating.contains(gid); };
    if (maxWait.count() <= 0 || !waiting())
        return std::nullopt;
    s_doneCv.wait_for(lock, maxWait, [&] { return !waiting(); });
    return s_cache.TryServe(gid, mrccache::MrcCache::Clock::now());
}

void Invalidate(std::uint64_t gid) {
    bool wasServed = false;
    {
        std::lock_guard<std::mutex> lock(s_mutex);
        wasServed = s_cache.Invalidate(gid);
    }
    if (wasServed) {
        AC_LOG_DEBUG(kModule, "ManifestDeX MRC confirmed local: gid=%llu; consecutive rejection counter reset.",
                     static_cast<unsigned long long>(gid));
    }
    s_doneCv.notify_all();
}

void SetFetcherForTest(FetchFn fn) { s_fetcher.store(fn ? fn : &FetchFromManifestDex); }

void SetValidatorForTest(ValidateFn fn) { s_validator.store(fn ? fn : &ValidateMrcOnCdn); }

void SetEscalatorForTest(EscalateFn fn) { s_escalator.store(fn ? fn : &manifestfetch::EnsureManifestAvailable); }

void SetFallbackAvailableForTest(std::optional<bool> available) {
    std::lock_guard<std::mutex> lock(s_mutex);
    s_fallbackAvailableOverride = available;
}

void ResetForTest() {
    s_fetcher.store(&FetchFromManifestDex);
    s_validator.store(&ValidateMrcOnCdn);
    s_escalator.store(&manifestfetch::EnsureManifestAvailable);
    std::lock_guard<std::mutex> lock(s_mutex);
    s_queue.clear();
    s_escalating.clear();
    s_cache.Clear();
    s_workerStarted = false;
    s_fallbackAvailableOverride = std::nullopt;
}

} // namespace ac::mrcfetch
