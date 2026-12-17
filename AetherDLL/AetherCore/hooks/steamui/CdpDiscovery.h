#pragma once

#include <cctype>
#include <cstdint>
#include <string>
#include <string_view>

namespace ac::steamui::cdp {

inline constexpr std::uint16_t kDefaultCdpPort = 8080;
inline constexpr std::string_view kMarkerName = ".cef-enable-remote-debugging";

struct WsUrlParts {
    std::string host;
    std::uint16_t port = 0;
    std::string path;
};

namespace detail {

inline bool EqualsIgnoreCase(std::string_view a, std::string_view b) {
    if (a.size() != b.size()) {
        return false;
    }
    for (std::size_t i = 0; i < a.size(); ++i) {
        const auto ca = static_cast<unsigned char>(a[i]);
        const auto cb = static_cast<unsigned char>(b[i]);
        if (std::tolower(ca) != std::tolower(cb)) {
            return false;
        }
    }
    return true;
}

inline std::uint16_t ParsePortDigits(std::string_view s) {
    if (s.empty()) {
        return 0;
    }
    std::uint32_t value = 0;
    for (const char c : s) {
        if (c < '0' || c > '9') {
            return 0;
        }
        value = value * 10u + static_cast<std::uint32_t>(c - '0');
        if (value > 65535u) {
            return 0;
        }
    }
    return static_cast<std::uint16_t>(value);
}

inline bool IsLoopbackHost(std::string_view host) {
    return EqualsIgnoreCase(host, "127.0.0.1") || EqualsIgnoreCase(host, "localhost") || host == "[::1]";
}

} // namespace detail

// Extracts `--remote-debugging-port=<N>` or `--remote-debugging-port <N>` from
// a command line string. Returns 0 when absent or out of 1..65535.
inline std::uint16_t ParseRemoteDebuggingPort(std::string_view cmdLine) {
    constexpr std::string_view kFlag = "--remote-debugging-port";
    std::size_t pos = 0;
    while ((pos = cmdLine.find(kFlag, pos)) != std::string_view::npos) {
        std::size_t after = pos + kFlag.size();
        if (after >= cmdLine.size()) {
            return 0;
        }
        if (cmdLine[after] == '=') {
            ++after;
        } else if (cmdLine[after] == ' ' || cmdLine[after] == '\t') {
            while (after < cmdLine.size() && (cmdLine[after] == ' ' || cmdLine[after] == '\t')) {
                ++after;
            }
        } else {
            pos = after;
            continue;
        }
        std::size_t end = after;
        while (end < cmdLine.size() && cmdLine[end] >= '0' && cmdLine[end] <= '9') {
            ++end;
        }
        const std::uint16_t port = detail::ParsePortDigits(cmdLine.substr(after, end - after));
        if (port != 0) {
            return port;
        }
        pos = end;
    }
    return 0;
}

// Extracts the numeric Steam AppID from a canonical Steam Store app URL
// (`http(s)://store.steampowered.com/app/<id>...`). Strict host check prevents
// matching lookalike domains or query parameters.
inline std::uint32_t ExtractStoreAppId(std::string_view url) {
    std::size_t hostStart = 0;
    if (url.size() >= 8 && detail::EqualsIgnoreCase(url.substr(0, 8), "https://")) {
        hostStart = 8;
    } else if (url.size() >= 7 && detail::EqualsIgnoreCase(url.substr(0, 7), "http://")) {
        hostStart = 7;
    } else {
        return 0;
    }

    const std::size_t pathStart = url.find('/', hostStart);
    if (pathStart == std::string_view::npos) {
        return 0;
    }
    const std::string_view host = url.substr(hostStart, pathStart - hostStart);
    if (!detail::EqualsIgnoreCase(host, "store.steampowered.com")) {
        return 0;
    }

    const std::string_view path = url.substr(pathStart);
    constexpr std::string_view kPrefix = "/app/";
    if (path.size() <= kPrefix.size() || !detail::EqualsIgnoreCase(path.substr(0, kPrefix.size()), kPrefix)) {
        return 0;
    }

    std::size_t i = kPrefix.size();
    std::uint64_t appId = 0;
    std::size_t digits = 0;
    while (i < path.size() && path[i] >= '0' && path[i] <= '9') {
        appId = appId * 10u + static_cast<std::uint64_t>(path[i] - '0');
        if (appId > 0xFFFFFFFFull) {
            return 0;
        }
        ++i;
        ++digits;
    }
    if (digits == 0 || appId == 0) {
        return 0;
    }
    if (i < path.size() && path[i] != '/' && path[i] != '?' && path[i] != '#') {
        return 0;
    }
    return static_cast<std::uint32_t>(appId);
}

// Splits `ws://host:port/path` into components for WinHTTP. Rejects non-ws
// schemes, missing/zero ports, or empty paths.
inline bool ParseWsUrl(std::string_view wsUrl, WsUrlParts& out) {
    constexpr std::string_view kScheme = "ws://";
    if (wsUrl.size() <= kScheme.size() || !detail::EqualsIgnoreCase(wsUrl.substr(0, kScheme.size()), kScheme)) {
        return false;
    }
    const std::string_view rest = wsUrl.substr(kScheme.size());
    const std::size_t slash = rest.find('/');
    if (slash == std::string_view::npos) {
        return false;
    }
    const std::string_view authority = rest.substr(0, slash);
    const std::size_t colon = authority.rfind(':');
    if (colon == std::string_view::npos || colon == 0 || colon + 1 >= authority.size()) {
        return false;
    }
    const std::uint16_t port = detail::ParsePortDigits(authority.substr(colon + 1));
    if (port == 0) {
        return false;
    }
    out.host = std::string(authority.substr(0, colon));
    out.port = port;
    out.path = std::string(rest.substr(slash));
    return !out.host.empty() && !out.path.empty();
}

// Extracts the loopback `webSocketDebuggerUrl` from CDP `/json/version`.
inline std::string ParseCdpBrowserWsUrl(std::string_view versionJson) {
    constexpr std::string_view kKey = "\"webSocketDebuggerUrl\"";
    const std::size_t keyPos = versionJson.find(kKey);
    if (keyPos == std::string_view::npos) {
        return {};
    }
    std::size_t p = versionJson.find(':', keyPos + kKey.size());
    if (p == std::string_view::npos) {
        return {};
    }
    ++p;
    while (p < versionJson.size() &&
           (versionJson[p] == ' ' || versionJson[p] == '\t' || versionJson[p] == '\r' || versionJson[p] == '\n')) {
        ++p;
    }
    if (p >= versionJson.size() || versionJson[p] != '"') {
        return {};
    }
    ++p;
    std::string url;
    while (p < versionJson.size() && versionJson[p] != '"') {
        if (versionJson[p] == '\\' && p + 1 < versionJson.size()) {
            const char next = versionJson[p + 1];
            if (next == '/' || next == '\\' || next == '"') {
                url.push_back(next);
                p += 2;
                continue;
            }
        }
        url.push_back(versionJson[p]);
        ++p;
    }
    if (p >= versionJson.size()) {
        return {};
    }
    WsUrlParts parts;
    if (!ParseWsUrl(url, parts) || !detail::IsLoopbackHost(parts.host)) {
        return {};
    }
    return url;
}

// Ensures `<steamInstallPath>\.cef-enable-remote-debugging` exists as an NTFS
// directory junction pointing to a nonexistent target so Steam self-enables
// CEF remote debugging without a CreateProcess timing race, while surviving
// Millennium's `std::filesystem::exists` cleanup. Returns true if the junction
// is present after the call.
bool EnsureCdpMarkerJunction(const std::string& steamInstallPath);

// Scans active `steamwebhelper.exe` processes for `--remote-debugging-port=<N>`
// and returns that port when found, or `kDefaultCdpPort` (8080) otherwise.
std::uint16_t DiscoverActiveCdpPort();

} // namespace ac::steamui::cdp
