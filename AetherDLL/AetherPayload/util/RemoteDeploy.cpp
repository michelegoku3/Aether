#include "pch.h"
#include "RemoteDeploy.h"

#include <windows.h>

namespace ac::remoteinject {

LoadOutcome LoadDllDetailed(HANDLE process, LPCWSTR dllPath) {
    auto loadLib =
        reinterpret_cast<LPTHREAD_START_ROUTINE>(GetProcAddress(GetModuleHandleW(L"kernel32.dll"), "LoadLibraryW"));
    if (!loadLib || !dllPath || dllPath[0] == L'\0')
        return LoadOutcome::Refused;

    const SIZE_T bytes = (wcslen(dllPath) + 1) * sizeof(wchar_t);
    void* mem = VirtualAllocEx(process, nullptr, bytes, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
    if (!mem)
        return LoadOutcome::LoadFailed;

    bool threadCreated = false;
    DWORD waitResult = WAIT_FAILED;
    LoadOutcome outcome = LoadOutcome::LoadFailed;
    if (WriteProcessMemory(process, mem, dllPath, bytes, nullptr)) {
        if (HANDLE t = CreateRemoteThread(process, nullptr, 0, loadLib, mem, 0, nullptr)) {
            threadCreated = true;
            // A thread that merely exited is not success: the remote
            // LoadLibraryW must have returned a non-null module handle.
            waitResult = WaitForSingleObject(t, 5000);
            if (waitResult == WAIT_OBJECT_0) {
                DWORD code = 0;
                outcome = (GetExitCodeThread(t, &code) && code != 0) ? LoadOutcome::Loaded : LoadOutcome::LoadFailed;
            } else {
                outcome = LoadOutcome::TimeoutUnknown;
            }
            CloseHandle(t);
        }
    }
    // Only release remote path memory when the remote thread has definitely
    // exited (or was never created). On timeout/wait failure, retain the small
    // buffer so an in-flight LoadLibraryW never hits a use-after-free.
    if (!threadCreated || waitResult == WAIT_OBJECT_0) {
        VirtualFreeEx(process, mem, 0, MEM_RELEASE);
    }
    return outcome;
}

bool LoadDll(HANDLE process, LPCWSTR dllPath) {
    return LoadDllDetailed(process, dllPath) == LoadOutcome::Loaded;
}

} // namespace ac::remoteinject
