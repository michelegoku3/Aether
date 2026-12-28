#pragma once

// Minimal, zero-heap Win32 loader diagnostics for the xinput1_4.dll proxy.
// Only called from the worker thread outside the OS loader lock.

#include <cstddef>
#include <cstdio>
#include <cstring>
#include <cwchar>
#include <windows.h>

namespace aether::proxy {

inline const char* ErrorHint(DWORD err) noexcept {
    switch (err) {
    case ERROR_FILE_NOT_FOUND:
        return "file_not_found (AetherCore.dll missing from Steam folder)";
    case ERROR_ACCESS_DENIED:
        return "access_denied (antivirus or folder permissions)";
    case ERROR_MOD_NOT_FOUND:
        return "missing_dependency_or_file (check VC++ Redistributable x64 or AetherCore.dll presence)";
    case ERROR_BAD_EXE_FORMAT:
        return "bad_exe_format (architecture mismatch or corrupted DLL)";
    case ERROR_VIRUS_INFECTED:
        return "blocked_by_antivirus (Windows Defender or antivirus blocked/quarantined the DLL)";
    case 4551: // ERROR_SYSTEM_INTEGRITY_POLICY_VIOLATION (Smart App Control / WDAC)
        return "blocked_by_smart_app_control_or_wdac (Windows Application Control policy)";
    default:
        return "unknown_win32_error";
    }
}

namespace detail {

inline void WideToUtf8(const wchar_t* src, char* dst, size_t dstSize) noexcept {
    if (!dst || dstSize == 0)
        return;
    if (!src || src[0] == L'\0') {
        std::snprintf(dst, dstSize, "<unavailable>");
        return;
    }
    const int written = WideCharToMultiByte(CP_UTF8, 0, src, -1, dst, static_cast<int>(dstSize), nullptr, nullptr);
    if (written <= 0) {
        std::snprintf(dst, dstSize, "<encoding_error>");
    }
}

inline bool BuildSubPath(const wchar_t* dir, const wchar_t* suffix, wchar_t* out, size_t outCap) noexcept {
    if (!dir || dir[0] == L'\0' || !suffix || !out || outCap == 0)
        return false;
    size_t dirLen = std::wcslen(dir);
    while (dirLen > 0 && (dir[dirLen - 1] == L'\\' || dir[dirLen - 1] == L'/')) {
        --dirLen;
    }
    const int written = std::swprintf(out, outCap, L"%.*ls\\%ls", static_cast<int>(dirLen), dir, suffix);
    return written > 0 && static_cast<size_t>(written) < outCap;
}

} // namespace detail

inline bool FormatLoaderError(char* out, size_t outSize, const SYSTEMTIME& st, DWORD pid, DWORD tid, DWORD err,
                              const wchar_t* exePath, const wchar_t* corePath) noexcept {
    if (!out || outSize == 0)
        return false;
    char exeUtf8[MAX_PATH * 3] = {};
    char coreUtf8[MAX_PATH * 3] = {};
    detail::WideToUtf8(exePath, exeUtf8, sizeof(exeUtf8));
    detail::WideToUtf8(corePath, coreUtf8, sizeof(coreUtf8));

    const int written = std::snprintf(
        out, outSize,
        "[%04u-%02u-%02u %02u:%02u:%02u.%03u] [PID:%lu] [TID:%lu] [ERROR] [XInput.Loader] "
        "LoadLibraryW(AetherCore.dll) failed: win32_error=%lu hint=%s\n"
        "exe=%s\n"
        "core=%s\n",
        static_cast<unsigned>(st.wYear), static_cast<unsigned>(st.wMonth), static_cast<unsigned>(st.wDay),
        static_cast<unsigned>(st.wHour), static_cast<unsigned>(st.wMinute), static_cast<unsigned>(st.wSecond),
        static_cast<unsigned>(st.wMilliseconds), static_cast<unsigned long>(pid), static_cast<unsigned long>(tid),
        static_cast<unsigned long>(err), ErrorHint(err), exeUtf8, coreUtf8);
    return written > 0 && static_cast<size_t>(written) < outSize;
}

inline bool WriteLoaderErrorAtomic(const wchar_t* steamDir, const SYSTEMTIME& st, DWORD pid, DWORD tid, DWORD err,
                                   const wchar_t* exePath, const wchar_t* corePath) noexcept {
    wchar_t logDir[MAX_PATH] = {};
    wchar_t finalPath[MAX_PATH] = {};
    wchar_t tmpSuffix[64] = {};
    wchar_t tmpPath[MAX_PATH] = {};

    if (!detail::BuildSubPath(steamDir, L"aethercore", logDir, MAX_PATH))
        return false;
    if (!detail::BuildSubPath(logDir, L"loader_error.log", finalPath, MAX_PATH))
        return false;
    if (std::swprintf(tmpSuffix, sizeof(tmpSuffix) / sizeof(wchar_t), L"loader_error.%lu.%lu.tmp",
                      static_cast<unsigned long>(pid), static_cast<unsigned long>(tid)) <= 0)
        return false;
    if (!detail::BuildSubPath(logDir, tmpSuffix, tmpPath, MAX_PATH))
        return false;

    if (!CreateDirectoryW(logDir, nullptr)) {
        const DWORD dirErr = GetLastError();
        if (dirErr != ERROR_ALREADY_EXISTS)
            return false;
    }

    char payload[2048] = {};
    if (!FormatLoaderError(payload, sizeof(payload), st, pid, tid, err, exePath, corePath))
        return false;

    HANDLE file =
        CreateFileW(tmpPath, GENERIC_WRITE, FILE_SHARE_READ, nullptr, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, nullptr);
    if (file == INVALID_HANDLE_VALUE)
        return false;

    const auto totalBytes = static_cast<DWORD>(std::strlen(payload));
    DWORD writtenTotal = 0;
    bool writeOk = true;
    while (writtenTotal < totalBytes) {
        DWORD chunk = 0;
        if (!WriteFile(file, payload + writtenTotal, totalBytes - writtenTotal, &chunk, nullptr) || chunk == 0) {
            writeOk = false;
            break;
        }
        writtenTotal += chunk;
    }
    CloseHandle(file);

    if (!writeOk) {
        DeleteFileW(tmpPath);
        return false;
    }

    if (!MoveFileExW(tmpPath, finalPath, MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)) {
        DeleteFileW(tmpPath);
        return false;
    }
    return true;
}

inline bool ClearLoaderError(const wchar_t* steamDir) noexcept {
    wchar_t finalPath[MAX_PATH] = {};
    if (!detail::BuildSubPath(steamDir, L"aethercore\\loader_error.log", finalPath, MAX_PATH))
        return false;
    if (DeleteFileW(finalPath))
        return true;
    const DWORD err = GetLastError();
    return err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND;
}

} // namespace aether::proxy
