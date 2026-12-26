#include "pch.h"

#include "core/AetherCoreState.h"
#include "core/Logger.h"
#include "core/Settings.h"
#include "core/Workers.h"
#include "hooks/wire/BackupIo.h"
#include "hooks/wire/ManifestBridgePolicy.h"
#include "hooks/wire/ManifestRestore.h"
#include "hooks/wire/UninstallCleanup.h"
#include "network/DepotCachePublisher.h"
#include "network/HubcapQuota.h"
#include "network/ManifestFetch.h"
#include "network/MrcCache.h"
#include "network/MrcFetch.h"
#include "network/RuntimeHttp.h"
#include "utils/RemoteInject.h"
#include "utils/WinFile.h"

#include <atomic>
#include <cctype>
#include <chrono>
#include <cstdio>
#include <filesystem>
#include <fstream>
#include <iostream>
#include <set>
#include <stdexcept>
#include <string>
#include <thread>
#include <utility>
#include <vector>

#define CHECK(expr)                                                                                    \
    do {                                                                                               \
        if (!(expr))                                                                                   \
            throw std::runtime_error("Check failed at line " + std::to_string(__LINE__) + ": " #expr); \
    } while (false)

namespace fs = std::filesystem;
using namespace std::chrono_literals;
namespace ManifestRestore = ac::hooks::ManifestRestore;

// Isolated Steam root + AetherData per fixture. Removed on destruction.
struct Fixture {
    fs::path dir = fs::temp_directory_path() /
                   ("aether-wire-" + std::to_string(std::chrono::steady_clock::now().time_since_epoch().count()));
    fs::path steam;
    fs::path luaDir;
    fs::path depotcache;
    fs::path deskData;

    Fixture() {
        static std::atomic<unsigned> seq{0};
        dir += "-" + std::to_string(seq.fetch_add(1));
        steam = dir / "Steam";
        luaDir = steam / "plug-in";
        depotcache = steam / "depotcache";
        deskData = dir / "AetherData";
        fs::create_directories(luaDir);
        fs::create_directories(depotcache);
        fs::create_directories(deskData);
        ac::g_state.steamInstallPath = steam.string();
        ac::g_state.luaDir = luaDir.string();
        ac::g_state.deskDataDir = deskData.string();
        const fs::path toml = dir / "aethercore.toml";
        {
            std::ofstream out(toml, std::ios::binary);
            out << "[manifest_cache]\nrestore_on_startup=true\n";
        }
        CHECK(ac::Settings::Initialize(toml.string()));
    }
    ~Fixture() {
        std::error_code ec;
        fs::remove_all(dir, ec);
    }

    void Write(const fs::path& path, const std::string& data) {
        std::ofstream out(path, std::ios::binary | std::ios::trunc);
        out.write(data.data(), static_cast<std::streamsize>(data.size()));
        CHECK(out.good());
    }
    std::string Read(const fs::path& path) {
        std::ifstream in(path, std::ios::binary);
        CHECK(in.is_open());
        return std::string((std::istreambuf_iterator<char>(in)), std::istreambuf_iterator<char>());
    }
    // Any staging residue left behind by a copy (should always be empty).
    std::vector<fs::path> StagingResidue() {
        std::vector<fs::path> out;
        std::error_code ec;
        for (auto it = fs::recursive_directory_iterator(deskData, ec); !ec && it != fs::recursive_directory_iterator();
             it.increment(ec)) {
            if (it->is_regular_file() && it->path().string().find(".aether-tmp") != std::string::npos)
                out.push_back(it->path());
        }
        return out;
    }
};

// W2 mechanism: staging names are unique per call and stay in the target dir.
void BridgeDecidesFromRequestAndLocalManifest() {
    using ac::hooks::manifestbridge::BridgeAction;
    using ac::hooks::manifestbridge::Decide;
    // Once Steam has already issued GetManifestRequestCode, a local manifest
    // must pass through (AccessDenied) rather than returning MRC = 0, so Steam
    // does not hit the CDN without an MRC and instead reads depotcache on the
    // next retry. A non-zero remote MRC satisfies a tracked request when no
    // local manifest exists; untracked replies always pass through untouched.
    CHECK(Decide(true, true, std::nullopt) == BridgeAction::PassThrough);
    CHECK(Decide(true, true, 123456789ull) == BridgeAction::PassThrough);
    CHECK(Decide(true, false, 123456789ull) == BridgeAction::SatisfyRemoteMrc);
    CHECK(Decide(true, false, 0ull) == BridgeAction::PassThrough);
    CHECK(Decide(true, false, std::nullopt) == BridgeAction::PassThrough);
    CHECK(Decide(false, true, 123456789ull) == BridgeAction::PassThrough);
    CHECK(Decide(false, false, 123456789ull) == BridgeAction::PassThrough);
    // An already-authorized Valve response must never be clobbered.
    CHECK(Decide(true, true, std::nullopt, true) == BridgeAction::PassThrough);
    CHECK(Decide(true, false, 123456789ull, true) == BridgeAction::PassThrough);
}

void DepotCachePublisherValidatesMagicAndPublishes() {
    namespace publisher = ac::manifestfetch::publisher;
    Fixture fx;
    const fs::path secondaryDir = fx.steam / "config" / "depotcache";
    fs::create_directories(secondaryDir);

    const std::string filename = "228982_6413394087650432851.manifest";
    const fs::path badPath = secondaryDir / "bad.manifest";
    fx.Write(badPath, "not-a-valid-steam-manifest");
    CHECK(!publisher::IsUsableManifestFile(badPath));

    // Valid Steam manifest header magic (0x71F617D0 LE) + 4-byte length.
    const std::string validBytes("\xD0\x17\xF6\x71\x00\x00\x00\x00", 8);
    const fs::path secondaryPath = secondaryDir / filename;
    fx.Write(secondaryPath, validBytes);
    CHECK(publisher::IsUsableManifestFile(secondaryPath));

    const auto published = publisher::Publish(secondaryPath, fx.steam, filename);
    CHECK(published.has_value());
    CHECK(*published == fx.depotcache / filename);
    CHECK(publisher::IsUsableManifestFile(*published));
}

void MrcParseValidation() {
    using ac::mrccache::ParseMrcResponse;
    CHECK(ParseMrcResponse("1234567890123456789") == 1234567890123456789ull);
    CHECK(ParseMrcResponse("  987654321\r\n") == 987654321ull);
    CHECK(!ParseMrcResponse("").has_value());
    CHECK(!ParseMrcResponse("   \n").has_value());
    CHECK(!ParseMrcResponse("0").has_value());
    CHECK(!ParseMrcResponse("123abc").has_value());
    CHECK(!ParseMrcResponse("{\"error\":\"not found\"}").has_value());
    CHECK(!ParseMrcResponse("99999999999999999999999999999").has_value());
}

void MrcCacheLifecycle() {
    using ac::mrccache::MrcCache;
    using ac::mrccache::SendDecision;
    using Clock = std::chrono::steady_clock;

    MrcCache cache;
    const auto t0 = Clock::now();
    constexpr std::uint64_t kGid = 5783041166523199015ull;

    // First send starts an async fetch; duplicate sends while in-flight dedup.
    CHECK(cache.OnSend(kGid, t0) == SendDecision::StartFetch);
    CHECK(cache.OnSend(kGid, t0 + 100ms) == SendDecision::WaitInFlight);
    CHECK(!cache.TryServe(kGid, t0 + 100ms).has_value());

    // Success makes the MRC immediately servable until kReadyTtl expires.
    cache.CompleteSuccess(kGid, 424242ull, t0 + 200ms);
    CHECK(cache.OnSend(kGid, t0 + 300ms) == SendDecision::AlreadyReady);

    // After ready TTL expiry on an unserved Ready entry, TryServe returns
    // nullopt and OnSend starts a fresh fetch.
    const auto afterTtl = t0 + MrcCache::kReadyTtl + 1s;
    CHECK(!cache.TryServe(kGid, afterTtl).has_value());
    CHECK(cache.OnSend(kGid, afterTtl) == SendDecision::StartFetch);

    // Failure enters negative cooldown and escalates to manifest fallback.
    cache.CompleteFailure(kGid, afterTtl + 50ms);
    CHECK(cache.OnSend(kGid, afterTtl + 5s) == SendDecision::EscalateFallback);
    CHECK(cache.OnSend(kGid, afterTtl + MrcCache::kNegativeTtl + 1s) == SendDecision::StartFetch);

    // A served entry stays servable only inside kReadyTtl.
    cache.CompleteSuccess(kGid, 535353ull, afterTtl + MrcCache::kNegativeTtl + 2s);
    CHECK(cache.TryServe(kGid, afterTtl + MrcCache::kNegativeTtl + 3s) == 535353ull);
}

void MrcCacheServedRejectionSurvivesTtl() {
    using ac::mrccache::EscalationReason;
    using ac::mrccache::MrcCache;
    using ac::mrccache::SendDecision;
    using Clock = std::chrono::steady_clock;

    MrcCache cache;
    const auto t0 = Clock::now();
    constexpr std::uint64_t kGid = 8149631470814031682ull;

    CHECK(cache.OnSend(kGid, t0) == SendDecision::StartFetch);
    cache.CompleteSuccess(kGid, 810374138209113006ull, t0 + 50ms);
    CHECK(cache.TryServe(kGid, t0 + 100ms) == 810374138209113006ull);

    // Even after kReadyTtl expires (e.g. Steam tried 30+ CDNs and backed off),
    // the served MRC is still inside kServedRejectionWindow so the retry must
    // count as a CDN rejection and escalate to Hubcap instead of re-fetching.
    const auto afterReadyTtl = t0 + MrcCache::kReadyTtl + 30s;
    const auto res = cache.EvaluateSend(kGid, afterReadyTtl);
    CHECK(res.decision == SendDecision::EscalateFallback);
    CHECK(res.reason == EscalationReason::RejectedMrc);
    CHECK(res.rejectedMrc == 810374138209113006ull);

    // Past kServedRejectionWindow, a brand-new attempt is allowed to query ManifestDeX again.
    const auto afterRejectionWindow = t0 + MrcCache::kServedRejectionWindow + 1s;
    CHECK(cache.OnSend(kGid, afterRejectionWindow) == SendDecision::StartFetch);
}

void MrcCacheDuplicateRejectedMrc() {
    using ac::mrccache::CompleteOutcome;
    using ac::mrccache::EscalationReason;
    using ac::mrccache::MrcCache;
    using ac::mrccache::SendDecision;
    using Clock = std::chrono::steady_clock;

    MrcCache cache;
    const auto t0 = Clock::now();
    constexpr std::uint64_t kGid = 7105302597459202220ull;
    constexpr std::uint64_t kStaleMrc = 6367118869097097771ull;
    constexpr std::uint64_t kFreshMrc = 4344780441404503002ull;

    CHECK(cache.OnSend(kGid, t0) == SendDecision::StartFetch);
    CHECK(cache.CompleteSuccess(kGid, kStaleMrc, t0 + 50ms) == CompleteOutcome::Ready);
    CHECK(cache.TryServe(kGid, t0 + 100ms) == kStaleMrc);

    // Steam retries without manifest -> rejected MRC recorded.
    const auto rej = cache.EvaluateSend(kGid, t0 + 5s);
    CHECK(rej.decision == SendDecision::EscalateFallback);
    CHECK(rej.reason == EscalationReason::RejectedMrc);
    CHECK(rej.rejectedMrc == kStaleMrc);

    // After negative cooldown, ManifestDeX returns the exact same stale MRC.
    // Duplicate guard must reject it immediately and keep escalating.
    const auto afterCooldown = t0 + 5s + MrcCache::kNegativeTtl + 1s;
    CHECK(cache.OnSend(kGid, afterCooldown) == SendDecision::StartFetch);
    CHECK(cache.CompleteSuccess(kGid, kStaleMrc, afterCooldown + 50ms) == CompleteOutcome::RejectedDuplicate);
    CHECK(!cache.TryServe(kGid, afterCooldown + 60ms).has_value());
    CHECK(cache.EvaluateSend(kGid, afterCooldown + 1s).decision == SendDecision::EscalateFallback);

    // Once ManifestDeX rotates to a new MRC after cooldown (with fallback
    // unavailable so the circuit breaker does not mask the rotation check), it is accepted.
    const auto afterSecondCooldown = afterCooldown + MrcCache::kNegativeTtl + 1s;
    CHECK(cache.OnSend(kGid, afterSecondCooldown, false) == SendDecision::StartFetch);
    CHECK(cache.CompleteSuccess(kGid, kFreshMrc, afterSecondCooldown + 50ms) == CompleteOutcome::Ready);
    CHECK(cache.TryServe(kGid, afterSecondCooldown + 60ms) == kFreshMrc);
}

void MrcCacheCircuitBreaker() {
    using ac::mrccache::EscalationReason;
    using ac::mrccache::MrcCache;
    using ac::mrccache::SendDecision;
    using Clock = std::chrono::steady_clock;

    MrcCache cache;
    const auto t0 = Clock::now();
    constexpr std::uint64_t kGid1 = 1001ull;
    constexpr std::uint64_t kGid2 = 1002ull;
    constexpr std::uint64_t kGid3 = 1003ull;
    constexpr std::uint64_t kGid4 = 1004ull;

    // Rejection #1 does not open the circuit yet.
    CHECK(cache.OnSend(kGid1, t0) == SendDecision::StartFetch);
    cache.CompleteSuccess(kGid1, 111ull, t0 + 10ms);
    CHECK(cache.TryServe(kGid1, t0 + 20ms) == 111ull);
    const auto r1 = cache.EvaluateSend(kGid1, t0 + 2s);
    CHECK(r1.decision == SendDecision::EscalateFallback);
    CHECK(r1.reason == EscalationReason::RejectedMrc);
    CHECK(!r1.circuitJustOpened);
    CHECK(r1.consecutiveRejections == 1);

    // Rejection #2 opens the circuit breaker for kCircuitBreakerCooldown.
    CHECK(cache.OnSend(kGid2, t0 + 3s) == SendDecision::StartFetch);
    cache.CompleteSuccess(kGid2, 222ull, t0 + 3010ms);
    CHECK(cache.TryServe(kGid2, t0 + 3020ms) == 222ull);
    const auto r2 = cache.EvaluateSend(kGid2, t0 + 5s);
    CHECK(r2.decision == SendDecision::EscalateFallback);
    CHECK(r2.reason == EscalationReason::RejectedMrc);
    CHECK(r2.circuitJustOpened);

    // New GID bypasses ManifestDeX while fallback is available and circuit is open.
    const auto r3 = cache.EvaluateSend(kGid3, t0 + 10s, true);
    CHECK(r3.decision == SendDecision::EscalateFallback);
    CHECK(r3.reason == EscalationReason::CircuitOpen);
    CHECK(r3.circuitRemaining.count() > 0);

    // When fallback is NOT available, circuit breaker does not block ManifestDeX.
    const auto r4 = cache.EvaluateSend(kGid4, t0 + 10s, false);
    CHECK(r4.decision == SendDecision::StartFetch);

    // After cooldown expires, new GIDs can query ManifestDeX again.
    const auto afterCircuit = t0 + 5s + MrcCache::kCircuitBreakerCooldown + 1s;
    CHECK(cache.EvaluateSend(kGid3, afterCircuit, true).decision == SendDecision::StartFetch);
}

void MrcCachePrecheckRejection() {
    using ac::mrccache::CompleteOutcome;
    using ac::mrccache::EscalationReason;
    using ac::mrccache::MrcCache;
    using ac::mrccache::SendDecision;
    using Clock = std::chrono::steady_clock;

    MrcCache cache;
    const auto t0 = Clock::now();
    constexpr std::uint64_t kGid1 = 101ull;
    constexpr std::uint64_t kGid2 = 102ull;
    constexpr std::uint64_t kGid3 = 103ull;
    constexpr std::uint64_t kGid4 = 104ull;

    // First pre-check rejection records rejectedMrc and negative cooldown, without opening circuit.
    CHECK(cache.EvaluateSend(kGid1, t0, true).decision == SendDecision::StartFetch);
    const auto r1 = cache.CompleteRejected(kGid1, 5555ull, t0 + 1s, true);
    CHECK(!r1.circuitJustOpened);
    CHECK(r1.consecutiveRejections == 1);
    CHECK(r1.circuitRemaining.count() == 0);
    CHECK(cache.IsRejectedMrc(kGid1, 5555ull));
    CHECK(!cache.IsRejectedMrc(kGid1, 6666ull));

    const auto send1 = cache.EvaluateSend(kGid1, t0 + 2s, true);
    CHECK(send1.decision == SendDecision::EscalateFallback);
    CHECK(send1.reason == EscalationReason::NegativeCooldown);

    // Second pre-check rejection opens the circuit breaker when fallback is available.
    CHECK(cache.EvaluateSend(kGid2, t0 + 2s, true).decision == SendDecision::StartFetch);
    const auto r2 = cache.CompleteRejected(kGid2, 7777ull, t0 + 3s, true);
    CHECK(r2.circuitJustOpened);
    CHECK(r2.consecutiveRejections == 0);
    CHECK(r2.circuitRemaining == MrcCache::kCircuitBreakerCooldown);

    // After negative cooldown, returning the same rejected MRC reports RejectedDuplicate.
    CHECK(cache.CompleteSuccess(kGid1, 5555ull, t0 + 70s) == CompleteOutcome::RejectedDuplicate);

    // When fallback is unavailable, two consecutive pre-check rejections do not open the circuit breaker.
    MrcCache noFallback;
    CHECK(noFallback.EvaluateSend(kGid3, t0, false).decision == SendDecision::StartFetch);
    const auto nf1 = noFallback.CompleteRejected(kGid3, 8888ull, t0 + 1s, false);
    CHECK(!nf1.circuitJustOpened);
    CHECK(nf1.consecutiveRejections == 0);
    CHECK(noFallback.EvaluateSend(kGid4, t0 + 2s, false).decision == SendDecision::StartFetch);
    const auto nf2 = noFallback.CompleteRejected(kGid4, 9999ull, t0 + 3s, false);
    CHECK(!nf2.circuitJustOpened);
    CHECK(nf2.circuitRemaining.count() == 0);

    // Same invariant when fallback is unavailable during served-retry and duplicate-rejected MRC paths.
    MrcCache noFallbackServed;
    CHECK(noFallbackServed.EvaluateSend(kGid1, t0, false).decision == SendDecision::StartFetch);
    CHECK(noFallbackServed.CompleteSuccess(kGid1, 1111ull, t0 + 10ms, false) == CompleteOutcome::Ready);
    CHECK(noFallbackServed.TryServe(kGid1, t0 + 20ms) == 1111ull);
    const auto nfServed1 = noFallbackServed.EvaluateSend(kGid1, t0 + 1s, false);
    CHECK(!nfServed1.circuitJustOpened);
    CHECK(nfServed1.consecutiveRejections == 0);
    CHECK(noFallbackServed.CompleteSuccess(kGid1, 1111ull, t0 + 70s, false) == CompleteOutcome::RejectedDuplicate);
    CHECK(noFallbackServed.EvaluateSend(kGid2, t0 + 71s, false).decision == SendDecision::StartFetch);
}

void MrcCacheRetryEscalation() {
    using ac::mrccache::MrcCache;
    using ac::mrccache::SendDecision;
    using Clock = std::chrono::steady_clock;

    MrcCache cache;
    const auto t0 = Clock::now();
    constexpr std::uint64_t kGid = 998877665544332211ull;

    CHECK(cache.OnSend(kGid, t0) == SendDecision::StartFetch);
    cache.CompleteSuccess(kGid, 777777ull, t0 + 50ms);
    // Served once to Steam.
    CHECK(cache.TryServe(kGid, t0 + 100ms) == 777777ull);

    // Steam came back asking for an MRC for the exact same GID shortly after
    // without having saved the manifest locally -> CDN rejected the MRC.
    // Cache must invalidate it and escalate to the manifest fallback.
    CHECK(cache.OnSend(kGid, t0 + 2s) == SendDecision::EscalateFallback);
    CHECK(!cache.TryServe(kGid, t0 + 2s).has_value());
}

void MrcFetchAsyncRoundtrip() {
    Fixture f;
    static std::atomic<int> s_calls{0};
    static std::atomic<int> s_escalations{0};
    s_calls.store(0);
    s_escalations.store(0);
    ac::mrcfetch::ResetForTest();
    ac::mrcfetch::SetFetcherForTest([](std::uint64_t gid) -> std::optional<std::uint64_t> {
        s_calls.fetch_add(1);
        return gid == 1122334455667788ull ? std::optional<std::uint64_t>{555666777ull} : std::nullopt;
    });
    ac::mrcfetch::SetValidatorForTest(
        [](std::uint32_t, std::uint64_t, std::uint64_t) { return ac::mrcfetch::MrcProbeResult::Valid; });
    ac::mrcfetch::SetEscalatorForTest([](std::uint32_t, std::uint32_t, std::uint64_t) { s_escalations.fetch_add(1); });

    ac::mrcfetch::RequestOrEscalate(4000, 4000, 1122334455667788ull);
    const auto served = ac::mrcfetch::TryServeWithWait(1122334455667788ull, 1000ms);
    CHECK(served == 555666777ull);
    CHECK(s_calls.load() == 1);
    CHECK(s_escalations.load() == 0);

    // Retry while still not local invalidates the served MRC and escalates.
    ac::mrcfetch::RequestOrEscalate(4000, 4000, 1122334455667788ull);
    CHECK(!ac::mrcfetch::TryServe(1122334455667788ull).has_value());
    CHECK(s_escalations.load() == 1);

    // A miss on ManifestDeX escalates to manifest fallback on the worker.
    ac::mrcfetch::RequestOrEscalate(4000, 4000, 9999999999999999ull);
    for (int i = 0; i < 100 && s_escalations.load() < 2; ++i) {
        std::this_thread::sleep_for(10ms);
    }
    CHECK(s_escalations.load() == 2);

    ac::workers::Shutdown();
    ac::mrcfetch::ResetForTest();
}

std::string BuildMinimalManifest(std::uint32_t depotId, std::uint64_t gid) {
    auto appendU32Le = [](std::string& out, std::uint32_t value) {
        for (int i = 0; i < 4; ++i)
            out.push_back(static_cast<char>((value >> (i * 8)) & 0xFFu));
    };
    auto appendVarint = [](std::string& out, std::uint64_t value) {
        do {
            unsigned char byte = static_cast<unsigned char>(value & 0x7Fu);
            value >>= 7;
            if (value != 0)
                byte |= 0x80u;
            out.push_back(static_cast<char>(byte));
        } while (value != 0);
    };

    std::string metadata;
    metadata.push_back(static_cast<char>(0x08u)); // field 1 (depot_id), varint
    appendVarint(metadata, depotId);
    metadata.push_back(static_cast<char>(0x10u)); // field 2 (gid_manifest), varint
    appendVarint(metadata, gid);

    std::string out;
    appendU32Le(out, 0x71F617D0u); // payload magic
    appendU32Le(out, 0u);          // empty payload
    appendU32Le(out, 0x1F4812BEu); // metadata magic
    appendU32Le(out, static_cast<std::uint32_t>(metadata.size()));
    out.append(metadata);
    return out;
}

void ProactiveManifestWait() {
    Fixture f;
    ac::manifestfetch::ResetForTest();
    ac::manifestfetch::SetPublicMirrorFetcherForTest(
        [](std::uint32_t, std::uint64_t) { return ac::http::Response{false, 404, "not archived"}; });
    constexpr std::uint32_t kAppId = 108600u;
    constexpr std::uint32_t kDepotId = 108600u;
    constexpr std::uint64_t kMissingGid = 777000111222333444ull;
    constexpr std::uint64_t kPresentGid = 777000111222333555ull;

    // Nothing queued and missing on disk -> returns false promptly.
    const auto t0 = std::chrono::steady_clock::now();
    CHECK(!ac::manifestfetch::WaitForProactiveManifest(kAppId, kDepotId, kMissingGid, 1000ms));
    const auto elapsedMiss =
        std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::steady_clock::now() - t0);
    CHECK(elapsedMiss < 250ms);

    // Already present in depotcache -> returns true promptly.
    f.Write(f.depotcache / "108600_777000111222333555.manifest", std::string("\xD0\x17\xF6\x71\x01\x02\x03\x04", 8));
    CHECK(ac::manifestfetch::WaitForProactiveManifest(kAppId, kDepotId, kPresentGid, 1000ms));

    // Queued proactive fetch with mirror miss and no Hubcap key fails fast on
    // the worker and wakes the waiter well before the full timeout.
    ac::manifestfetch::EnsureManifestAvailable(kAppId, kDepotId, kMissingGid);
    const auto t1 = std::chrono::steady_clock::now();
    CHECK(!ac::manifestfetch::WaitForProactiveManifest(kAppId, kDepotId, kMissingGid, 2000ms));
    const auto elapsedWake =
        std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::steady_clock::now() - t1);
    CHECK(elapsedWake < 1000ms);

    ac::workers::Shutdown();
    ac::manifestfetch::ResetForTest();
}

void ProactiveManifestLuaToolsMirror() {
    Fixture f;
    ac::manifestfetch::ResetForTest();
    ac::g_state.hubcapKeyState.store(0);

    constexpr std::uint32_t kAppId = 108600u;
    constexpr std::uint32_t kDepotId = 108600u;
    constexpr std::uint64_t kHitGid = 888000111222333001ull;
    constexpr std::uint64_t kWrongGid = 888000111222333002ull;
    constexpr std::uint64_t kMissGid = 888000111222333003ull;
    constexpr std::uint64_t kBlockedGid = 888000111222333004ull;
    constexpr std::uint64_t kSkippedGid = 888000111222333005ull;

    static std::atomic<int> s_calls{0};
    s_calls.store(0);

    // Scenario A: 200 valid manifest -> installed into depotcache, no Hubcap key needed.
    ac::manifestfetch::SetPublicMirrorFetcherForTest([](std::uint32_t depotId, std::uint64_t gid) {
        s_calls.fetch_add(1);
        return ac::http::Response{false, 200, BuildMinimalManifest(depotId, gid)};
    });
    ac::manifestfetch::EnsureManifestAvailable(kAppId, kDepotId, kHitGid);
    CHECK(ac::manifestfetch::WaitForProactiveManifest(kAppId, kDepotId, kHitGid, 2000ms));
    CHECK(ac::manifestfetch::HasLocalManifest(kHitGid, kDepotId));
    CHECK(fs::exists(f.depotcache / "108600_888000111222333001.manifest"));
    CHECK(s_calls.load() == 1);

    // Scenario B: 200 identity mismatch -> rejected, not installed.
    ac::manifestfetch::SetPublicMirrorFetcherForTest([](std::uint32_t depotId, std::uint64_t) {
        s_calls.fetch_add(1);
        return ac::http::Response{false, 200, BuildMinimalManifest(depotId, kHitGid)};
    });
    ac::manifestfetch::EnsureManifestAvailable(kAppId, kDepotId, kWrongGid);
    CHECK(!ac::manifestfetch::WaitForProactiveManifest(kAppId, kDepotId, kWrongGid, 2000ms));
    CHECK(!ac::manifestfetch::HasLocalManifest(kWrongGid, kDepotId));

    // Scenario C: 404 healthy miss -> does NOT trip mirror cooldown.
    ac::manifestfetch::SetPublicMirrorFetcherForTest([](std::uint32_t, std::uint64_t) {
        s_calls.fetch_add(1);
        return ac::http::Response{false, 404, "not archived"};
    });
    ac::manifestfetch::EnsureManifestAvailable(kAppId, kDepotId, kMissGid);
    CHECK(!ac::manifestfetch::WaitForProactiveManifest(kAppId, kDepotId, kMissGid, 2000ms));
    CHECK(ac::manifestfetch::IsRemoteFallbackAvailable());

    // Scenario D: 403 trips cooldown -> skipped on next GID, fallback unavailable without Hubcap key.
    ac::manifestfetch::SetPublicMirrorFetcherForTest([](std::uint32_t, std::uint64_t) {
        s_calls.fetch_add(1);
        return ac::http::Response{false, 403, "Forbidden"};
    });
    ac::manifestfetch::EnsureManifestAvailable(kAppId, kDepotId, kBlockedGid);
    CHECK(!ac::manifestfetch::WaitForProactiveManifest(kAppId, kDepotId, kBlockedGid, 2000ms));
    CHECK(!ac::manifestfetch::IsRemoteFallbackAvailable());

    const int callsBeforeSkip = s_calls.load();
    ac::manifestfetch::EnsureManifestAvailable(kAppId, kDepotId, kSkippedGid);
    CHECK(!ac::manifestfetch::WaitForProactiveManifest(kAppId, kDepotId, kSkippedGid, 2000ms));
    CHECK(s_calls.load() == callsBeforeSkip);

    // Active Hubcap key restores fallback availability even while mirror is cooling down.
    ac::g_state.hubcapKeyState.store(1); // hubcapkey::State::Active
    CHECK(ac::manifestfetch::IsRemoteFallbackAvailable());

    ac::workers::Shutdown();
    ac::manifestfetch::ResetForTest();
    ac::g_state.hubcapKeyState.store(0);
}

void MrcFetchCircuitUsesPublicMirrorWithoutHubcap() {
    Fixture f;
    ac::mrcfetch::ResetForTest();
    ac::manifestfetch::ResetForTest();
    ac::g_state.hubcapKeyState.store(0); // no Hubcap key

    constexpr std::uint32_t kAppId = 108600u;
    constexpr std::uint32_t kDepotId = 108600u;
    constexpr std::uint64_t kGid1 = 999000111222333001ull;
    constexpr std::uint64_t kGid2 = 999000111222333002ull;
    constexpr std::uint64_t kGid3 = 999000111222333003ull;

    static std::atomic<int> s_fetchCalls{0};
    static std::atomic<int> s_escalations{0};
    s_fetchCalls.store(0);
    s_escalations.store(0);

    ac::mrcfetch::SetFetcherForTest([](std::uint64_t gid) -> std::optional<std::uint64_t> {
        s_fetchCalls.fetch_add(1);
        return gid + 100ull;
    });
    ac::mrcfetch::SetValidatorForTest(
        [](std::uint32_t, std::uint64_t, std::uint64_t) { return ac::mrcfetch::MrcProbeResult::Valid; });
    ac::mrcfetch::SetEscalatorForTest([](std::uint32_t, std::uint32_t, std::uint64_t) { s_escalations.fetch_add(1); });

    // Rejection 1
    ac::mrcfetch::RequestOrEscalate(kAppId, kDepotId, kGid1);
    CHECK(ac::mrcfetch::TryServeWithWait(kGid1, 1000ms) == std::optional<std::uint64_t>{kGid1 + 100ull});
    ac::mrcfetch::RequestOrEscalate(kAppId, kDepotId, kGid1);
    CHECK(s_escalations.load() == 1);

    // Rejection 2 -> opens circuit breaker because public mirror fallback is available
    ac::mrcfetch::RequestOrEscalate(kAppId, kDepotId, kGid2);
    CHECK(ac::mrcfetch::TryServeWithWait(kGid2, 1000ms) == std::optional<std::uint64_t>{kGid2 + 100ull});
    ac::mrcfetch::RequestOrEscalate(kAppId, kDepotId, kGid2);
    CHECK(s_escalations.load() == 2);
    CHECK(s_fetchCalls.load() == 2);

    // GID3 must escalate directly without querying ManifestDeX.
    ac::mrcfetch::RequestOrEscalate(kAppId, kDepotId, kGid3);
    CHECK(s_fetchCalls.load() == 2);
    CHECK(s_escalations.load() == 3);

    ac::workers::Shutdown();
    ac::mrcfetch::ResetForTest();
    ac::manifestfetch::ResetForTest();
}

void MrcFetchPrecheckRejectsStaleMrc() {
    Fixture f;
    static std::atomic<int> s_fetchCalls{0};
    static std::atomic<int> s_escalations{0};
    static std::atomic<bool> s_escalated7001BeforeWake{false};
    s_fetchCalls.store(0);
    s_escalations.store(0);
    s_escalated7001BeforeWake.store(false);

    ac::mrcfetch::ResetForTest();
    ac::mrcfetch::SetFallbackAvailableForTest(true);
    ac::mrcfetch::SetFetcherForTest([](std::uint64_t gid) -> std::optional<std::uint64_t> {
        s_fetchCalls.fetch_add(1);
        if (gid == 7001ull)
            return 11111ull;
        if (gid == 7002ull)
            return 22222ull;
        return 33333ull;
    });
    ac::mrcfetch::SetValidatorForTest(
        [](std::uint32_t, std::uint64_t, std::uint64_t) { return ac::mrcfetch::MrcProbeResult::Rejected; });
    ac::mrcfetch::SetEscalatorForTest([](std::uint32_t, std::uint32_t, std::uint64_t gid) {
        if (gid == 7001ull)
            s_escalated7001BeforeWake.store(true);
        s_escalations.fetch_add(1);
    });

    // Rejection #1: stale MRC is never served and escalation runs before wakeup.
    ac::mrcfetch::RequestOrEscalate(108600u, 108600u, 7001ull);
    CHECK(!ac::mrcfetch::TryServeWithWait(7001ull, 2000ms).has_value());
    CHECK(s_escalated7001BeforeWake.load());
    CHECK(s_escalations.load() == 1);
    CHECK(s_fetchCalls.load() == 1);

    // Rejection #2: opens circuit breaker.
    ac::mrcfetch::RequestOrEscalate(108600u, 108600u, 7002ull);
    CHECK(!ac::mrcfetch::TryServeWithWait(7002ull, 2000ms).has_value());
    CHECK(s_escalations.load() == 2);
    CHECK(s_fetchCalls.load() == 2);

    // Circuit open: GID 7003 escalates directly without querying ManifestDeX.
    ac::mrcfetch::RequestOrEscalate(108600u, 108600u, 7003ull);
    CHECK(s_fetchCalls.load() == 2);
    CHECK(s_escalations.load() == 3);

    ac::workers::Shutdown();
    ac::mrcfetch::ResetForTest();
}

void MrcFetchPrecheckIndeterminateFailsOpen() {
    Fixture f;
    static std::atomic<int> s_escalations{0};
    s_escalations.store(0);

    ac::mrcfetch::ResetForTest();
    ac::mrcfetch::SetFallbackAvailableForTest(true);
    ac::mrcfetch::SetFetcherForTest([](std::uint64_t) -> std::optional<std::uint64_t> { return 33333ull; });
    ac::mrcfetch::SetValidatorForTest(
        [](std::uint32_t, std::uint64_t, std::uint64_t) { return ac::mrcfetch::MrcProbeResult::Indeterminate; });
    ac::mrcfetch::SetEscalatorForTest([](std::uint32_t, std::uint32_t, std::uint64_t) { s_escalations.fetch_add(1); });

    ac::mrcfetch::RequestOrEscalate(108600u, 108600u, 7004ull);
    CHECK(ac::mrcfetch::TryServeWithWait(7004ull, 2000ms) == std::optional<std::uint64_t>{33333ull});
    CHECK(s_escalations.load() == 0);

    ac::workers::Shutdown();
    ac::mrcfetch::ResetForTest();
}

void MrcFetchEscalatesBeforeWakeupAndCircuit() {
    Fixture f;
    static std::atomic<int> s_calls{0};
    static std::atomic<int> s_escalations{0};
    static std::atomic<bool> s_escalatedBeforeWake{false};
    s_calls.store(0);
    s_escalations.store(0);
    s_escalatedBeforeWake.store(false);

    ac::mrcfetch::ResetForTest();
    ac::mrcfetch::SetFetcherForTest([](std::uint64_t gid) -> std::optional<std::uint64_t> {
        s_calls.fetch_add(1);
        std::this_thread::sleep_for(30ms);
        if (gid == 50001ull)
            return std::nullopt;
        return 900000ull + gid;
    });
    ac::mrcfetch::SetValidatorForTest(
        [](std::uint32_t, std::uint64_t, std::uint64_t) { return ac::mrcfetch::MrcProbeResult::Valid; });
    ac::mrcfetch::SetEscalatorForTest([](std::uint32_t, std::uint32_t, std::uint64_t gid) {
        if (gid == 50001ull)
            s_escalatedBeforeWake.store(true);
        s_escalations.fetch_add(1);
    });

    // Miss on ManifestDeX must invoke escalateFn BEFORE TryServeWithWait wakes up.
    ac::mrcfetch::RequestOrEscalate(108600, 108600, 50001ull);
    CHECK(!ac::mrcfetch::TryServeWithWait(50001ull, 1000ms).has_value());
    CHECK(s_escalatedBeforeWake.load());
    CHECK(s_escalations.load() == 1);

    // Trigger 2 consecutive CDN rejections with fallback enabled -> opens circuit breaker.
    ac::mrcfetch::SetFallbackAvailableForTest(true);
    ac::mrcfetch::RequestOrEscalate(108600, 108600, 50002ull);
    CHECK(ac::mrcfetch::TryServeWithWait(50002ull, 1000ms) == 950002ull);
    ac::mrcfetch::RequestOrEscalate(108600, 108600, 50002ull); // rejection #1

    ac::mrcfetch::RequestOrEscalate(108600, 108600, 50003ull);
    CHECK(ac::mrcfetch::TryServeWithWait(50003ull, 1000ms) == 950003ull);
    ac::mrcfetch::RequestOrEscalate(108600, 108600, 50003ull); // rejection #2 -> circuit open

    const int callsBeforeCircuit = s_calls.load();
    const int escalationsBeforeCircuit = s_escalations.load();

    // New GID bypasses ManifestDeX completely while fallback is available.
    ac::mrcfetch::RequestOrEscalate(108600, 108600, 50004ull);
    CHECK(s_calls.load() == callsBeforeCircuit);
    CHECK(s_escalations.load() == escalationsBeforeCircuit + 1);

    // With fallback unavailable, a new GID still queries ManifestDeX.
    ac::mrcfetch::SetFallbackAvailableForTest(false);
    ac::mrcfetch::RequestOrEscalate(108600, 108600, 50005ull);
    CHECK(ac::mrcfetch::TryServeWithWait(50005ull, 1000ms) == 950005ull);
    CHECK(s_calls.load() == callsBeforeCircuit + 1);

    ac::workers::Shutdown();
    ac::mrcfetch::ResetForTest();
}

void BridgeCorrelatesJobs() {
    using ac::hooks::manifestbridge::RequestTable;
    RequestTable table;
    table.Record(7, {2369390, 2369391, 5783041166523199015ull});
    const auto request = table.Take(7);
    CHECK(request.has_value());
    CHECK(request->appId == 2369390u);
    CHECK(request->depotId == 2369391u);
    CHECK(request->gid == 5783041166523199015ull);
    // Consumed on the response: a duplicate reply cannot reuse the entry.
    CHECK(!table.Take(7).has_value());
    CHECK(!table.Take(8).has_value());
}

void BridgeJobTableIsBounded() {
    using ac::hooks::manifestbridge::RequestTable;
    RequestTable table;
    for (std::uint64_t job = 1; job <= 300; ++job)
        table.Record(job, {1, 2, job});
    CHECK(table.Size() == RequestTable::kMaxEntries);
    CHECK(!table.Take(1).has_value());  // oldest evicted
    CHECK(table.Take(300).has_value()); // newest kept
}

void StagingUnique() {
    const std::string dest = "C:\\fakeroot\\backup\\100_200.manifest";
    std::set<std::string> seen;
    for (int i = 0; i < 2000; ++i) {
        const std::string tmp = ac::backup::io::UniqueStagingPath(dest);
        CHECK(seen.insert(tmp).second);                                     // never repeats, even back-to-back
        CHECK(fs::path(tmp).parent_path() == fs::path(dest).parent_path()); // same volume
        CHECK(tmp.find(".aether-tmp-") != std::string::npos);
    }
}

// W1: size verification names the failing side instead of masking it.
void SizeVerify() {
    Fixture f;
    const fs::path present = f.dir / "present.bin";
    const fs::path missing = f.dir / "missing.bin";
    f.Write(present, "0123456789");

    const auto bothMissing = ac::backup::io::VerifySameSize(missing.string(), missing.string());
    CHECK(!bothMissing.ok);
    CHECK(!bothMissing.srcError.empty() && !bothMissing.dstError.empty());

    const auto same = ac::backup::io::VerifySameSize(present.string(), present.string());
    CHECK(same.ok);
    CHECK(same.srcError.empty() && same.dstError.empty());

    const auto dstMissing = ac::backup::io::VerifySameSize(present.string(), missing.string());
    CHECK(!dstMissing.ok);
    CHECK(dstMissing.srcError.empty() && !dstMissing.dstError.empty());

    const auto srcMissing = ac::backup::io::VerifySameSize(missing.string(), present.string());
    CHECK(!srcMissing.ok);
    CHECK(!srcMissing.srcError.empty() && srcMissing.dstError.empty());
}

// Shared copy contract rules 2/3/4 (+W8 commented pins) through the public
// post-generation entry point.
void BackupRules() {
    Fixture f;
    const std::string payload = "MANIFEST-PAYLOAD-100-200";
    f.Write(f.depotcache / "100_200.manifest", payload);
    f.Write(f.depotcache / "999_888.manifest", "UNREFERENCED");
    // Active pin + commented pin (contract: both count as references).
    f.Write(f.luaDir / "480.lua", "setManifestid(100,\"200\")\n");
    f.Write(f.luaDir / "481.lua", "--setManifestid(100,\"200\")\n");

    ManifestRestore::BackupManifestAfterGeneration(100, 200);
    const fs::path dst480 = f.deskData / "backup" / "480" / "lua" / "100_200.manifest";
    const fs::path dst481 = f.deskData / "backup" / "481" / "lua" / "100_200.manifest";
    CHECK(f.Read(dst480) == payload); // rule 4: copied and byte-identical
    CHECK(f.Read(dst481) == payload); // commented pin counts as a reference
    CHECK(!fs::exists(f.deskData / "backup" / "480" / "lua" / "999_888.manifest")); // unreferenced: never copied
    CHECK(f.StagingResidue().empty());

    // Rule 2: a non-empty destination is never overwritten, even by different bytes.
    f.Write(dst480, "DIFFERENT-NON-EMPTY");
    ManifestRestore::BackupManifestAfterGeneration(100, 200);
    CHECK(f.Read(dst480) == "DIFFERENT-NON-EMPTY");

    // Rule 3: a 0-byte placeholder is replaced with the real bytes.
    f.Write(dst481, "");
    CHECK(fs::file_size(dst481) == 0);
    ManifestRestore::BackupManifestAfterGeneration(100, 200);
    CHECK(f.Read(dst481) == payload);
    CHECK(f.StagingResidue().empty());
}

// A stale bridge pointer clears the only shared snapshot, so every AetherData
// writer answers "" and creates nothing: no AetherData tree may reappear at the
// abandoned location.
void BackupUnavailable() {
    Fixture f;
    std::error_code ec;
    fs::remove_all(f.deskData, ec);
    ac::g_state.deskDataDir.clear();

    CHECK(ac::backup::io::CachedDeskDataDir().empty());
    CHECK(ac::backup::io::BackupDirForApp(480).empty());
    CHECK(ac::backup::io::BackupPlaytimeDir().empty());
    CHECK(!fs::exists(f.deskData));
}

// B1: a present-but-unreadable quota file refuses generation (fail closed)
// and preserves a .corrupt copy; a missing file starts fresh (allowed).
void QuotaCorrupt() {
    Fixture f;
    const fs::path stateDir = f.deskData / "state";
    std::error_code ec;
    fs::create_directories(stateDir, ec);
    const fs::path quota = stateDir / "hubcap_generation_quota.json";

    f.Write(quota, "not-json{{{");
    CHECK(!ac::hubcapquota::TryReserveGameGeneration());
    bool corruptKept = false;
    for (auto it = fs::directory_iterator(stateDir, ec); !ec && it != fs::directory_iterator(); it.increment(ec)) {
        if (it->path().string().find(".corrupt-") != std::string::npos)
            corruptKept = true;
    }
    CHECK(corruptKept);

    fs::remove(quota, ec);
    for (auto it = fs::directory_iterator(stateDir, ec); !ec && it != fs::directory_iterator(); it.increment(ec)) {
        if (it->path().string().find(".corrupt-") != std::string::npos)
            fs::remove(it->path(), ec);
    }
    std::string reservedDay;
    CHECK(ac::hubcapquota::TryReserveGameGeneration(&reservedDay));
    CHECK(!reservedDay.empty());
    // Releasing a reservation from a previous EST day must NOT decrement today's usage.
    ac::hubcapquota::ReleaseGameGeneration("2000-01-01");
    {
        std::ifstream in(quota);
        std::string content((std::istreambuf_iterator<char>(in)), std::istreambuf_iterator<char>());
        CHECK(content.find("\"game_used\":1") != std::string::npos);
    }
    ac::hubcapquota::ReleaseGameGeneration(reservedDay);
    {
        std::ifstream in(quota);
        std::string content((std::istreambuf_iterator<char>(in)), std::istreambuf_iterator<char>());
        CHECK(content.find("\"game_used\":0") != std::string::npos);
    }
}

// F4: the inverted backup index serves lookups without per-miss walks.
// A manifest present only in backup/<app>/lua is found, published into
// depotcache, and served from the memo afterwards.
void ManifestIndexBackupHit() {
    Fixture f;
    const std::string payload("\xD0\x17\xF6\x71\x00\x00\x00\x00INDEXED-MANIFEST", 24);
    const fs::path appLua = f.deskData / "backup" / "9" / "lua";
    std::error_code ec;
    fs::create_directories(appLua, ec);
    f.Write(appLua / "100_200.manifest", payload);

    CHECK(ac::manifestfetch::HasLocalManifest(200, 100));
    CHECK(f.Read(f.depotcache / "100_200.manifest") == payload);
    CHECK(ac::manifestfetch::HasLocalManifest(200, 100));                // memo positive, re-verified
    CHECK(ac::manifestfetch::HasLocalManifest(999999, 888888) == false); // negative, no walk storm
}

// B5: restore publishes byte-identical copies and replaces 0-byte
// placeholders; a non-empty destination is never touched (present hit).
// The torn-write mismatch branch itself is covered by SizeVerify (same
// VerifySameSize helper); a torn copy cannot be staged through this API.
void RestoreRoundtrip() {
    Fixture f;
    const std::string payload = "MANIFEST-PAYLOAD-RESTORE";
    // RestoreLuaDirectory(luaDir, depotcache): luaDir holds backup manifests.
    const fs::path luaBackup = f.dir / "luabackup";
    std::error_code ec;
    fs::create_directories(luaBackup, ec);
    f.Write(luaBackup / "100_200.manifest", payload);
    f.Write(luaBackup / "101_201.manifest", payload);

    // Missing destination -> restored byte-identical.
    auto stats = ManifestRestore::RestoreLuaDirectory(luaBackup, f.depotcache);
    CHECK(stats.restored == 2);
    CHECK(stats.errors == 0);
    CHECK(f.Read(f.depotcache / "100_200.manifest") == payload);

    // Non-empty destination -> present hit, never overwritten.
    f.Write(f.depotcache / "100_200.manifest", "DIFFERENT");
    stats = ManifestRestore::RestoreLuaDirectory(luaBackup, f.depotcache);
    CHECK(f.Read(f.depotcache / "100_200.manifest") == "DIFFERENT");

    // 0-byte placeholder -> replaced with the real bytes.
    f.Write(f.depotcache / "101_201.manifest", "");
    stats = ManifestRestore::RestoreLuaDirectory(luaBackup, f.depotcache);
    CHECK(f.Read(f.depotcache / "101_201.manifest") == payload);
    CHECK(stats.errors == 0);
}

// W2 integration: two threads backing up the same manifest must not collide
// on the staging file and must leave no residue.
void BackupConcurrentWriters() {
    Fixture f;
    const std::string payload = "CONCURRENT-MANIFEST";
    f.Write(f.depotcache / "101_201.manifest", payload);
    f.Write(f.luaDir / "482.lua", "setManifestid(101,\"201\")\n");
    const fs::path dst = f.deskData / "backup" / "482" / "lua" / "101_201.manifest";

    std::thread a([] { ManifestRestore::BackupManifestAfterGeneration(101, 201); });
    std::thread b([] { ManifestRestore::BackupManifestAfterGeneration(101, 201); });
    a.join();
    b.join();
    CHECK(f.Read(dst) == payload);
    CHECK(f.StagingResidue().empty());
}

// W8: pin scan is case-insensitive and digit-strict through the same entry.
void PinScan() {
    Fixture f;
    f.Write(f.depotcache / "102_202.manifest", "PINNED");
    f.Write(f.depotcache / "103_203.manifest", "NOT-PINNED");
    f.Write(f.luaDir / "483.lua", "SETMANIFESTID(102,\"202\")\n");                   // icase: counts
    f.Write(f.luaDir / "484.lua", "setManifestid(abc,\"x\")\nsetManifestid(103)\n"); // invalid: ignored

    ManifestRestore::BackupManifestAfterGeneration(102, 202);
    CHECK(f.Read(f.deskData / "backup" / "483" / "lua" / "102_202.manifest") == "PINNED");
    ManifestRestore::BackupManifestAfterGeneration(103, 203);
    CHECK(!fs::exists(f.deskData / "backup" / "484" / "lua" / "103_203.manifest"));
}

// W9: Lua-facing GET/POST allow HTTPS only. Both rejections happen before any
// network I/O, so this test needs no network. The allowed-HTTPS success path
// would perform real I/O and is deliberately not covered here.
void HttpGate() {
    const auto getHttp = ac::http::Get("http://example.com/x");
    CHECK(!getHttp.networkError && getHttp.status == 403 && getHttp.body.empty());

    const auto getUpper = ac::http::Get("HTTP://example.com/");
    CHECK(!getUpper.networkError && getUpper.status == 403 && getUpper.body.empty());

    const auto postHttp = ac::http::Post("http://example.com/x", "{}", {});
    CHECK(!postHttp.networkError && postHttp.status == 403 && postHttp.body.empty());

    // Disallowed host over HTTPS is still refused without touching the network.
    const auto getBlocked = ac::http::Get("https://nonexistent.invalid/");
    CHECK(!getBlocked.networkError && getBlocked.status == 403 && getBlocked.body.empty());
}

// W7: the single publish path emits identical bytes, truncates with a marker,
// filters below the level gate, and deduplicates WriteOnce.
void LoggerGolden() {
    Fixture f;
    const fs::path log = f.dir / "golden.log";
    ac::log::Init(log.string(), false);

    ac::log::Write(ac::LogLevel::Info, "Mod", "hello %d", 42);
    ac::log::WriteOnce(ac::LogLevel::Warn, "Once", "seen");
    ac::log::WriteOnce(ac::LogLevel::Warn, "Once", "seen");
    ac::log::Write(ac::LogLevel::Trace, "Mod", "filtered-by-level-gate");
    ac::log::Write(ac::LogLevel::Info, "Mod", "%s", std::string(2000, 'x').c_str());
    ac::log::Shutdown();

    const std::string body = f.Read(log);
    CHECK(body.find("[INFO ] [Mod] hello 42") != std::string::npos);
    CHECK(body.find("filtered-by-level-gate") == std::string::npos);
    CHECK(body.find("[...]") != std::string::npos); // truncation marker
    std::size_t seen = 0, pos = 0;                  // WriteOnce emitted exactly once
    while ((pos = body.find("[Once] seen", pos)) != std::string::npos) {
        ++seen;
        ++pos;
    }
    CHECK(seen == 1);
}

// Contract: every line starts with an absolute local date. The merged "All"
// view sorts lines on that bracket and an exported bundle is read next to
// Windows' own logs, so a bare HH:MM:SS cannot be ordered across midnight.
void LoggerLineCarriesTheDate() {
    Fixture f;
    const fs::path log = f.dir / "dated.log";
    ac::log::Init(log.string(), false);
    ac::log::Write(ac::LogLevel::Info, "Mod", "dated");
    ac::log::Shutdown();

    const std::string body = f.Read(log);
    CHECK(body.size() > 26);
    CHECK(body[0] == '[');
    for (int i = 1; i <= 4; ++i) // YYYY
        CHECK(std::isdigit(static_cast<unsigned char>(body[static_cast<std::size_t>(i)])) != 0);
    CHECK(body[5] == '-');
    CHECK(body[8] == '-');
    CHECK(body[11] == ' ');
    CHECK(body[14] == ':');
    CHECK(body[17] == ':');
    CHECK(body[20] == '.');
    CHECK(body[24] == ']');
    CHECK(body.find("] [INFO ] [Mod] dated") != std::string::npos);
}

// W3: success requires a non-null remote module handle. Self-injection of an
// already-loaded system DLL is the real primitive on the current process
// (harmless: only bumps kernel32's refcount); the empty path is refused.
void RemoteInject() {
    HANDLE self = GetCurrentProcess();
    CHECK(ac::inject::RemoteLoadDllDetailed(self, L"kernel32.dll") == ac::inject::RemoteInjectOutcome::Loaded);
    CHECK(ac::inject::RemoteLoadDllDetailed(self, L"") == ac::inject::RemoteInjectOutcome::Refused);
    CHECK(ac::inject::RemoteLoadDll(self, L"kernel32.dll"));
    CHECK(!ac::inject::RemoteLoadDll(self, L""));
    // Buffer release policy: safe only when no thread was created or the thread exited.
    CHECK(ac::inject::ShouldFreeRemoteBuffer(false, WAIT_FAILED));
    CHECK(ac::inject::ShouldFreeRemoteBuffer(true, WAIT_OBJECT_0));
    CHECK(!ac::inject::ShouldFreeRemoteBuffer(true, WAIT_TIMEOUT));
    CHECK(!ac::inject::ShouldFreeRemoteBuffer(true, WAIT_FAILED));
}

// B1: the async worker preserves every line under concurrent producers.
// Shutdown drains synchronously, so the file is complete when it returns.
void LoggerConcurrentBurst() {
    Fixture f;
    const fs::path log = f.dir / "burst.log";
    ac::log::Init(log.string(), false);

    constexpr int kThreads = 4, kPerThread = 250;
    std::vector<std::thread> threads;
    for (int t = 0; t < kThreads; ++t) {
        threads.emplace_back([t] {
            for (int i = 0; i < kPerThread; ++i)
                ac::log::Write(ac::LogLevel::Info, "Burst", "t=%d i=%d", t, i);
        });
    }
    for (auto& th : threads)
        th.join();
    ac::log::Shutdown();

    const std::string body = f.Read(log);
    std::size_t lines = 0, pos = 0;
    while ((pos = body.find("[Burst]", pos)) != std::string::npos) {
        ++lines;
        ++pos;
    }
    CHECK(lines == static_cast<std::size_t>(kThreads * kPerThread));
}

// Flush() (the same synchronous drain CrashDrain relies on) makes every
// line durable without stopping the worker: no Shutdown needed.
void LoggerFlushDrain() {
    Fixture f;
    const fs::path log = f.dir / "drain.log";
    ac::log::Init(log.string(), false);

    for (int i = 0; i < 100; ++i)
        ac::log::Write(ac::LogLevel::Info, "Drain", "line %d", i);
    ac::log::Flush();

    const std::string body = f.Read(log);
    std::size_t lines = 0, pos = 0;
    while ((pos = body.find("[Drain]", pos)) != std::string::npos) {
        ++lines;
        ++pos;
    }
    CHECK(lines == 100);
    ac::log::Shutdown();
}

// U1: strict UTF-8 <-> UTF-16 round-trips plus real filesystem ops inside
// a non-ASCII directory (the José case): every helper must work where *A
// APIs would mangle via the system codepage.
void UnicodePaths() {
    const std::string uni = "caf\xC3\xA9_\xE2\x98\x83"; // café_☃ in UTF-8
    CHECK(ac::strings::Narrow(ac::strings::Widen(uni)) == uni);
    CHECK(ac::strings::Widen("\xFF").empty()); // invalid UTF-8 fails closed
    // 6 UTF-16 units vs 9 UTF-8 bytes: decoded, not byte-copied.
    CHECK(ac::winfile::ToPath(uni).wstring().size() == 6);

    Fixture f;
    const std::string dir = ac::strings::Narrow((f.dir / "x").wstring()) + "_" + uni;
    CHECK(ac::winfile::CreateDir(dir));
    CHECK(ac::winfile::Exists(dir));
    CHECK(ac::winfile::IsDirectory(dir));
    const std::string file = dir + "\\payload.txt";
    {
        std::ofstream out(ac::winfile::ToPath(file), std::ios::binary);
        CHECK(out.is_open());
        out << "snowman";
    }
    const std::string moved = dir + "\\moved.txt";
    CHECK(ac::winfile::MoveReplace(file, moved));
    CHECK(!ac::winfile::Exists(file));
    const std::string copied = dir + "\\copied.txt";
    CHECK(ac::winfile::CopyOverwrite(moved, copied));
    CHECK(f.Read(ac::winfile::ToPath(moved)) == "snowman");
    CHECK(ac::winfile::Delete(copied));
    CHECK(!ac::winfile::Exists(copied));
}

void UninstallCleanupRoundtrip() {
    const fs::path root =
        fs::temp_directory_path() /
        ("aether-wire-cleanup-" + std::to_string(std::chrono::steady_clock::now().time_since_epoch().count()));
    struct Guard {
        fs::path p;
        ~Guard() {
            std::error_code ec;
            fs::remove_all(p, ec);
        }
    } guard{root};

    const fs::path lib1 = root / "Steam" / "steamapps";
    const fs::path lib2 = root / "D_Lib" / "steamapps";
    const fs::path gameDir = lib2 / "common" / "How to Fish";
    const fs::path nested = gameDir / "How to Fish";
    const fs::path sharedDir = lib1 / "common" / "SharedDir";
    fs::create_directories(nested);
    fs::create_directories(sharedDir);
    {
        std::ofstream f(nested / "OnlineFix.ini", std::ios::binary);
        f << "[Main]\nRealAppId=4001890\nFakeAppId=480\n";
    }
    {
        std::ofstream f(nested / "OnlineFix64.dll", std::ios::binary);
        f << "0123456789";
    }
    {
        std::ofstream f(sharedDir / "game.exe", std::ios::binary);
        f << "bin";
    }
    {
        std::ofstream f(lib2 / "appmanifest_4001890.acf", std::ios::binary);
        f << "\"AppState\"\n{\n\t\"appid\"\t\t\"4001890\"\n\t\"installdir\"\t\t\"How to Fish\"\n}\n";
    }
    {
        std::ofstream f(lib1 / "appmanifest_999.acf", std::ios::binary);
        f << "\"AppState\"\n{\n\t\"appid\"\t\t\"999\"\n\t\"installdir\"\t\t\"SharedDir\"\n}\n";
    }

    const std::vector<std::string> libs = {ac::strings::Narrow(lib1.wstring()), ac::strings::Narrow(lib2.wstring())};
    const std::vector<ac::cleanup::policy::InstalledLocation> candidates = {
        {ac::strings::Narrow(lib2.wstring()), "How to Fish"},
    };

    // 1. ACF still present (atomic rewrite): must skip and preserve folder.
    const auto whileInstalled = ac::hooks::UninstallCleanup::CleanupAppNowForTest(4001890u, libs, candidates);
    CHECK(whileInstalled.removedDirs == 0);
    CHECK(whileInstalled.skipped == 1);
    CHECK(fs::exists(gameDir));

    // 2. ACF removed: leftover nested OFME directory is deleted completely.
    fs::remove(lib2 / "appmanifest_4001890.acf");
    const auto afterUninstall = ac::hooks::UninstallCleanup::CleanupAppNowForTest(4001890u, libs, candidates);
    CHECK(afterUninstall.removedDirs == 1);
    CHECK(afterUninstall.removedFiles == 2);
    CHECK(afterUninstall.errors == 0);
    CHECK(!fs::exists(gameDir));

    // 3. Another active ACF owns SharedDir: refused even when target ACF is absent.
    const std::vector<ac::cleanup::policy::InstalledLocation> sharedCandidates = {
        {ac::strings::Narrow(lib1.wstring()), "SharedDir"},
    };
    const auto sharedResult = ac::hooks::UninstallCleanup::CleanupAppNowForTest(4001890u, libs, sharedCandidates);
    CHECK(sharedResult.removedDirs == 0);
    CHECK(sharedResult.skipped == 1);
    CHECK(fs::exists(sharedDir));
}

int main(int argc, char** argv) {
    using Case = std::pair<const char*, void (*)()>;
    const Case cases[] = {
        {"staging_unique", StagingUnique},
        {"size_verify", SizeVerify},
        {"backup_rules", BackupRules},
        {"backup_unavailable", BackupUnavailable},
        {"backup_concurrent_writers", BackupConcurrentWriters},
        {"pin_scan", PinScan},
        {"http_gate", HttpGate},
        {"logger_golden", LoggerGolden},
        {"logger_line_carries_the_date", LoggerLineCarriesTheDate},
        {"logger_concurrent_burst", LoggerConcurrentBurst},
        {"logger_flush_drain", LoggerFlushDrain},
        {"quota_corrupt", QuotaCorrupt},
        {"restore_roundtrip", RestoreRoundtrip},
        {"manifest_index_backup_hit", ManifestIndexBackupHit},
        {"unicode_paths", UnicodePaths},
        {"remote_inject", RemoteInject},
        {"bridge_decide", BridgeDecidesFromRequestAndLocalManifest},
        {"depotcache_publisher", DepotCachePublisherValidatesMagicAndPublishes},
        {"bridge_correlate", BridgeCorrelatesJobs},
        {"bridge_bounded", BridgeJobTableIsBounded},
        {"mrc_parse", MrcParseValidation},
        {"mrc_cache_lifecycle", MrcCacheLifecycle},
        {"mrc_cache_retry_escalation", MrcCacheRetryEscalation},
        {"mrc_cache_served_rejection_survives_ttl", MrcCacheServedRejectionSurvivesTtl},
        {"mrc_cache_duplicate_rejected_mrc", MrcCacheDuplicateRejectedMrc},
        {"mrc_cache_circuit_breaker", MrcCacheCircuitBreaker},
        {"mrc_cache_precheck_rejection", MrcCachePrecheckRejection},
        {"mrc_fetch_async_roundtrip", MrcFetchAsyncRoundtrip},
        {"proactive_manifest_wait", ProactiveManifestWait},
        {"proactive_manifest_luatools_mirror", ProactiveManifestLuaToolsMirror},
        {"mrc_fetch_escalates_before_wakeup_and_circuit", MrcFetchEscalatesBeforeWakeupAndCircuit},
        {"mrc_fetch_circuit_uses_public_mirror_without_hubcap", MrcFetchCircuitUsesPublicMirrorWithoutHubcap},
        {"mrc_fetch_precheck_rejects_stale_mrc", MrcFetchPrecheckRejectsStaleMrc},
        {"mrc_fetch_precheck_indeterminate_fails_open", MrcFetchPrecheckIndeterminateFailsOpen},
        {"uninstall_cleanup_roundtrip", UninstallCleanupRoundtrip},
    };
    try {
        if (argc == 1) { // run-all mode (ctest registers each case separately)
            for (const auto& [name, fn] : cases) {
                fn();
                std::cout << name << ": PASS\n";
            }
            return 0;
        }
        CHECK(argc == 2);
        const std::string test = argv[1];
        for (const auto& [name, fn] : cases) {
            if (test == name) {
                fn();
                std::cout << test << ": PASS\n";
                return 0;
            }
        }
        CHECK(false);
        return 1;
    } catch (const std::exception& e) {
        std::cerr << e.what() << '\n';
        return 1;
    }
}
