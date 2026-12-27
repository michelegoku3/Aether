#include "pch.h"
#include "hooks/aetheronline/OnlinePayload.h"

#include <cstdint>
#include <string>

#include "core/AetherCoreState.h"
#include "core/Constants.h"
#include "core/Logger.h"
#include "hooks/aetheronline/PayloadAttest.h"
#include "hooks/aetheronline/PresenceSession.h"
#include "utils/Hasher.h"
#include "utils/RemoteInject.h"
#include "utils/Strings.h"
#include "utils/WinFile.h"

namespace ac::hooks::onlinepayload {
namespace {

constexpr const char* kModule = "Online.Payload";
} // namespace

bool TryInjectProcess(HANDLE hProcess, DWORD pid, const char* logModule, bool releaseOnFailure, std::string* outSha) {
    if (!winfile::Exists(g_state.payloadDllPath)) {
        // Once per game session (logger dedup) instead of a module-local atomic.
        AC_LOG_WARN_ONCE(logModule, "Payload DLL missing: %s", g_state.payloadDllPath.c_str());
        return false;
    }

    // PID dedup: reserve `pid` before RemoteLoadDll so PipeWatch and
    // CreateProcess hooks cannot race and double-inject the same process.
    {
        std::lock_guard<std::mutex> lock(g_state.onlinePayload.mutex);
        if (!g_state.onlinePayload.injectedPids.insert(pid).second)
            return false;
    }
    struct PidReservation {
        DWORD pid;
        bool release;
        bool committed = false;
        ~PidReservation() {
            if (release && !committed) {
                std::lock_guard<std::mutex> lock(g_state.onlinePayload.mutex);
                g_state.onlinePayload.injectedPids.erase(pid);
            }
        }
    } reservation{pid, releaseOnFailure};

    // Attestation before touching the target: version pin (same release) plus
    // optional SHA-256 for forensics.
    if (!payloadattest::PayloadVersionMatches(g_state.selfModule, g_state.payloadDllPath)) {
        ++g_state.onlinePayload.injectFailureCount;
        AC_LOG_WARN(logModule, "Payload version mismatch for pid=%u; refusing injection.", pid);
        return false;
    }
    if (outSha != nullptr) {
        *outSha = hasher::ComputeFileSha256(g_state.payloadDllPath);
    }

    if (inject::IsWow64Target(hProcess)) {
        ++g_state.onlinePayload.injectFailureCount;
        AC_LOG_WARN(logModule, "Skipping x86 target pid=%u (payload is x64 only).", pid);
        return false;
    }

    const std::wstring path = strings::Widen(g_state.payloadDllPath);
    if (path.empty()) {
        ++g_state.onlinePayload.injectFailureCount;
        AC_LOG_WARN(logModule, "Payload path conversion failed pid=%u.", pid);
        return false;
    }

    if (inject::RemoteLoadDll(hProcess, path)) {
        reservation.committed = true;
        ++g_state.onlinePayload.injectSuccessCount;
        return true;
    }

    ++g_state.onlinePayload.injectFailureCount;
    return false;
}

void MaybeInject(const pipewatch::ProcessSnapshot& snapshot) {
    if (!snapshot.likelyGame || snapshot.steamProcess)
        return;

    const auto active = presence::RealAppId();
    if (active == 0)
        return;

    const auto effectiveAppId = snapshot.appId == constants::kSpacewarAppId ? active : snapshot.appId;
    if (effectiveAppId != active)
        return;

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

    std::string payloadSha;
    const bool ok = TryInjectProcess(process, snapshot.pid, kModule, /*releaseOnFailure=*/false, &payloadSha);
    CloseHandle(process);

    if (ok) {
        AC_LOG_INFO(kModule, "Injected payload into pid=%u image=%s appId=%u sha=%s.", snapshot.pid,
                    snapshot.imageName.c_str(), snapshot.appId, payloadSha.empty() ? "-" : payloadSha.c_str());
    } else {
        AC_LOG_WARN(kModule, "Payload injection failed pid=%u image=%s appId=%u.", snapshot.pid,
                    snapshot.imageName.c_str(), snapshot.appId);
    }
}

std::size_t InjectedPidCount() {
    std::lock_guard<std::mutex> lock(g_state.onlinePayload.mutex);
    return g_state.onlinePayload.injectedPids.size();
}

} // namespace ac::hooks::onlinepayload
