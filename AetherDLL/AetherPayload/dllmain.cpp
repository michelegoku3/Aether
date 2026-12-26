#include "pch.h"
#include <psapi.h>
#include <windows.h>

#include <charconv>
#include <cstring>
#include <iterator>
#include <string>

#include "achieve/SteamUserStatsHook.h"
#include "core/Constants.h"
#include "core/PayloadConfig.h"
#include "eos/EpicOnlineBridge.h"
#include "log/PayloadLog.h"
#include "propagate/PayloadPropagator.h"

namespace {

// Set on DETACH so the worker wakes immediately instead of sleeping out the
// full poll budget. Plain event (not atomic): created before the thread,
// signaled on detach, never waited on under the loader lock.
HANDLE g_stopEvent = nullptr;

bool ReadMappedConfig(ac::payloadcfg::LaunchConfig& out) {
    const std::wstring name = ac::payloadcfg::ConfigMappingName(GetCurrentProcessId());
    HANDLE hMap = OpenFileMappingW(FILE_MAP_READ, FALSE, name.c_str());
    if (!hMap)
        return false;
    bool ok = false;
    if (const void* view = MapViewOfFile(hMap, FILE_MAP_READ, 0, 0, sizeof(ac::payloadcfg::LaunchConfig))) {
        std::memcpy(&out, view, sizeof(out));
        UnmapViewOfFile(view);
        ok = true;
    }
    CloseHandle(hMap);
    return ok;
}

bool ReadEnvUtf8(const wchar_t* name, std::string& out) {
    wchar_t buf[128] = {};
    const DWORD n = GetEnvironmentVariableW(name, buf, static_cast<DWORD>(std::size(buf)));
    if (n == 0 || n >= std::size(buf))
        return false;
    const int needed = WideCharToMultiByte(CP_UTF8, 0, buf, static_cast<int>(n), nullptr, 0, nullptr, nullptr);
    if (needed <= 0)
        return false;
    out.resize(static_cast<std::size_t>(needed));
    WideCharToMultiByte(CP_UTF8, 0, buf, static_cast<int>(n), out.data(), needed, nullptr, nullptr);
    return true;
}

ac::payloadcfg::ResolvedConfig LoadLaunchConfig() {
    ac::payloadcfg::LaunchConfig mapped{};
    const bool hasMapping = ReadMappedConfig(mapped);

    std::string envFeatStr;
    const bool hasEnvFeat = ReadEnvUtf8(ac::payloadcfg::kEnvFeatures, envFeatStr);
    const std::uint32_t envFeatures = hasEnvFeat ? ac::payloadcfg::ParseFeatures(envFeatStr) : 0u;

    std::uint32_t envAppId = 0;
    std::string envAppStr;
    if (ReadEnvUtf8(ac::payloadcfg::kEnvAppId, envAppStr)) {
        std::from_chars(envAppStr.data(), envAppStr.data() + envAppStr.size(), envAppId);
    }

    const auto resolved = ac::payloadcfg::ResolveConfig(hasMapping, mapped, hasEnvFeat, envFeatures, envAppId);

    // Mirror resolved config into this process's environment so any child
    // spawned through PayloadPropagator inherits the exact feature mask and
    // appId without needing another shared-memory mapping from AetherCore.
    const std::string featText = ac::payloadcfg::FormatFeatures(resolved.config.features);
    std::wstring featWide(featText.begin(), featText.end());
    SetEnvironmentVariableW(ac::payloadcfg::kEnvFeatures, featWide.c_str());
    if (resolved.config.appId != 0u) {
        const std::wstring appWide = std::to_wstring(resolved.config.appId);
        SetEnvironmentVariableW(ac::payloadcfg::kEnvAppId, appWide.c_str());
    }
    return resolved;
}

void TryInstallIfPresent() {
    if (HMODULE eos = GetModuleHandleW(L"EOSSDK-Win64-Shipping.dll")) {
        ac::eosbridge::InstallOn(eos);
    }
}

DWORD WINAPI PayloadMain(LPVOID self) {
    ac::payloadlog::Init(static_cast<HMODULE>(self));
    const auto resolved = LoadLaunchConfig();
    const std::uint32_t features = resolved.config.features;
    const std::uint32_t appId = resolved.config.appId;

    ac::payloadlog::Write("Payload attached to game process (appId=" + std::to_string(appId) + " features=" +
                          ac::payloadcfg::FormatFeatures(features) + " source=" + resolved.source + ").");

    if (features == ac::payloadcfg::kFeatureNone) {
        ac::payloadlog::Write("No payload features enabled; worker exiting cleanly.");
        return 0;
    }

    ac::payloadprop::Install(static_cast<HMODULE>(self));

    const bool wantEos = (features & ac::payloadcfg::kFeatureEos) != 0u;
    const bool wantAchievements = (features & ac::payloadcfg::kFeatureAchievements) != 0u;

    if (!wantEos) {
        ac::payloadlog::Write("EOS bridge disabled by feature flags; skipping EOSSDK polling.");
    }
    if (wantAchievements) {
        ac::payloadlog::Write("Achievement hook enabled for appId=" + std::to_string(appId) +
                              "; waiting for steam_api64.dll.");
    }

    // 60 s budget (attempts x interval), event-driven: detach wakes the wait
    // immediately instead of sleeping out the remainder. Budget lives in
    // core/Constants.h (single tunable file).
    // NOTE: this thread intentionally outlives DllMain; it never touches the
    // loader lock (no LoadLibrary here: only GetModuleHandle polling).
    bool eosReady = !wantEos;
    bool achReady = !wantAchievements;
    for (int i = 0; i < ac::constants::kPayloadEosPollAttempts && (!eosReady || !achReady); ++i) {
        if (!eosReady) {
            TryInstallIfPresent();
            if (GetModuleHandleW(L"EOSSDK-Win64-Shipping.dll"))
                eosReady = true;
        }
        if (!achReady) {
            if (HMODULE steamApi = GetModuleHandleW(L"steam_api64.dll")) {
                if (ac::achievehook::InstallOn(steamApi, appId))
                    achReady = true;
            }
        }
        if (eosReady && achReady)
            break;
        if (g_stopEvent && WaitForSingleObject(g_stopEvent, ac::constants::kPayloadEosPollIntervalMs) != WAIT_TIMEOUT)
            break;
    }
    return 0;
}

} // namespace

BOOL APIENTRY DllMain(HMODULE hModule, DWORD reason, LPVOID) {
    if (reason == DLL_PROCESS_ATTACH) {
        DisableThreadLibraryCalls(hModule);
        // DllMain itself does no I/O and takes no locks: it only records the
        // stop event and hands off to the worker. The event is manual-reset
        // and initially non-signaled; PayloadMain is the only waiter.
        g_stopEvent = CreateEventW(nullptr, TRUE, FALSE, nullptr);
        if (HANDLE h = CreateThread(nullptr, 0, PayloadMain, hModule, 0, nullptr)) {
            CloseHandle(h);
        }
    } else if (reason == DLL_PROCESS_DETACH) {
        // Loader lock: signal only, never wait. The worker observes the event
        // at its next 500 ms quantum and exits on its own.
        ac::achievehook::SignalStop();
        if (g_stopEvent)
            SetEvent(g_stopEvent);
    }
    return TRUE;
}
