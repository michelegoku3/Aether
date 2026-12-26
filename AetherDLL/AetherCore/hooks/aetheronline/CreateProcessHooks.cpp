#include "pch.h"
#include "hooks/aetheronline/CreateProcessHooks.h"

#include <windows.h>

#include <string>

#include "core/AetherCoreState.h"
#include "core/HookManager.h"
#include "core/Logger.h"
#include "core/PayloadConfig.h"
#include "hooks/aetheronline/OnlinePayload.h"
#include "hooks/aetheronline/PayloadAttest.h"
#include "hooks/aetheronline/PresenceSession.h"
#include "utils/RemoteInject.h"
#include "utils/WinFile.h"

namespace ac::hooks {
namespace {

constexpr const char* kModule = "CreateProcess";

// kernel32.dll trampolines
using CreateProcessW_t = BOOL(WINAPI*)(LPCWSTR, LPWSTR, LPSECURITY_ATTRIBUTES, LPSECURITY_ATTRIBUTES, BOOL, DWORD,
                                       LPVOID, LPCWSTR, LPSTARTUPINFOW, LPPROCESS_INFORMATION);
using CreateProcessAsUserW_t = BOOL(WINAPI*)(HANDLE, LPCWSTR, LPWSTR, LPSECURITY_ATTRIBUTES, LPSECURITY_ATTRIBUTES,
                                             BOOL, DWORD, LPVOID, LPCWSTR, LPSTARTUPINFOW, LPPROCESS_INFORMATION);

CreateProcessW_t o_CreateProcessW = nullptr;
CreateProcessAsUserW_t o_CreateProcessAsUserW = nullptr;

// ---------------------------------------------------------------------------
// Injection helper — called after the child is created suspended.
// ---------------------------------------------------------------------------
void InjectIntoChild(HANDLE hProcess, DWORD pid, steam::AppId appId, std::uint32_t features) {
    if (!winfile::Exists(g_state.payloadDllPath)) {
        // Once per game session (logger dedup) instead of a module-local atomic.
        AC_LOG_WARN_ONCE(kModule, "Payload DLL missing: %s", g_state.payloadDllPath.c_str());
        return;
    }

    // PID dedup: if PipeWatch already injected (unlikely this early, but
    // defensive), skip. Insertion happens only after RemoteLoadDll succeeds so
    // a pre-entry failure never blocks PipeWatch's fallback injection.
    {
        std::lock_guard<std::mutex> lock(g_state.onlinePayload.mutex);
        if (g_state.onlinePayload.injectedPids.count(pid))
            return;
    }

    // Same release requirement as MaybeInject: the payload is loaded into the
    // child as code, so a stale or planted file must never be injected.
    if (!payloadattest::PayloadVersionMatches(g_state.selfModule, g_state.payloadDllPath)) {
        ++g_state.onlinePayload.injectFailureCount;
        AC_LOG_WARN_ONCE(kModule, "Payload version mismatch for pid=%u; refusing child injection.", pid);
        return;
    }

    // x86 targets are skipped because the payload is x64-only for now.
    if (inject::IsWow64Target(hProcess)) {
        ++g_state.onlinePayload.injectFailureCount;
        AC_LOG_WARN(kModule, "Skipping x86 target pid=%u (payload is x64 only).", pid);
        return;
    }

    const std::wstring path = strings::Widen(g_state.payloadDllPath);
    if (path.empty()) {
        ++g_state.onlinePayload.injectFailureCount;
        AC_LOG_WARN(kModule, "Payload path conversion failed pid=%u.", pid);
        return;
    }

    onlinepayload::PublishConfigForPid(pid, appId, features);
    if (inject::RemoteLoadDll(hProcess, path)) {
        {
            std::lock_guard<std::mutex> lock(g_state.onlinePayload.mutex);
            g_state.onlinePayload.injectedPids.insert(pid);
        }
        ++g_state.onlinePayload.injectSuccessCount;
        AC_LOG_INFO(kModule, "Pre-entry payload injected pid=%u appId=%u features=%s.", pid, appId,
                    payloadcfg::FormatFeatures(features).c_str());
    } else {
        ++g_state.onlinePayload.injectFailureCount;
        AC_LOG_WARN(kModule, "Pre-entry payload injection failed pid=%u; PipeWatch fallback remains available.", pid);
    }
}

// ---------------------------------------------------------------------------
// Hook bodies
// ---------------------------------------------------------------------------

BOOL WINAPI h_CreateProcessW(LPCWSTR appName, LPWSTR cmdLine, LPSECURITY_ATTRIBUTES processAttrs,
                             LPSECURITY_ATTRIBUTES threadAttrs, BOOL inheritHandles, DWORD creationFlags,
                             LPVOID environment, LPCWSTR currentDir, LPSTARTUPINFOW startupInfo,
                             LPPROCESS_INFORMATION processInfo) {
    const std::uint32_t features = presence::PayloadFeatures();
    const steam::AppId appId = presence::PayloadAppId();
    if (features == payloadcfg::kFeatureNone || appId == 0) {
        return o_CreateProcessW(appName, cmdLine, processAttrs, threadAttrs, inheritHandles, creationFlags, environment,
                                currentDir, startupInfo, processInfo);
    }

    const DWORD originalFlags = creationFlags;
    const BOOL result =
        o_CreateProcessW(appName, cmdLine, processAttrs, threadAttrs, inheritHandles, creationFlags | CREATE_SUSPENDED,
                         environment, currentDir, startupInfo, processInfo);
    if (!result)
        return result;

    InjectIntoChild(processInfo->hProcess, processInfo->dwProcessId, appId, features);

    if (!(originalFlags & CREATE_SUSPENDED)) {
        ResumeThread(processInfo->hThread);
    }
    return result;
}

BOOL WINAPI h_CreateProcessAsUserW(HANDLE token, LPCWSTR appName, LPWSTR cmdLine, LPSECURITY_ATTRIBUTES processAttrs,
                                   LPSECURITY_ATTRIBUTES threadAttrs, BOOL inheritHandles, DWORD creationFlags,
                                   LPVOID environment, LPCWSTR currentDir, LPSTARTUPINFOW startupInfo,
                                   LPPROCESS_INFORMATION processInfo) {
    const std::uint32_t features = presence::PayloadFeatures();
    const steam::AppId appId = presence::PayloadAppId();
    if (features == payloadcfg::kFeatureNone || appId == 0) {
        return o_CreateProcessAsUserW(token, appName, cmdLine, processAttrs, threadAttrs, inheritHandles, creationFlags,
                                      environment, currentDir, startupInfo, processInfo);
    }

    const DWORD originalFlags = creationFlags;
    const BOOL result =
        o_CreateProcessAsUserW(token, appName, cmdLine, processAttrs, threadAttrs, inheritHandles,
                               creationFlags | CREATE_SUSPENDED, environment, currentDir, startupInfo, processInfo);
    if (!result)
        return result;

    InjectIntoChild(processInfo->hProcess, processInfo->dwProcessId, appId, features);

    if (!(originalFlags & CREATE_SUSPENDED)) {
        ResumeThread(processInfo->hThread);
    }
    return result;
}

} // namespace

void RegisterCreateProcessHooks() {
    HMODULE k32 = GetModuleHandleW(L"kernel32.dll");
    if (!k32) {
        AC_LOG_ERROR(kModule, "kernel32.dll not loaded; cannot install CreateProcess hooks.");
        return;
    }

    // Explicit cast: FARPROC -> void* is conditionally-supported; without the
    // cast GCC/MinHook-w64 rejects the implicit conversion.
    void* cpw = reinterpret_cast<void*>(GetProcAddress(k32, "CreateProcessW"));
    if (cpw) {
        g_state.hookManager.RegisterHook("CreateProcessW", cpw, reinterpret_cast<void**>(&o_CreateProcessW),
                                         reinterpret_cast<void*>(h_CreateProcessW));
    } else {
        // kernel32 is always loaded; a missing export means the pattern/address
        // source (GetProcAddress) had nothing usable for this build.
        g_state.hookManager.RecordMissed("CreateProcessW", MissReason::PatternUnresolved);
        AC_LOG_ERROR(kModule, "CreateProcessW not found in kernel32.dll.");
    }

    void* cpau = reinterpret_cast<void*>(GetProcAddress(k32, "CreateProcessAsUserW"));
    if (cpau) {
        g_state.hookManager.RegisterHook("CreateProcessAsUserW", cpau,
                                         reinterpret_cast<void**>(&o_CreateProcessAsUserW),
                                         reinterpret_cast<void*>(h_CreateProcessAsUserW));
    } else {
        g_state.hookManager.RecordMissed("CreateProcessAsUserW", MissReason::PatternUnresolved);
        AC_LOG_ERROR(kModule, "CreateProcessAsUserW not found in kernel32.dll.");
    }

    AC_LOG_INFO(kModule, "CreateProcess hooks registered.");
}

} // namespace ac::hooks
