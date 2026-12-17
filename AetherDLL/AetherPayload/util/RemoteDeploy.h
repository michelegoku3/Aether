#pragma once

#include <windows.h>

namespace ac::remoteinject {

enum class LoadOutcome {
    Loaded,
    Refused,
    LoadFailed,
    TimeoutUnknown,
};

/**
 * Loads a DLL into a remote process using CreateRemoteThread + LoadLibraryW.
 * Never frees the remote path buffer if the remote thread times out, avoiding
 * a use-after-free in the target process.
 */
LoadOutcome LoadDllDetailed(HANDLE process, LPCWSTR dllPath);

/**
 * Convenience wrapper returning true only when LoadDllDetailed reports Loaded.
 */
bool LoadDll(HANDLE process, LPCWSTR dllPath);

} // namespace ac::remoteinject
