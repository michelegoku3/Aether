#include "pch.h"
#include "network/MirrorClient.h"

#include <atomic>
#include <chrono>
#include <mutex>
#include <string>
#include <string_view>

#include "core/AetherCoreState.h"
#include "core/Logger.h"
#include "network/ManifestFetchState.h"
#include "network/ManifestInstaller.h"
#include "network/RuntimeHttp.h"

namespace ac::manifestfetch::detail {
namespace {

constexpr const char* kModule = "ManifestFetch";

constexpr const char* kLuaToolsPublicMirrorBaseUrl = "https://manifest.luastools.xyz/m/";
constexpr std::wstring_view kLuaToolsPublicMirrorUserAgent = L"OpenSteamTool/1.0";
constexpr int kLuaToolsPublicMirrorTimeoutSec = 5;
constexpr int kMirrorTransientFailureThreshold = 3;
constexpr auto kMirrorTransientCooldown = std::chrono::seconds(60);
constexpr auto kMirrorBlockedCooldown = std::chrono::seconds(120);

bool MirrorCircuitIsOpen(MirrorCircuitState& circuit, std::chrono::steady_clock::time_point now,
                         std::int64_t* remainingSecOut = nullptr) {
    if (circuit.phase == MirrorCircuitState::Phase::Open) {
        if (now < circuit.cooldownUntil) {
            if (remainingSecOut) {
                *remainingSecOut =
                    std::chrono::duration_cast<std::chrono::seconds>(circuit.cooldownUntil - now).count();
            }
            return true;
        }
        circuit.phase = MirrorCircuitState::Phase::Closed;
        circuit.cooldownUntil = {};
        AC_LOG_INFO(kModule, "sm=luatools_mirror event=closed from=open to=closed");
    }
    return false;
}

void MirrorCircuitRecordSuccess(MirrorCircuitState& circuit) { circuit.consecutiveFailures = 0; }

bool MirrorCircuitRecordTransientFailure(MirrorCircuitState& circuit, std::chrono::steady_clock::time_point now) {
    circuit.consecutiveFailures += 1;
    if (circuit.consecutiveFailures >= kMirrorTransientFailureThreshold) {
        circuit.phase = MirrorCircuitState::Phase::Open;
        circuit.cooldownUntil = now + kMirrorTransientCooldown;
        circuit.consecutiveFailures = 0;
        AC_LOG_WARN(kModule, "sm=luatools_mirror event=opened from=closed to=open reason=transient cooldown_s=60");
        return true;
    }
    return false;
}

void MirrorCircuitRecordBlocked(MirrorCircuitState& circuit, std::chrono::steady_clock::time_point now) {
    const char* prev = (circuit.phase == MirrorCircuitState::Phase::Open) ? "open" : "closed";
    circuit.phase = MirrorCircuitState::Phase::Open;
    circuit.cooldownUntil = now + kMirrorBlockedCooldown;
    circuit.consecutiveFailures = 0;
    AC_LOG_WARN(kModule, "sm=luatools_mirror event=opened from=%s to=open reason=blocked cooldown_s=120", prev);
}

void MirrorCircuitReset(MirrorCircuitState& circuit) {
    circuit.phase = MirrorCircuitState::Phase::Closed;
    circuit.consecutiveFailures = 0;
    circuit.cooldownUntil = {};
}

http::Response DefaultFetchFromLuaToolsPublicMirror(std::uint32_t depotId, std::uint64_t gid) {
    const std::string url =
        std::string(kLuaToolsPublicMirrorBaseUrl) + std::to_string(depotId) + "/" + std::to_string(gid);
    return http::GetUncheckedWithHeaders(url, kLuaToolsPublicMirrorTimeoutSec, {}, kLuaToolsPublicMirrorUserAgent);
}

std::atomic<PublicMirrorFetchFn> s_publicMirrorFetcher{&DefaultFetchFromLuaToolsPublicMirror};

} // namespace

bool InstallLuaToolsPublicManifest(std::uint64_t gid, std::uint32_t depotId) {
    auto& mf = g_state.manifestFetch;
    const auto now = std::chrono::steady_clock::now();
    {
        std::lock_guard<std::mutex> lock(mf.mirrorMutex);
        std::int64_t remainingSec = 0;
        if (MirrorCircuitIsOpen(mf.mirrorCircuit, now, &remainingSec)) {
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
            std::lock_guard<std::mutex> lock(mf.mirrorMutex);
            openedCooldown = MirrorCircuitRecordTransientFailure(mf.mirrorCircuit, std::chrono::steady_clock::now());
        }
        AC_LOG_WARN(kModule, "LuaTools public mirror network error for depot=%u gid=%llu elapsed_ms=%lld%s.", depotId,
                    static_cast<unsigned long long>(gid), static_cast<long long>(elapsedMs),
                    openedCooldown ? " (cooldown opened 60s)" : "");
        return false;
    }

    if (response.status == 404) {
        {
            std::lock_guard<std::mutex> lock(mf.mirrorMutex);
            MirrorCircuitRecordSuccess(mf.mirrorCircuit);
        }
        AC_LOG_INFO(kModule,
                    "LuaTools public mirror miss (HTTP 404) for depot=%u gid=%llu elapsed_ms=%lld; "
                    "falling back to Hubcap.",
                    depotId, static_cast<unsigned long long>(gid), static_cast<long long>(elapsedMs));
        return false;
    }

    if (response.status == 403 || response.status == 429) {
        {
            std::lock_guard<std::mutex> lock(mf.mirrorMutex);
            MirrorCircuitRecordBlocked(mf.mirrorCircuit, std::chrono::steady_clock::now());
        }
        AC_LOG_WARN(kModule,
                    "LuaTools public mirror returned HTTP=%d for depot=%u gid=%llu elapsed_ms=%lld; "
                    "cooldown opened for 120s.",
                    response.status, depotId, static_cast<unsigned long long>(gid), static_cast<long long>(elapsedMs));
        return false;
    }

    if (response.status == 200 && !response.body.empty()) {
        {
            std::lock_guard<std::mutex> lock(mf.mirrorMutex);
            MirrorCircuitRecordSuccess(mf.mirrorCircuit);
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
        std::lock_guard<std::mutex> lock(mf.mirrorMutex);
        openedCooldown = MirrorCircuitRecordTransientFailure(mf.mirrorCircuit, std::chrono::steady_clock::now());
    }
    AC_LOG_WARN(kModule, "LuaTools public mirror returned HTTP=%d (len=%zu) for depot=%u gid=%llu elapsed_ms=%lld%s.",
                response.status, response.body.size(), depotId, static_cast<unsigned long long>(gid),
                static_cast<long long>(elapsedMs), openedCooldown ? " (cooldown opened 60s)" : "");
    return false;
}

bool IsPublicMirrorReady() {
    auto& mf = g_state.manifestFetch;
    std::lock_guard<std::mutex> lock(mf.mirrorMutex);
    return !MirrorCircuitIsOpen(mf.mirrorCircuit, std::chrono::steady_clock::now());
}

void SetPublicMirrorFetcher(PublicMirrorFetchFn fn) {
    s_publicMirrorFetcher.store(fn ? fn : &DefaultFetchFromLuaToolsPublicMirror);
}

void ResetPublicMirrorState() {
    s_publicMirrorFetcher.store(&DefaultFetchFromLuaToolsPublicMirror);
    std::lock_guard<std::mutex> lock(g_state.manifestFetch.mirrorMutex);
    MirrorCircuitReset(g_state.manifestFetch.mirrorCircuit);
}

} // namespace ac::manifestfetch::detail
