#include "pch.h"
#include "hooks/steamui/StoreUiBridge.h"

#include <winhttp.h>

#include <atomic>
#include <chrono>
#include <cstdint>
#include <mutex>
#include <string>
#include <string_view>
#include <thread>
#include <unordered_map>
#include <unordered_set>
#include <vector>

#include "core/Logger.h"
#include "core/Workers.h"
#include "hooks/steamui/CdpDiscovery.h"
#include "hooks/steamui/DeskSidecarClient.h"
#include "hooks/steamui/StoreButtonScript.h"
#include "hooks/steamui/StoreUiPolicy.h"
#include "hooks/wire/BackupIo.h"
#include "scripting/LuaData.h"
#include "utils/Strings.h"

namespace ac::steamui::store {
namespace {

constexpr const char* kModule = "SteamUI.Store";
constexpr std::size_t kMaxCdpFrameBytes = std::size_t{4} * 1024 * 1024;

struct AttachedSession {
    std::string targetId;
    std::uint32_t appId = 0;
};

// Private service lifecycle state (allowed per AetherDLL/docs/ARCHITECTURE.md
// section "Private lifecycle of a single service module").
std::mutex s_stateMutex;
StoreAddStateMachine s_stateMachine;

std::mutex s_sessionsMutex;
std::unordered_map<std::string, AttachedSession> s_sessions;
std::unordered_set<std::string> s_pendingAttachTargets;

std::mutex s_sendMutex;
HINTERNET s_wsHandle = nullptr;
std::atomic<std::uint64_t> s_nextCdpId{1};
std::atomic<bool> s_started{false};
std::atomic<bool> s_enabled{false};

bool HttpGetLoopback(std::uint16_t port, const wchar_t* path, std::string& outBody) {
    outBody.clear();
    HINTERNET hSession = WinHttpOpen(L"AetherCore-CDP/1.0", WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_NO_PROXY_NAME,
                                     WINHTTP_NO_PROXY_BYPASS, 0);
    if (!hSession) {
        return false;
    }
    WinHttpSetTimeouts(hSession, 1500, 1500, 1500, 1500);

    HINTERNET hConnect = WinHttpConnect(hSession, L"127.0.0.1", port, 0);
    if (!hConnect) {
        WinHttpCloseHandle(hSession);
        return false;
    }

    HINTERNET hRequest =
        WinHttpOpenRequest(hConnect, L"GET", path, nullptr, WINHTTP_NO_REFERER, WINHTTP_DEFAULT_ACCEPT_TYPES, 0);
    if (!hRequest) {
        WinHttpCloseHandle(hConnect);
        WinHttpCloseHandle(hSession);
        return false;
    }

    bool ok = false;
    if (WinHttpSendRequest(hRequest, WINHTTP_NO_ADDITIONAL_HEADERS, 0, WINHTTP_NO_REQUEST_DATA, 0, 0, 0) &&
        WinHttpReceiveResponse(hRequest, nullptr)) {
        DWORD statusCode = 0;
        DWORD statusSize = sizeof(statusCode);
        if (WinHttpQueryHeaders(hRequest, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                                WINHTTP_HEADER_NAME_BY_INDEX, &statusCode, &statusSize, WINHTTP_NO_HEADER_INDEX) &&
            statusCode == 200) {
            char buf[4096];
            DWORD avail = 0;
            while (WinHttpQueryDataAvailable(hRequest, &avail) && avail > 0) {
                DWORD toRead = (avail < sizeof(buf)) ? avail : static_cast<DWORD>(sizeof(buf));
                DWORD read = 0;
                if (!WinHttpReadData(hRequest, buf, toRead, &read) || read == 0) {
                    break;
                }
                if (outBody.size() + read > 65536u) {
                    break;
                }
                outBody.append(buf, read);
            }
            ok = !outBody.empty();
        }
    }

    WinHttpCloseHandle(hRequest);
    WinHttpCloseHandle(hConnect);
    WinHttpCloseHandle(hSession);
    return ok;
}

bool SendCdpRaw(const std::string& payload) {
    std::lock_guard<std::mutex> lock(s_sendMutex);
    if (!s_wsHandle) {
        return false;
    }
    const DWORD err = WinHttpWebSocketSend(s_wsHandle, WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE,
                                           const_cast<char*>(payload.data()), static_cast<DWORD>(payload.size()));
    if (err != NO_ERROR) {
        AC_LOG_DEBUG(kModule, "WinHttpWebSocketSend failed (err=%lu).", static_cast<unsigned long>(err));
        return false;
    }
    return true;
}

bool SendCdpCommand(std::string_view method, std::string_view paramsJson, std::string_view sessionId = {}) {
    const std::uint64_t id = s_nextCdpId.fetch_add(1, std::memory_order_relaxed);
    std::string msg = "{\"id\":" + std::to_string(id) + ",\"method\":\"" + std::string(method) + "\"";
    if (!sessionId.empty()) {
        msg += ",\"sessionId\":\"" + json::Escape(sessionId) + "\"";
    }
    if (!paramsJson.empty()) {
        msg += ",\"params\":" + std::string(paramsJson);
    }
    msg += "}";
    return SendCdpRaw(msg);
}

void PushSnapshotToSession(const std::string& sessionId, const AppUiSnapshot& snap) {
    const std::string expr = "if(typeof window.__aetherStoreEvent==='function'){window.__aetherStoreEvent(" +
                             BuildStoreEventJson(snap) + ");}";
    const std::string params = "{\"expression\":\"" + json::Escape(expr) + "\"}";
    SendCdpCommand("Runtime.evaluate", params, sessionId);
}

void BroadcastSnapshotForApp(const AppUiSnapshot& snap) {
    std::vector<std::string> targets;
    {
        std::lock_guard<std::mutex> lock(s_sessionsMutex);
        for (const auto& [sid, info] : s_sessions) {
            if (info.appId == snap.appId) {
                targets.push_back(sid);
            }
        }
    }
    for (const auto& sid : targets) {
        PushSnapshotToSession(sid, snap);
    }
}

void InstrumentPageSession(const std::string& sessionId, std::uint32_t appId) {
    static const std::string kEscapedScript = json::Escape(kStoreButtonJs);
    SendCdpCommand("Runtime.enable", "{}", sessionId);
    SendCdpCommand("Page.enable", "{}", sessionId);
    SendCdpCommand("Runtime.addBinding", "{\"name\":\"__aetherStoreBridge\"}", sessionId);
    SendCdpCommand("Page.addScriptToEvaluateOnNewDocument", "{\"source\":\"" + kEscapedScript + "\"}", sessionId);
    if (appId != 0) {
        AC_LOG_INFO(kModule, "Injected store button script into session %s for app %u.", sessionId.c_str(), appId);
        SendCdpCommand("Runtime.evaluate", "{\"expression\":\"" + kEscapedScript + "\"}", sessionId);
    }
}

void HandleBindingCall(const std::string& sessionId, const std::string& payload, std::atomic<bool>& stopFlag) {
    BindingRequest req;
    if (!ParseBindingRequest(payload, req)) {
        AC_LOG_DEBUG(kModule, "Ignored malformed store bridge payload: %s", payload.c_str());
        return;
    }

    {
        std::lock_guard<std::mutex> lock(s_sessionsMutex);
        auto it = s_sessions.find(sessionId);
        if (it != s_sessions.end()) {
            it->second.appId = req.appId;
        }
    }

    const bool inLibrary = luadata::HasDepot(req.appId);

    if (req.op == BindingOp::Status) {
        AppUiSnapshot snap;
        {
            std::lock_guard<std::mutex> lock(s_stateMutex);
            snap = s_stateMachine.QueryStatus(req.appId, inLibrary);
        }
        AC_LOG_DEBUG(kModule, "Store status query app=%u inLibrary=%s -> state=%s", req.appId,
                     inLibrary ? "true" : "false", ButtonStateName(snap.state));
        PushSnapshotToSession(sessionId, snap);
        return;
    }

    if (req.op == BindingOp::Add) {
        AddRequestDecision decision;
        {
            std::lock_guard<std::mutex> lock(s_stateMutex);
            decision = s_stateMachine.RequestAdd(req.appId, inLibrary);
        }
        BroadcastSnapshotForApp(decision.snapshot);

        if (decision.action == AddAction::AlreadyAdded) {
            AC_LOG_INFO(kModule, "Store add skipped for app %u: already in library.", req.appId);
            return;
        }
        if (decision.action == AddAction::AlreadyAdding) {
            AC_LOG_DEBUG(kModule, "Store add deduplicated for app %u: job already in flight (gen=%llu).", req.appId,
                         static_cast<unsigned long long>(decision.generation));
            return;
        }
        if (decision.action != AddAction::StartJob) {
            return;
        }

        const std::uint32_t appId = req.appId;
        const std::uint64_t generation = decision.generation;
        const std::string deskDataDir = ac::backup::io::CachedDeskDataDir();

        AC_LOG_INFO(kModule, "Store add requested for app %u (gen=%llu); queueing AetherDesk sidecar.", appId,
                    static_cast<unsigned long long>(generation));

        const bool queued = workers::Submit([appId, generation, deskDataDir, &stopFlag]() {
            const SidecarRunResult res =
                RunSidecarAdd(appId, deskDataDir, stopFlag,
                              [appId, generation](const std::string& source, const std::string& message) {
                                  std::optional<AppUiSnapshot> updated;
                                  {
                                      std::lock_guard<std::mutex> lock(s_stateMutex);
                                      updated = s_stateMachine.OnJobProgress(appId, generation, source, message);
                                  }
                                  if (updated) {
                                      BroadcastSnapshotForApp(*updated);
                                  }
                              });

            std::optional<AppUiSnapshot> finalSnap;
            {
                std::lock_guard<std::mutex> lock(s_stateMutex);
                finalSnap = s_stateMachine.OnJobFinished(appId, generation, res.ok, res.source, res.message);
            }
            if (finalSnap) {
                BroadcastSnapshotForApp(*finalSnap);
            }
        });

        if (!queued) {
            AC_LOG_WARN(kModule, "Could not queue sidecar job for app %u (workers shutting down).", appId);
            std::optional<AppUiSnapshot> failSnap;
            {
                std::lock_guard<std::mutex> lock(s_stateMutex);
                failSnap = s_stateMachine.OnJobFinished(appId, generation, false, "", "Worker queue unavailable.");
            }
            if (failSnap) {
                BroadcastSnapshotForApp(*failSnap);
            }
        }
    }
}

void TryAttachIfStorePage(const std::string& targetId, std::string_view type, std::string_view url) {
    if (targetId.empty() || !s_enabled.load(std::memory_order_acquire)) {
        return;
    }

    const std::uint32_t appId = cdp::ExtractStoreAppId(url);
    bool shouldAttach = false;
    std::vector<std::string> navigatedSessions;

    {
        std::lock_guard<std::mutex> lock(s_sessionsMutex);
        bool alreadyAttached = false;
        for (auto& [sid, info] : s_sessions) {
            if (info.targetId == targetId) {
                alreadyAttached = true;
                const bool changedToStore = (appId != 0 && info.appId != appId);
                info.appId = appId;
                if (changedToStore) {
                    navigatedSessions.push_back(sid);
                }
            }
        }
        const bool pending = s_pendingAttachTargets.find(targetId) != s_pendingAttachTargets.end();
        if (ShouldAttachToStoreTarget(type, url, alreadyAttached || pending)) {
            s_pendingAttachTargets.insert(targetId);
            shouldAttach = true;
        }
    }

    if (shouldAttach) {
        AC_LOG_INFO(kModule, "Discovered Steam Store page target=%s app=%u; attaching.", targetId.c_str(), appId);
        SendCdpCommand("Target.attachToTarget", "{\"targetId\":\"" + json::Escape(targetId) + "\",\"flatten\":true}");
    }

    if (!navigatedSessions.empty()) {
        static const std::string kEscapedScript = json::Escape(kStoreButtonJs);
        for (const auto& sid : navigatedSessions) {
            AC_LOG_INFO(kModule, "Target navigated to store app %u (session=%s); ensuring button script.", appId,
                        sid.c_str());
            SendCdpCommand("Runtime.evaluate", "{\"expression\":\"" + kEscapedScript + "\"}", sid);
        }
    }
}

void HandleCdpMessage(std::string_view message, std::atomic<bool>& stopFlag) {
    std::string method;
    if (!json::ReadStringField(message, "method", method)) {
        std::string errMsg;
        if (ParseCdpErrorSummary(message, errMsg)) {
            AC_LOG_WARN(kModule, "CDP command returned error: %s", errMsg.c_str());
        }
        return; // Command ack or non-event frame
    }

    if (method == "Target.targetCreated" || method == "Target.targetInfoChanged") {
        std::string targetId;
        std::string type;
        std::string url;
        if (!json::ReadStringField(message, "targetId", targetId) || !json::ReadStringField(message, "url", url)) {
            return;
        }
        (void)json::ReadStringField(message, "type", type);
        TryAttachIfStorePage(targetId, type, url);
        return;
    }

    if (method == "Target.attachedToTarget") {
        std::string sessionId;
        std::string targetId;
        std::string type;
        std::string url;
        if (!json::ReadStringField(message, "sessionId", sessionId)) {
            return;
        }
        (void)json::ReadStringField(message, "targetId", targetId);
        (void)json::ReadStringField(message, "type", type);
        (void)json::ReadStringField(message, "url", url);

        if (!targetId.empty()) {
            std::lock_guard<std::mutex> lock(s_sessionsMutex);
            s_pendingAttachTargets.erase(targetId);
        }

        if (ShouldResumeWaitingDebugger(message)) {
            SendCdpCommand("Runtime.runIfWaitingForDebugger", "{}", sessionId);
        }

        if (type != "page") {
            return;
        }

        const std::uint32_t appId = cdp::ExtractStoreAppId(url);
        {
            std::lock_guard<std::mutex> lock(s_sessionsMutex);
            s_sessions[sessionId] = AttachedSession{targetId, appId};
        }
        AC_LOG_INFO(kModule, "Attached to store page session=%s target=%s app=%u.", sessionId.c_str(), targetId.c_str(),
                    appId);
        InstrumentPageSession(sessionId, appId);
        return;
    }

    if (method == "Target.targetDestroyed") {
        std::string targetId;
        if (json::ReadStringField(message, "targetId", targetId)) {
            std::lock_guard<std::mutex> lock(s_sessionsMutex);
            s_pendingAttachTargets.erase(targetId);
            for (auto it = s_sessions.begin(); it != s_sessions.end();) {
                if (it->second.targetId == targetId) {
                    it = s_sessions.erase(it);
                } else {
                    ++it;
                }
            }
        }
        return;
    }

    if (method == "Target.detachedFromTarget") {
        std::string sessionId;
        if (json::ReadStringField(message, "sessionId", sessionId)) {
            std::lock_guard<std::mutex> lock(s_sessionsMutex);
            s_sessions.erase(sessionId);
        }
        return;
    }

    if (method == "Runtime.bindingCalled") {
        std::string sessionId;
        std::string name;
        std::string payload;
        if (!json::ReadStringField(message, "sessionId", sessionId) || !json::ReadStringField(message, "name", name) ||
            !json::ReadStringField(message, "payload", payload)) {
            return;
        }
        if (name != "__aetherStoreBridge") {
            return;
        }
        HandleBindingCall(sessionId, payload, stopFlag);
    }
}

void RunCdpSession(const cdp::WsUrlParts& parts, std::atomic<bool>& stopFlag) {
    HINTERNET hSession = WinHttpOpen(L"AetherCore-CDP/1.0", WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_NO_PROXY_NAME,
                                     WINHTTP_NO_PROXY_BYPASS, 0);
    if (!hSession) {
        return;
    }
    WinHttpSetTimeouts(hSession, 3000, 3000, 3000, 0);

    const std::wstring hostWide = strings::Widen(parts.host);
    const std::wstring pathWide = strings::Widen(parts.path);
    HINTERNET hConnect = WinHttpConnect(hSession, hostWide.c_str(), parts.port, 0);
    HINTERNET hRequest = hConnect ? WinHttpOpenRequest(hConnect, L"GET", pathWide.c_str(), nullptr, WINHTTP_NO_REFERER,
                                                       WINHTTP_DEFAULT_ACCEPT_TYPES, 0)
                                  : nullptr;
    HINTERNET hWs = nullptr;

    if (hRequest && WinHttpSetOption(hRequest, WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET, nullptr, 0) &&
        WinHttpSendRequest(hRequest, WINHTTP_NO_ADDITIONAL_HEADERS, 0, WINHTTP_NO_REQUEST_DATA, 0, 0, 0) &&
        WinHttpReceiveResponse(hRequest, nullptr)) {
        hWs = WinHttpWebSocketCompleteUpgrade(hRequest, 0);
    }

    if (hRequest) {
        WinHttpCloseHandle(hRequest);
        hRequest = nullptr;
    }

    if (!hWs) {
        AC_LOG_WARN(kModule, "Failed to upgrade CDP WebSocket ws://%s:%u%s (err=%lu).", parts.host.c_str(),
                    static_cast<unsigned>(parts.port), parts.path.c_str(), static_cast<unsigned long>(GetLastError()));
        if (hConnect) {
            WinHttpCloseHandle(hConnect);
        }
        WinHttpCloseHandle(hSession);
        return;
    }

    {
        std::lock_guard<std::mutex> lock(s_sendMutex);
        s_wsHandle = hWs;
    }
    AC_LOG_INFO(kModule, "Connected to Steam CEF CDP at ws://%s:%u%s.", parts.host.c_str(),
                static_cast<unsigned>(parts.port), parts.path.c_str());

    // Passive target discovery only: Target.setAutoAttach on the browser
    // target pauses Steam's internal popup windows (SP DesktopLoginWindow_uid0)
    // and causes infinite loading at startup.
    SendCdpCommand("Target.setDiscoverTargets", "{\"discover\":true}");

    std::string messageBuf;
    bool droppingOversized = false;
    std::vector<char> chunk(16384);

    while (!stopFlag.load(std::memory_order_acquire)) {
        DWORD bytesRead = 0;
        WINHTTP_WEB_SOCKET_BUFFER_TYPE bufType = WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE;
        const DWORD err =
            WinHttpWebSocketReceive(hWs, chunk.data(), static_cast<DWORD>(chunk.size()), &bytesRead, &bufType);
        if (err != NO_ERROR) {
            AC_LOG_INFO(kModule, "CDP WebSocket closed/disconnected (err=%lu); will reconnect.",
                        static_cast<unsigned long>(err));
            break;
        }
        if (bufType == WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE) {
            AC_LOG_INFO(kModule, "CDP WebSocket received close frame; will reconnect.");
            break;
        }
        if (bufType == WINHTTP_WEB_SOCKET_UTF8_FRAGMENT_BUFFER_TYPE ||
            bufType == WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE) {
            if (droppingOversized) {
                if (bufType == WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE) {
                    droppingOversized = false;
                }
                continue;
            }
            if (messageBuf.size() + bytesRead <= kMaxCdpFrameBytes) {
                messageBuf.append(chunk.data(), bytesRead);
            } else {
                messageBuf.clear();
                droppingOversized = (bufType == WINHTTP_WEB_SOCKET_UTF8_FRAGMENT_BUFFER_TYPE);
                AC_LOG_WARN(kModule, "Dropped oversized CDP frame (>4 MiB).");
                continue;
            }
            if (bufType == WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE) {
                HandleCdpMessage(messageBuf, stopFlag);
                messageBuf.clear();
            }
        }
    }

    {
        std::lock_guard<std::mutex> lock(s_sendMutex);
        s_wsHandle = nullptr;
    }
    {
        std::lock_guard<std::mutex> lock(s_sessionsMutex);
        s_sessions.clear();
        s_pendingAttachTargets.clear();
    }
    WinHttpWebSocketClose(hWs, WINHTTP_WEB_SOCKET_SUCCESS_CLOSE_STATUS, nullptr, 0);
    WinHttpCloseHandle(hWs);
    WinHttpCloseHandle(hConnect);
    WinHttpCloseHandle(hSession);
}

void SleepInterruptible(std::atomic<bool>& stopFlag, int totalMs) {
    int slept = 0;
    while (slept < totalMs && !stopFlag.load(std::memory_order_acquire)) {
        const int step = (totalMs - slept < 100) ? (totalMs - slept) : 100;
        std::this_thread::sleep_for(std::chrono::milliseconds(step));
        slept += step;
    }
}

void BridgeWorkerLoop(std::atomic<bool>& stopFlag) {
    AC_LOG_INFO(kModule, "Store UI CDP bridge worker started.");
    int backoffMs = 500;
    bool loggedWait = false;

    while (!stopFlag.load(std::memory_order_acquire)) {
        const std::uint16_t port = cdp::DiscoverActiveCdpPort();
        std::string versionJson;
        if (!HttpGetLoopback(port, L"/json/version", versionJson)) {
            if (!loggedWait) {
                AC_LOG_INFO(
                    kModule,
                    "Waiting for Steam CEF CDP on 127.0.0.1:%u (restart Steam once if marker was just created).",
                    static_cast<unsigned>(port));
                loggedWait = true;
            }
            SleepInterruptible(stopFlag, backoffMs);
            backoffMs = (backoffMs < 5000) ? (backoffMs * 2) : 5000;
            continue;
        }

        const std::string wsUrl = cdp::ParseCdpBrowserWsUrl(versionJson);
        cdp::WsUrlParts parts;
        if (wsUrl.empty() || !cdp::ParseWsUrl(wsUrl, parts)) {
            AC_LOG_WARN_ONCE(kModule,
                             "127.0.0.1:%u answered /json/version without a valid loopback CDP WebSocket URL (port may "
                             "be used by another app).",
                             static_cast<unsigned>(port));
            SleepInterruptible(stopFlag, 5000);
            continue;
        }

        backoffMs = 500;
        loggedWait = false;
        RunCdpSession(parts, stopFlag);
        SleepInterruptible(stopFlag, 1000);
    }

    AC_LOG_INFO(kModule, "Store UI CDP bridge worker stopped.");
}

} // namespace

void StartBridge() {
    s_enabled.store(true, std::memory_order_release);
    if (s_started.exchange(true, std::memory_order_acq_rel)) {
        return;
    }
    if (!workers::StartWorker("steamui_store", BridgeWorkerLoop)) {
        s_started.store(false, std::memory_order_release);
        AC_LOG_WARN(kModule, "Could not start steamui_store worker.");
    }
}

void OnSettingChanged(bool enabled) {
    s_enabled.store(enabled, std::memory_order_release);
    if (enabled) {
        StartBridge();
        std::vector<std::string> sessions;
        {
            std::lock_guard<std::mutex> lock(s_sessionsMutex);
            for (const auto& [sid, info] : s_sessions) {
                if (info.appId != 0) {
                    sessions.push_back(sid);
                }
            }
        }
        static const std::string kEscapedScript = json::Escape(kStoreButtonJs);
        for (const auto& sid : sessions) {
            SendCdpCommand("Runtime.evaluate", "{\"expression\":\"" + kEscapedScript + "\"}", sid);
        }
        return;
    }

    std::vector<std::string> sessions;
    {
        std::lock_guard<std::mutex> lock(s_sessionsMutex);
        for (const auto& [sid, info] : s_sessions) {
            sessions.push_back(sid);
        }
    }
    constexpr std::string_view kRemoveExpr = "var b=document.getElementById('aether-store-add-btn');if(b)b.remove();";
    const std::string params = "{\"expression\":\"" + json::Escape(kRemoveExpr) + "\"}";
    for (const auto& sid : sessions) {
        SendCdpCommand("Runtime.evaluate", params, sid);
    }
    AC_LOG_INFO(kModule, "Steam Store Add button disabled; removed button from %zu session(s).", sessions.size());
}

void OnLibraryChanged() {
    {
        std::lock_guard<std::mutex> lock(s_stateMutex);
        s_stateMachine.ReconcileLibrary([](std::uint32_t id) { return luadata::HasDepot(id); });
    }

    std::vector<std::pair<std::string, std::uint32_t>> activeSessions;
    {
        std::lock_guard<std::mutex> lock(s_sessionsMutex);
        activeSessions.reserve(s_sessions.size());
        for (const auto& [sid, info] : s_sessions) {
            if (info.appId != 0) {
                activeSessions.emplace_back(sid, info.appId);
            }
        }
    }
    if (activeSessions.empty()) {
        return;
    }

    for (const auto& [sid, appId] : activeSessions) {
        const bool inLibrary = luadata::HasDepot(appId);
        AppUiSnapshot snap;
        {
            std::lock_guard<std::mutex> lock(s_stateMutex);
            snap = s_stateMachine.QueryStatus(appId, inLibrary);
        }
        PushSnapshotToSession(sid, snap);
    }
    AC_LOG_DEBUG(kModule, "Library changed; synced %zu open store session(s).", activeSessions.size());
}

} // namespace ac::steamui::store
