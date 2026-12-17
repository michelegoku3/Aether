#include "pch.h"
#include "hooks/steamui/CdpDiscovery.h"

#include <tlhelp32.h>
#include <winternl.h>

#include <filesystem>
#include <string>
#include <vector>

#include "core/Logger.h"
#include "utils/Strings.h"
#include "utils/WinFile.h"

namespace ac::steamui::cdp {
namespace {

constexpr const char* kModule = "SteamUI.Cdp";

// Nonexistent target path for the NTFS junction: Steam only checks for the
// presence of `.cef-enable-remote-debugging`, whereas Millennium's cleanup
// calls `std::filesystem::exists()` which resolves the target and skips it.
constexpr const wchar_t* kJunctionTarget = L"C:\\Aether\\NonexistentCdpMarkerTarget";

bool IsReparsePoint(const std::wstring& path) {
    const DWORD attrs = GetFileAttributesW(path.c_str());
    return attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
}

std::string QueryProcessCommandLineUtf8(DWORD pid) {
    using NtQueryInformationProcess_t = NTSTATUS(NTAPI*)(HANDLE, ULONG, PVOID, ULONG, PULONG);
    static const auto ntQuery = reinterpret_cast<NtQueryInformationProcess_t>(
        GetProcAddress(GetModuleHandleW(L"ntdll.dll"), "NtQueryInformationProcess"));
    if (!ntQuery) {
        return {};
    }

    HANDLE proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
    if (!proc) {
        return {};
    }

    // ProcessCommandLineInformation = 60 (supported on Windows 8.1+).
    constexpr ULONG kProcessCommandLineInformation = 60;
    ULONG needed = 0;
    ntQuery(proc, kProcessCommandLineInformation, nullptr, 0, &needed);
    if (needed == 0 || needed > 65536) {
        CloseHandle(proc);
        return {};
    }

    std::vector<BYTE> buf(needed);
    ULONG returned = 0;
    const NTSTATUS status = ntQuery(proc, kProcessCommandLineInformation, buf.data(), needed, &returned);
    CloseHandle(proc);
    if (status < 0) {
        return {};
    }

    const auto* unicode = reinterpret_cast<const UNICODE_STRING*>(buf.data());
    if (!unicode->Buffer || unicode->Length == 0) {
        return {};
    }
    const std::wstring wide(unicode->Buffer, unicode->Length / sizeof(wchar_t));
    return strings::Narrow(wide);
}

} // namespace

bool EnsureCdpMarkerJunction(const std::string& steamInstallPath) {
    if (steamInstallPath.empty()) {
        AC_LOG_DEBUG(kModule, "Steam path empty; skipping CDP marker junction.");
        return false;
    }

    const std::wstring markerPath = strings::Widen(steamInstallPath + "\\" + std::string(kMarkerName));
    if (markerPath.empty()) {
        return false;
    }

    if (IsReparsePoint(markerPath)) {
        AC_LOG_DEBUG(kModule, "CDP marker junction already present.");
        return true;
    }

    // Clear a stale plain file or directory before creating the junction.
    const DWORD attrs = GetFileAttributesW(markerPath.c_str());
    if (attrs != INVALID_FILE_ATTRIBUTES) {
        if ((attrs & FILE_ATTRIBUTE_DIRECTORY) != 0) {
            std::error_code ec;
            std::filesystem::remove_all(std::filesystem::path(markerPath), ec);
        } else {
            DeleteFileW(markerPath.c_str());
        }
    }

    wchar_t sysDir[MAX_PATH] = {};
    const UINT sysLen = GetSystemDirectoryW(sysDir, MAX_PATH);
    if (sysLen == 0 || sysLen >= MAX_PATH) {
        AC_LOG_WARN(kModule, "Could not resolve System32 directory for mklink.");
        return false;
    }

    const std::wstring cmdExe = std::wstring(sysDir, sysLen) + L"\\cmd.exe";
    const std::wstring cmdLine =
        L"\"" + cmdExe + L"\" /c mklink /j \"" + markerPath + L"\" \"" + kJunctionTarget + L"\"";
    std::vector<wchar_t> cmdBuf(cmdLine.begin(), cmdLine.end());
    cmdBuf.push_back(L'\0');

    STARTUPINFOW si{};
    si.cb = sizeof(si);
    PROCESS_INFORMATION pi{};

    if (!CreateProcessW(cmdExe.c_str(), cmdBuf.data(), nullptr, nullptr, FALSE, CREATE_NO_WINDOW, nullptr, nullptr, &si,
                        &pi)) {
        AC_LOG_WARN(kModule, "Failed to run mklink for CDP marker junction (err=%lu).", GetLastError());
        return false;
    }

    WaitForSingleObject(pi.hProcess, 5000);
    CloseHandle(pi.hThread);
    CloseHandle(pi.hProcess);

    const bool created = IsReparsePoint(markerPath);
    if (created) {
        AC_LOG_INFO(kModule, "Created CDP marker junction at %s\\%s.", steamInstallPath.c_str(),
                    std::string(kMarkerName).c_str());
    } else {
        AC_LOG_WARN(kModule, "CDP marker junction was not created at %s\\%s.", steamInstallPath.c_str(),
                    std::string(kMarkerName).c_str());
    }
    return created;
}

std::uint16_t DiscoverActiveCdpPort() {
    HANDLE snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    if (snap == INVALID_HANDLE_VALUE) {
        AC_LOG_DEBUG(kModule, "Process snapshot unavailable (err=%lu); defaulting CDP port to %u.", GetLastError(),
                     static_cast<unsigned>(kDefaultCdpPort));
        return kDefaultCdpPort;
    }

    PROCESSENTRY32W entry{};
    entry.dwSize = sizeof(entry);
    std::uint16_t discovered = 0;

    if (Process32FirstW(snap, &entry)) {
        do {
            if (_wcsicmp(entry.szExeFile, L"steamwebhelper.exe") == 0) {
                const std::string cmdLine = QueryProcessCommandLineUtf8(entry.th32ProcessID);
                const std::uint16_t port = ParseRemoteDebuggingPort(cmdLine);
                if (port != 0) {
                    AC_LOG_INFO(kModule, "Discovered active steamwebhelper.exe (pid=%lu) CDP port %u.",
                                static_cast<unsigned long>(entry.th32ProcessID), static_cast<unsigned>(port));
                    discovered = port;
                    break;
                }
            }
        } while (Process32NextW(snap, &entry));
    }

    CloseHandle(snap);
    if (discovered != 0) {
        return discovered;
    }
    AC_LOG_DEBUG(kModule, "No explicit --remote-debugging-port on steamwebhelper.exe; using default port %u.",
                 static_cast<unsigned>(kDefaultCdpPort));
    return kDefaultCdpPort;
}

} // namespace ac::steamui::cdp
