#include "pch.h"
#include "hooks/steamui/DeskSidecarClient.h"

#include <chrono>
#include <filesystem>
#include <string>
#include <vector>

#include "core/Logger.h"
#include "hooks/steamui/StoreUiPolicy.h"
#include "utils/Strings.h"
#include "utils/WinFile.h"

namespace ac::steamui::store {
namespace {

constexpr const char* kModule = "SteamUI.Sidecar";
constexpr auto kSidecarTimeout = std::chrono::minutes(5);

void ProcessOutputLine(std::uint32_t appId, const std::string& line, const SidecarProgressFn& onProgress, bool& sawDone,
                       SidecarRunResult& result) {
    if (line.empty()) {
        return;
    }
    SidecarEvent ev;
    if (!ParseSidecarEventLine(line, ev)) {
        AC_LOG_DEBUG(kModule, "Ignoring non-event stdout line for app %u: %s", appId, line.c_str());
        return;
    }
    if (!ev.source.empty()) {
        result.source = ev.source;
    }
    if (ev.isDone) {
        sawDone = true;
        result.ok = ev.ok;
        result.message = ev.message;
        AC_LOG_INFO(kModule, "Sidecar finished for app %u: ok=%s source=%s message=%s", appId, ev.ok ? "true" : "false",
                    result.source.empty() ? "(none)" : result.source.c_str(), result.message.c_str());
        return;
    }
    AC_LOG_INFO(kModule, "Sidecar phase for app %u: phase=%s source=%s message=%s", appId, ev.phase.c_str(),
                ev.source.empty() ? "(none)" : ev.source.c_str(), ev.message.c_str());
    if (onProgress) {
        onProgress(ev.source, ev.message);
    }
}

} // namespace

SidecarRunResult RunSidecarAdd(std::uint32_t appId, const std::string& deskDataDir, const std::atomic<bool>& stopFlag,
                               const SidecarProgressFn& onProgress) {
    SidecarRunResult result;
    const SidecarLaunchPlan plan = PlanSidecarAddLaunch(appId, deskDataDir);
    if (!plan.shouldLaunch) {
        result.message = "AetherDesk path is not configured.";
        AC_LOG_WARN(kModule, "Cannot launch sidecar for app %u: deskDataDir='%s'.", appId, deskDataDir.c_str());
        return result;
    }

    std::error_code ec;
    if (!std::filesystem::is_regular_file(winfile::ToPath(plan.exePath), ec)) {
        result.message = "AetherDesk.exe not found.";
        AC_LOG_WARN(kModule, "Cannot launch sidecar for app %u: %s not found.", appId, plan.exePath.c_str());
        return result;
    }

    const std::wstring exeWide = strings::Widen(plan.exePath);
    const std::wstring cmdWide = strings::Widen(plan.commandLine);
    if (exeWide.empty() || cmdWide.empty()) {
        result.message = "Failed to encode AetherDesk path.";
        return result;
    }

    SECURITY_ATTRIBUTES sa{};
    sa.nLength = sizeof(sa);
    sa.bInheritHandle = TRUE;

    HANDLE readPipe = nullptr;
    HANDLE writePipe = nullptr;
    if (!CreatePipe(&readPipe, &writePipe, &sa, 0)) {
        result.message = "Failed to create sidecar pipe.";
        AC_LOG_WARN(kModule, "CreatePipe failed for app %u (err=%lu).", appId, GetLastError());
        return result;
    }

    // Parent must not pass the read end to the child, otherwise EOF never
    // arrives when the child exits.
    SetHandleInformation(readPipe, HANDLE_FLAG_INHERIT, 0);

    HANDLE nulHandle =
        CreateFileW(L"NUL", GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, &sa, OPEN_EXISTING, 0, nullptr);

    STARTUPINFOW si{};
    si.cb = sizeof(si);
    si.dwFlags = STARTF_USESTDHANDLES;
    si.hStdInput = INVALID_HANDLE_VALUE;
    si.hStdOutput = writePipe;
    si.hStdError = (nulHandle != INVALID_HANDLE_VALUE) ? nulHandle : writePipe;

    PROCESS_INFORMATION pi{};
    std::vector<wchar_t> cmdBuf(cmdWide.begin(), cmdWide.end());
    cmdBuf.push_back(L'\0');

    AC_LOG_INFO(kModule, "Launching sidecar for app %u: %s", appId, plan.commandLine.c_str());
    const BOOL started = CreateProcessW(exeWide.c_str(), cmdBuf.data(), nullptr, nullptr, TRUE, CREATE_NO_WINDOW,
                                        nullptr, nullptr, &si, &pi);

    // Close parent's copies of child-inherited handles immediately.
    CloseHandle(writePipe);
    if (nulHandle != INVALID_HANDLE_VALUE) {
        CloseHandle(nulHandle);
    }

    if (!started) {
        CloseHandle(readPipe);
        result.message = "Failed to start AetherDesk sidecar.";
        AC_LOG_WARN(kModule, "CreateProcessW failed for app %u (err=%lu).", appId, GetLastError());
        return result;
    }

    const auto deadline = std::chrono::steady_clock::now() + kSidecarTimeout;
    std::string pending;
    bool sawDone = false;
    bool timedOut = false;
    bool cancelled = false;
    char chunk[1024];

    for (;;) {
        if (stopFlag.load(std::memory_order_acquire)) {
            cancelled = true;
            break;
        }
        if (std::chrono::steady_clock::now() >= deadline) {
            timedOut = true;
            break;
        }

        DWORD available = 0;
        if (!PeekNamedPipe(readPipe, nullptr, 0, nullptr, &available, nullptr)) {
            break; // Pipe broken / child exited
        }
        if (available > 0) {
            DWORD bytesRead = 0;
            const DWORD toRead = (available < sizeof(chunk)) ? available : static_cast<DWORD>(sizeof(chunk));
            if (!ReadFile(readPipe, chunk, toRead, &bytesRead, nullptr) || bytesRead == 0) {
                break;
            }
            pending.append(chunk, bytesRead);
            std::size_t nl = 0;
            while ((nl = pending.find('\n')) != std::string::npos) {
                std::string line = pending.substr(0, nl);
                if (!line.empty() && line.back() == '\r') {
                    line.pop_back();
                }
                pending.erase(0, nl + 1);
                ProcessOutputLine(appId, line, onProgress, sawDone, result);
            }
            continue;
        }

        const DWORD wait = WaitForSingleObject(pi.hProcess, 50);
        if (wait == WAIT_OBJECT_0) {
            // Drain any final bytes buffered before exit.
            DWORD finalAvail = 0;
            while (PeekNamedPipe(readPipe, nullptr, 0, nullptr, &finalAvail, nullptr) && finalAvail > 0) {
                DWORD bytesRead = 0;
                const DWORD toRead = (finalAvail < sizeof(chunk)) ? finalAvail : static_cast<DWORD>(sizeof(chunk));
                if (!ReadFile(readPipe, chunk, toRead, &bytesRead, nullptr) || bytesRead == 0) {
                    break;
                }
                pending.append(chunk, bytesRead);
            }
            break;
        }
    }

    if (!pending.empty()) {
        if (pending.back() == '\r') {
            pending.pop_back();
        }
        ProcessOutputLine(appId, pending, onProgress, sawDone, result);
    }

    DWORD exitCode = 1;
    if (timedOut || cancelled) {
        AC_LOG_WARN(kModule, "Terminating sidecar for app %u (%s).", appId, timedOut ? "timeout" : "shutdown");
        TerminateProcess(pi.hProcess, 1);
        WaitForSingleObject(pi.hProcess, 2000);
        result.ok = false;
        result.message = timedOut ? "Timed out waiting for AetherDesk." : "Cancelled on shutdown.";
    } else {
        WaitForSingleObject(pi.hProcess, 2000);
        GetExitCodeProcess(pi.hProcess, &exitCode);
        if (!sawDone) {
            result.ok = (exitCode == 0);
            result.message = result.ok ? "Added" : ("AetherDesk exited with code " + std::to_string(exitCode));
            AC_LOG_WARN(kModule, "Sidecar for app %u exited without Done event (exit=%lu).", appId,
                        static_cast<unsigned long>(exitCode));
        }
    }

    CloseHandle(readPipe);
    CloseHandle(pi.hThread);
    CloseHandle(pi.hProcess);
    return result;
}

} // namespace ac::steamui::store
