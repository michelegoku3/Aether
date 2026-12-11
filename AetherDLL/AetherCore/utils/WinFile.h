#pragma once

#include <atomic>
#include <chrono>
#include <ctime>
#include <filesystem>
#include <fstream>
#include <iterator>
#include <string>
#include <thread>
#include <windows.h>

#include "utils/Strings.h"

// ---------------------------------------------------------------------------
// WinFile — UTF-8 filesystem primitives for Win32.
//
// Internal plumbing is UTF-8 narrow; Win32 takes *W at the boundary (*A
// would mangle non-ASCII paths via the system codepage). Empty/invalid
// input fails closed (false), never touches the filesystem.
// ---------------------------------------------------------------------------
namespace ac::winfile {

inline std::wstring WidenPath(const std::string& utf8) { return ac::strings::Widen(utf8); }

// Builds a native path from a UTF-8 string. std::filesystem::path from a
// narrow string would decode via the ANSI codepage; from wide it is exact.
// Use at every point where a runtime string becomes a path (g_state roots,
// config values, test/user input). Literals need nothing (pure ASCII).
inline std::filesystem::path ToPath(const std::string& utf8) { return std::filesystem::path(WidenPath(utf8)); }

inline bool Exists(const std::string& utf8Path) {
    const std::wstring wide = WidenPath(utf8Path);
    if (wide.empty())
        return false;
    return GetFileAttributesW(wide.c_str()) != INVALID_FILE_ATTRIBUTES;
}

inline bool IsDirectory(const std::string& utf8Path) {
    const std::wstring wide = WidenPath(utf8Path);
    if (wide.empty())
        return false;
    const DWORD attrs = GetFileAttributesW(wide.c_str());
    return attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0;
}

// Creates one directory level; ERROR_ALREADY_EXISTS counts as success.
inline bool CreateDir(const std::string& utf8Path) {
    const std::wstring wide = WidenPath(utf8Path);
    if (wide.empty())
        return false;
    return CreateDirectoryW(wide.c_str(), nullptr) != FALSE || GetLastError() == ERROR_ALREADY_EXISTS;
}

// Native-path overload: no round-trip through narrow (which would decode
// via the ANSI codepage). Prefer this when a std::filesystem::path is
// already at hand.
inline bool CreateDirPath(const std::filesystem::path& dir) {
    if (dir.empty())
        return false;
    return CreateDirectoryW(dir.c_str(), nullptr) != FALSE || GetLastError() == ERROR_ALREADY_EXISTS;
}

inline bool MoveReplace(const std::string& fromUtf8, const std::string& toUtf8) {
    const std::wstring from = WidenPath(fromUtf8);
    const std::wstring to = WidenPath(toUtf8);
    if (from.empty() || to.empty())
        return false;
    return MoveFileExW(from.c_str(), to.c_str(), MOVEFILE_REPLACE_EXISTING) != FALSE;
}

inline bool Delete(const std::string& utf8Path) {
    const std::wstring wide = WidenPath(utf8Path);
    if (wide.empty())
        return false;
    return DeleteFileW(wide.c_str()) != FALSE;
}

inline bool CopyOverwrite(const std::string& fromUtf8, const std::string& toUtf8) {
    const std::wstring from = WidenPath(fromUtf8);
    const std::wstring to = WidenPath(toUtf8);
    if (from.empty() || to.empty())
        return false;
    return CopyFileW(from.c_str(), to.c_str(), FALSE) != FALSE;
}

// True when both files exist and hold identical bytes. Used to tell a real
// upstream change from an endpoint that re-served the cached copy; a missing
// file counts as different, so the caller keeps its normal path.
inline bool FilesEqual(const std::string& utf8Left, const std::string& utf8Right) {
    std::ifstream left(ToPath(utf8Left), std::ios::binary);
    std::ifstream right(ToPath(utf8Right), std::ios::binary);
    if (!left.is_open() || !right.is_open())
        return false;
    const std::string leftBytes((std::istreambuf_iterator<char>(left)), std::istreambuf_iterator<char>());
    const std::string rightBytes((std::istreambuf_iterator<char>(right)), std::istreambuf_iterator<char>());
    return leftBytes == rightBytes;
}

// Atomic text replace through a unique sibling temp file, preserving a
// read-only attribute: version pinning marks some appmanifests read-only and
// Steam, AetherDesk and the DLL all rewrite them. Readers see either the old
// body or the new one, never a truncated file.
inline bool WriteTextAtomically(const std::string& utf8Path, const std::string& content, bool createParents = false) {
    if (createParents) {
        const std::filesystem::path target = ToPath(utf8Path);
        if (!target.parent_path().empty()) {
            std::error_code dirEc;
            std::filesystem::create_directories(target.parent_path(), dirEc);
            if (dirEc)
                return false;
        }
    }

    static std::atomic<std::uint64_t> s_tmpSeq{0};
    const std::uint64_t seq = s_tmpSeq.fetch_add(1, std::memory_order_relaxed);
    const std::string temp = utf8Path + ".tmp." + std::to_string(GetCurrentProcessId()) + "." + std::to_string(seq);
    {
        std::ofstream output(ToPath(temp), std::ios::binary | std::ios::trunc);
        if (!output.is_open())
            return false;
        output.write(content.data(), static_cast<std::streamsize>(content.size()));
        output.flush();
        if (!output.good()) {
            output.close();
            Delete(temp);
            return false;
        }
    }

    const std::wstring wide = WidenPath(utf8Path);
    const DWORD attributes = GetFileAttributesW(wide.c_str());
    const bool readOnly = attributes != INVALID_FILE_ATTRIBUTES && (attributes & FILE_ATTRIBUTE_READONLY) != 0;
    if (readOnly)
        SetFileAttributesW(wide.c_str(), attributes & ~FILE_ATTRIBUTE_READONLY);

    const bool replaced = MoveReplace(temp, utf8Path);

    if (readOnly && attributes != INVALID_FILE_ATTRIBUTES)
        SetFileAttributesW(wide.c_str(), attributes);
    if (!replaced)
        Delete(temp);
    return replaced;
}

inline std::string LockPathFor(const std::string& statePath) {
    std::filesystem::path lock = ToPath(statePath);
    lock.replace_extension(".lock");
    return ac::strings::Narrow(lock.wstring());
}

// Copies an unreadable or corrupt state file to `<path>.corrupt-<epoch>` for
// forensics. Best-effort by design: returns true if the copy succeeded.
inline bool PreserveCorruptCopy(const std::string& utf8Path, std::string* outBackup = nullptr) {
    try {
        const std::string backup = utf8Path + ".corrupt-" + std::to_string(std::time(nullptr));
        std::error_code ec;
        std::filesystem::copy_file(ToPath(utf8Path), ToPath(backup), std::filesystem::copy_options::none, ec);
        if (!ec) {
            if (outBackup)
                *outBackup = backup;
            return true;
        }
        // Best-effort forensic copy: never throw out of refusal paths.
        // NOLINTNEXTLINE(bugprone-empty-catch)
    } catch (...) {
    }
    return false;
}

enum class LockAcquireStatus {
    Acquired,
    TimedOut,
    IoError,
};

// Cross-process exclusive lock file (AetherDesk + AetherDLL) with
// FILE_FLAG_DELETE_ON_CLOSE and dwShareMode=0 so a live holder's lock cannot
// be unlinked and closing the handle (normally or on crash) removes it.
class ScopedFileLock {
  public:
    ScopedFileLock() = default;
    ScopedFileLock(const ScopedFileLock&) = delete;
    ScopedFileLock& operator=(const ScopedFileLock&) = delete;

    ~ScopedFileLock() {
        if (handle_ != INVALID_HANDLE_VALUE)
            CloseHandle(handle_);
    }

    LockAcquireStatus Acquire(const std::string& lockPathUtf8, int timeoutSec, int staleAfterSec, int retryMs,
                              bool* outBrokeStale = nullptr, DWORD* outError = nullptr) {
        constexpr DWORD kDeleteOnClose = 0x04000000;
        const std::filesystem::path target = ToPath(lockPathUtf8);
        if (!target.parent_path().empty() && !CreateDirPath(target.parent_path())) {
            if (outError)
                *outError = GetLastError();
            return LockAcquireStatus::IoError;
        }

        const std::wstring wide = target.wstring();
        const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(timeoutSec);
        while (true) {
            HANDLE h = CreateFileW(wide.c_str(), GENERIC_WRITE, 0, nullptr, CREATE_NEW,
                                   FILE_ATTRIBUTE_NORMAL | kDeleteOnClose, nullptr);
            if (h != INVALID_HANDLE_VALUE) {
                handle_ = h;
                return LockAcquireStatus::Acquired;
            }
            const DWORD err = GetLastError();
            if (err != ERROR_FILE_EXISTS && err != ERROR_ACCESS_DENIED) {
                if (outError)
                    *outError = err;
                return LockAcquireStatus::IoError;
            }

            WIN32_FILE_ATTRIBUTE_DATA attr = {};
            if (GetFileAttributesExW(wide.c_str(), GetFileExInfoStandard, &attr)) {
                FILETIME nowFt = {};
                GetSystemTimeAsFileTime(&nowFt);
                const auto toU64 = [](FILETIME ft) {
                    return (static_cast<std::uint64_t>(ft.dwHighDateTime) << 32) | ft.dwLowDateTime;
                };
                const std::uint64_t nowTicks = toU64(nowFt);
                const std::uint64_t writeTicks = toU64(attr.ftLastWriteTime);
                if (nowTicks > writeTicks &&
                    (nowTicks - writeTicks) > static_cast<std::uint64_t>(staleAfterSec) * 10'000'000ULL &&
                    DeleteFileW(wide.c_str()) != 0) {
                    if (outBrokeStale)
                        *outBrokeStale = true;
                    continue;
                }
            }

            if (std::chrono::steady_clock::now() >= deadline)
                return LockAcquireStatus::TimedOut;
            std::this_thread::sleep_for(std::chrono::milliseconds(retryMs));
        }
    }

  private:
    HANDLE handle_ = INVALID_HANDLE_VALUE;
};

} // namespace ac::winfile
