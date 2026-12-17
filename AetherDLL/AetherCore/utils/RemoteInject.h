#pragma once

#include <windows.h>

#include <cstdint>
#include <string>
#include <string_view>

#include "core/Constants.h"
#include "utils/Strings.h"

// ---------------------------------------------------------------------------
// RemoteInject — shared helpers for DLL injection into remote processes.
//
// Used by both the pre-entry CreateProcess hook and the PipeWatch-triggered
// fallback, so the injection primitives are not duplicated.
//
// Stateless: no globals, no mutex. Callers own the process HANDLE.
// ---------------------------------------------------------------------------
namespace ac::inject {

// Paths cross this boundary as UTF-16 (std::wstring); callers convert UTF-8
// input with ac::strings::Widen (utils/Strings.h) and must treat an empty
// result as failure before calling a path-consuming API.

// Returns true when the process identified by |process| is running under
// WOW64 (i.e. is a 32-bit process on a 64-bit OS).
// The AetherPayload.dll is x64-only for now, so 32-bit targets are
// skipped with a log message rather than injected with an incompatible DLL.
inline bool IsWow64Target(HANDLE process) {
    BOOL wow64 = FALSE;
    if (!IsWow64Process(process, &wow64))
        return false;
    return wow64 == TRUE;
}

// Explicit outcome of a remote LoadLibraryW injection attempt.
enum class RemoteInjectOutcome {
    Loaded,
    Refused,
    LoadFailed,
    TimeoutUnknown,
};

// Remote path memory may only be released after the remote thread is proven to
// have exited (`WAIT_OBJECT_0`) or before any remote thread was created. On
// timeout or wait failure the thread may still be reading the buffer inside
// LoadLibraryW; freeing it causes a use-after-free crash in the target process.
inline bool ShouldFreeRemoteBuffer(bool threadCreated, DWORD waitResult) noexcept {
    return !threadCreated || waitResult == WAIT_OBJECT_0;
}

// Injects |dllPath| into the remote process using the classic
// VirtualAllocEx -> WriteProcessMemory -> CreateRemoteThread(LoadLibraryW)
// pattern and returns an explicit outcome. Never frees the remote path buffer
// if WaitForSingleObject times out (intentional ~520-byte leak vs child UAF).
inline RemoteInjectOutcome RemoteLoadDllDetailed(HANDLE process, const std::wstring& dllPath) {
    auto loadLib =
        reinterpret_cast<LPTHREAD_START_ROUTINE>(GetProcAddress(GetModuleHandleW(L"kernel32.dll"), "LoadLibraryW"));
    if (!loadLib || dllPath.empty())
        return RemoteInjectOutcome::Refused;

    // Guard against wrap on (size + 1) * sizeof(wchar_t); paths here are
    // MAX_PATH-bounded, so this is defense in depth, not a hot path.
    if (dllPath.size() > constants::kMaxDllPathChars)
        return RemoteInjectOutcome::Refused;
    const SIZE_T bytes = (dllPath.size() + 1) * sizeof(wchar_t);
    void* mem = VirtualAllocEx(process, nullptr, bytes, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
    if (!mem)
        return RemoteInjectOutcome::LoadFailed;

    bool threadCreated = false;
    DWORD waitResult = WAIT_FAILED;
    RemoteInjectOutcome outcome = RemoteInjectOutcome::LoadFailed;
    if (WriteProcessMemory(process, mem, dllPath.c_str(), bytes, nullptr)) {
        if (HANDLE t = CreateRemoteThread(process, nullptr, 0, loadLib, mem, 0, nullptr)) {
            threadCreated = true;
            // Note: STILL_ACTIVE (259) as a real HMODULE is not possible in
            // practice for a loaded image base, so a plain non-zero check is
            // the correct success criterion here.
            waitResult = WaitForSingleObject(t, constants::kRemoteInjectWaitMs);
            if (waitResult == WAIT_OBJECT_0) {
                DWORD code = 0;
                outcome = (GetExitCodeThread(t, &code) && code != 0) ? RemoteInjectOutcome::Loaded
                                                                     : RemoteInjectOutcome::LoadFailed;
            } else {
                outcome = RemoteInjectOutcome::TimeoutUnknown;
            }
            CloseHandle(t);
        }
    }
    if (ShouldFreeRemoteBuffer(threadCreated, waitResult)) {
        VirtualFreeEx(process, mem, 0, MEM_RELEASE);
    }
    return outcome;
}

inline bool RemoteLoadDll(HANDLE process, const std::wstring& dllPath) {
    return RemoteLoadDllDetailed(process, dllPath) == RemoteInjectOutcome::Loaded;
}

} // namespace ac::inject
