#include "pch.h"
#include "hooks/aetheronline/OnlinePayload.h"

#include <cstdint>
#include <string>

#include "core/AetherCoreState.h"
#include "core/Constants.h"
#include "core/Logger.h"
#include "core/PayloadConfig.h"
#include "hooks/aetheronline/PayloadAttest.h"
#include "hooks/aetheronline/PresenceSession.h"
#include "utils/Hasher.h"
#include "utils/RemoteInject.h"
#include "utils/Strings.h"
#include "utils/WinFile.h"

namespace ac::hooks::onlinepayload {
namespace {

constexpr const char* kModule = "Online.Payload";

bool IsProcessAlive(std::uint32_t pid) {
    HANDLE h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
    if (!h)
        return false;
    DWORD code = 0;
    const bool alive = GetExitCodeProcess(h, &code) != FALSE && code == STILL_ACTIVE;
    CloseHandle(h);
    return alive;
}

void ReapDeadConfigMappingsLocked() {
    for (auto it = g_state.onlinePayload.configMappings.begin(); it != g_state.onlinePayload.configMappings.end();) {
        if (!IsProcessAlive(it->first)) {
            if (it->second)
                CloseHandle(static_cast<HANDLE>(it->second));
            it = g_state.onlinePayload.configMappings.erase(it);
        } else {
            ++it;
        }
    }
}

} // namespace

void PublishConfigForPid(std::uint32_t pid, std::uint32_t appId, std::uint32_t features) {
    if (pid == 0u)
        return;
    const std::wstring name = payloadcfg::ConfigMappingName(pid);
    HANDLE hMap = CreateFileMappingW(INVALID_HANDLE_VALUE, nullptr, PAGE_READWRITE, 0, sizeof(payloadcfg::LaunchConfig),
                                     name.c_str());
    if (!hMap) {
        AC_LOG_WARN(kModule, "CreateFileMappingW failed for pid=%u (err=%lu).", pid, GetLastError());
        return;
    }
    if (void* view = MapViewOfFile(hMap, FILE_MAP_WRITE, 0, 0, sizeof(payloadcfg::LaunchConfig))) {
        payloadcfg::LaunchConfig cfg{};
        cfg.appId = appId;
        cfg.features = features;
        std::memcpy(view, &cfg, sizeof(cfg));
        UnmapViewOfFile(view);
    }

    std::lock_guard<std::mutex> lock(g_state.onlinePayload.mutex);
    if (g_state.onlinePayload.configMappings.size() >= 8u)
        ReapDeadConfigMappingsLocked();
    const auto it = g_state.onlinePayload.configMappings.find(pid);
    if (it != g_state.onlinePayload.configMappings.end() && it->second)
        CloseHandle(static_cast<HANDLE>(it->second));
    g_state.onlinePayload.configMappings[pid] = static_cast<void*>(hMap);
}

void MaybeInject(const pipewatch::ProcessSnapshot& snapshot) {
    if (!snapshot.likelyGame || snapshot.steamProcess)
        return;

    const std::uint32_t features = presence::PayloadFeatures();
    const auto active = presence::PayloadAppId();
    if (features == payloadcfg::kFeatureNone || active == 0)
        return;

    const auto effectiveAppId = snapshot.appId == constants::kSpacewarAppId ? active : snapshot.appId;
    if (effectiveAppId != active)
        return;

    if (!winfile::Exists(g_state.payloadDllPath)) {
        // Once per game session (logger dedup) instead of a module-local atomic.
        AC_LOG_WARN_ONCE(kModule, "Payload DLL missing: %s", g_state.payloadDllPath.c_str());
        return;
    }

    {
        std::lock_guard<std::mutex> lock(g_state.onlinePayload.mutex);
        if (g_state.onlinePayload.injectedPids.count(snapshot.pid))
            return;
        g_state.onlinePayload.injectedPids.insert(snapshot.pid);
    }

    // Attestation before touching the target: version pin (same release) plus
    // a SHA-256 line for forensics. Residual TOCTOU (replace between hash
    // and remote LoadLibraryW) is documented; full mitigation would need
    // Authenticode signature verification, out of scope for this batch.
    if (!payloadattest::PayloadVersionMatches(g_state.selfModule, g_state.payloadDllPath)) {
        ++g_state.onlinePayload.injectFailureCount;
        AC_LOG_WARN(kModule, "Payload version mismatch for pid=%u image=%s; refusing injection.", snapshot.pid,
                    snapshot.imageName.c_str());
        return;
    }
    const std::string payloadSha = hasher::ComputeFileSha256(g_state.payloadDllPath);

    // Least privilege: QUERY_LIMITED_INFORMATION suffices for IsWow64Process;
    // VM_READ is not needed.
    HANDLE process =
        OpenProcess(PROCESS_CREATE_THREAD | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_OPERATION | PROCESS_VM_WRITE,
                    FALSE, snapshot.pid);
    if (!process) {
        ++g_state.onlinePayload.injectFailureCount;
        AC_LOG_WARN(kModule, "OpenProcess failed for pid=%u image=%s.", snapshot.pid, snapshot.imageName.c_str());
        return;
    }

    if (inject::IsWow64Target(process)) {
        ++g_state.onlinePayload.injectFailureCount;
        AC_LOG_WARN(kModule, "Skipping x86 target pid=%u image=%s (payload is x64 only).", snapshot.pid,
                    snapshot.imageName.c_str());
        CloseHandle(process);
        return;
    }

    PublishConfigForPid(snapshot.pid, active, features);
    const std::wstring path = strings::Widen(g_state.payloadDllPath);
    const bool ok = !path.empty() && inject::RemoteLoadDll(process, path);
    CloseHandle(process);

    if (ok) {
        ++g_state.onlinePayload.injectSuccessCount;
        AC_LOG_INFO(kModule, "Injected payload into pid=%u image=%s appId=%u features=%s sha=%s.", snapshot.pid,
                    snapshot.imageName.c_str(), active, payloadcfg::FormatFeatures(features).c_str(),
                    payloadSha.empty() ? "-" : payloadSha.c_str());
    } else {
        ++g_state.onlinePayload.injectFailureCount;
        AC_LOG_WARN(kModule, "Payload injection failed pid=%u image=%s appId=%u.", snapshot.pid,
                    snapshot.imageName.c_str(), snapshot.appId);
    }
}

std::size_t InjectedPidCount() {
    std::lock_guard<std::mutex> lock(g_state.onlinePayload.mutex);
    return g_state.onlinePayload.injectedPids.size();
}

} // namespace ac::hooks::onlinepayload
