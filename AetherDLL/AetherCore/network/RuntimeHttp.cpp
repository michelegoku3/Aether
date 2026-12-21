#include "pch.h"
#include "network/RuntimeHttp.h"
#include "utils/Strings.h"

#include <winhttp.h>

#include <algorithm>
#include <array>
#include <cctype>
#include <string>
#include <vector>

#include "core/AetherCoreState.h"
#include "core/Constants.h"
#include "core/Logger.h"

#pragma comment(lib, "winhttp.lib")

namespace ac::http {
namespace {

constexpr const char* kModule = "Http";
// Budgets live in core/Constants.h (single tunable file); aliases keep call
// sites short without re-declaring values.
constexpr std::size_t kLuaMaxBodyBytes = constants::kHttpMaxBodyBytes;
constexpr DWORD kTimeoutMs = constants::kHttpTimeoutMs;

// Baseline hosts always reachable (manifest sources used by manifest scripts).
constexpr std::array<std::string_view, 3> kBaselineHosts = {
    "raw.githubusercontent.com",
    "cdn.jsdelivr.net",
    "manifesthub1.filegear-sg.me",
};

struct Handle {
    HINTERNET h = nullptr;
    explicit Handle(HINTERNET handle = nullptr) : h(handle) {}
    ~Handle() {
        if (h)
            WinHttpCloseHandle(h);
    }
    Handle(const Handle&) = delete;
    Handle& operator=(const Handle&) = delete;
    explicit operator bool() const { return h != nullptr; }
};

using strings::EqualsIgnoreCase;

// Extracts the host portion of an http(s) URL (no scheme, port, or path).
using strings::ExtractHost;

bool IsHostAllowed(std::string_view host) {
    const auto settings = Settings::Snapshot();
    if (host.empty())
        return false;
    for (auto h : kBaselineHosts) {
        if (EqualsIgnoreCase(host, h))
            return true;
    }
    for (const auto& h : settings->httpAllowlistExtra) {
        if (EqualsIgnoreCase(host, h))
            return true;
    }
    return false;
}

// Converts a UTF-8 narrow string to a wide string using the Windows API.
// A byte-by-byte copy (std::wstring(s.begin(), s.end())) would mangle any
// non-ASCII character by treating each UTF-8 continuation byte as a separate
// wchar_t, producing bogus host/path strings for WinHTTP.
using strings::Widen;

std::wstring JoinHeaders(const std::vector<std::string>& headers) {
    if (headers.empty())
        return {};
    std::string joined;
    for (const auto& h : headers) {
        if (h.empty())
            continue;
        joined += h;
        joined += "\r\n";
    }
    return Widen(joined);
}

// Performs the actual request with the given total timeout. No allowlist check
// — callers that need the gate apply it first.
Response Request(std::wstring_view method, std::string_view url, DWORD timeoutMs, std::wstring_view userAgent,
                 std::string_view requestBody, const std::vector<std::string>& headers, std::size_t maxBodyBytes) {
    Response out;

    std::string_view host = ExtractHost(url);
    if (host.empty()) {
        AC_LOG_WARN_ONCE(kModule, "HTTP request rejected: invalid/unsupported authority (userinfo is forbidden).");
        return out;
    }

    std::string_view rest = url;
    bool https = true;
    if (EqualsIgnoreCase(rest.substr(0, 8), "https://")) {
        rest.remove_prefix(8);
        https = true;
    } else if (EqualsIgnoreCase(rest.substr(0, 7), "http://")) {
        rest.remove_prefix(7);
        https = false;
    }
    std::size_t slash = rest.find('/');
    std::string_view path = (slash == std::string_view::npos) ? "/" : rest.substr(slash);

    std::wstring wHost = Widen(host);
    std::wstring wPath = Widen(path);
    INTERNET_PORT port = https ? INTERNET_DEFAULT_HTTPS_PORT : INTERNET_DEFAULT_HTTP_PORT;

    std::wstring ua = userAgent.empty() ? std::wstring(L"AetherCore/1.0") : std::wstring(userAgent);
    std::wstring wHeaders = JoinHeaders(headers);
    std::wstring wMethod = method.empty() ? std::wstring(L"GET") : std::wstring(method);
    Handle session(
        WinHttpOpen(ua.c_str(), WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_NO_PROXY_NAME, WINHTTP_NO_PROXY_BYPASS, 0));
    if (!session)
        return out;
    // WinHttpSetTimeouts takes int ms; configured values are small (< 2^31).
    const int timeoutInt = static_cast<int>(timeoutMs);
    WinHttpSetTimeouts(session.h, timeoutInt, timeoutInt, timeoutInt, timeoutInt);

    Handle connect(WinHttpConnect(session.h, wHost.c_str(), port, 0));
    if (!connect)
        return out;

    Handle request(WinHttpOpenRequest(connect.h, wMethod.c_str(), wPath.c_str(), nullptr, WINHTTP_NO_REFERER,
                                      WINHTTP_DEFAULT_ACCEPT_TYPES, https ? WINHTTP_FLAG_SECURE : 0));
    if (!request)
        return out;

    const wchar_t* hdrPtr = wHeaders.empty() ? WINHTTP_NO_ADDITIONAL_HEADERS : wHeaders.c_str();
    DWORD hdrLen = wHeaders.empty() ? 0 : static_cast<DWORD>(wHeaders.size());
    LPVOID bodyPtr = requestBody.empty() ? WINHTTP_NO_REQUEST_DATA : const_cast<char*>(requestBody.data());
    DWORD bodyLen = static_cast<DWORD>(requestBody.size());

    if (!WinHttpSendRequest(request.h, hdrPtr, hdrLen, bodyPtr, bodyLen, bodyLen, 0) ||
        !WinHttpReceiveResponse(request.h, nullptr)) {
        return out;
    }

    DWORD status = 0, statusSize = sizeof(status);
    WinHttpQueryHeaders(request.h, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_HEADER_NAME_BY_INDEX,
                        &status, &statusSize, WINHTTP_NO_HEADER_INDEX);

    std::string body;
    while (true) {
        DWORD avail = 0;
        if (!WinHttpQueryDataAvailable(request.h, &avail) || avail == 0)
            break;
        if (body.size() + avail > maxBodyBytes) {
            AC_LOG_WARN(kModule, "Body exceeds configured cap (%llu bytes); aborting.",
                        static_cast<unsigned long long>(maxBodyBytes));
            return out; // networkError stays true: caller sees a failed fetch
        }
        std::vector<char> chunk(avail);
        DWORD read = 0;
        if (!WinHttpReadData(request.h, chunk.data(), avail, &read) || read == 0)
            break;
        body.append(chunk.data(), read);
    }

    out.networkError = false;
    out.status = static_cast<int>(status);
    out.body = std::move(body);
    return out;
}

} // namespace

// Lua-facing entry points allow HTTPS only. Plaintext HTTP would expose
// tokens and eticket payloads to passive observers; internal callers that
// need plain HTTP (pattern mirrors on controlled infrastructure) must use
// GetUnchecked explicitly. The 403 mimic keeps gate probing indistinguishable
// from a server refusal; only the host (never path/query, which may carry
// tokens) is logged.
Response Get(std::string_view url) {
    if (!EqualsIgnoreCase(url.substr(0, 8), "https://")) {
        AC_LOG_WARN(kModule, "Blocked non-HTTPS Lua fetch (scheme must be https).");
        Response out;
        out.networkError = false;
        out.status = 403;
        return out;
    }
    std::string_view host = ExtractHost(url);
    if (!IsHostAllowed(host)) {
        // Blocked: mimic a server refusal so scripts can't probe the gate.
        AC_LOG_WARN(kModule, "Blocked host '%.*s'.", static_cast<int>(host.size()), host.data());
        Response out;
        out.networkError = false;
        out.status = 403;
        return out;
    }
    return Request(L"GET", url, kTimeoutMs, L"AetherCore/1.0", {}, {}, kLuaMaxBodyBytes);
}

Response Post(std::string_view url, std::string_view body, const std::vector<std::string>& extraHeaders) {
    if (!EqualsIgnoreCase(url.substr(0, 8), "https://")) {
        AC_LOG_WARN(kModule, "Blocked non-HTTPS Lua backend (scheme must be https).");
        Response out;
        out.networkError = false;
        out.status = 403;
        return out;
    }
    std::string_view host = ExtractHost(url);
    if (!IsHostAllowed(host)) {
        AC_LOG_WARN(kModule, "Blocked host '%.*s'.", static_cast<int>(host.size()), host.data());
        Response out;
        out.networkError = false;
        out.status = 403;
        return out;
    }
    return Request(L"POST", url, kTimeoutMs, L"AetherCore/1.0", body, extraHeaders, kLuaMaxBodyBytes);
}

Response GetUnchecked(std::string_view url, int timeoutSec, std::wstring_view userAgent) {
    DWORD ms = timeoutSec > 0 ? static_cast<DWORD>(timeoutSec) * 1000u : kTimeoutMs;
    return Request(L"GET", url, ms, userAgent, {}, {}, kLuaMaxBodyBytes);
}

Response HeadUnchecked(std::string_view url, int timeoutSec, std::wstring_view userAgent) {
    DWORD ms = timeoutSec > 0 ? static_cast<DWORD>(timeoutSec) * 1000u : kTimeoutMs;
    return Request(L"HEAD", url, ms, userAgent, {}, {}, 0);
}

Response GetUncheckedWithHeaders(std::string_view url, int timeoutSec, const std::vector<std::string>& headers,
                                 std::wstring_view userAgent, std::size_t maxBodyBytes) {
    DWORD ms = timeoutSec > 0 ? static_cast<DWORD>(timeoutSec) * 1000u : kTimeoutMs;
    return Request(L"GET", url, ms, userAgent, {}, headers, maxBodyBytes);
}

} // namespace ac::http
