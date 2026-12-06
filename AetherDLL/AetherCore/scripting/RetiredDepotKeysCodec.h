#pragma once

#include <algorithm>
#include <cctype>
#include <charconv>
#include <cstddef>
#include <cstdint>
#include <optional>
#include <string>
#include <string_view>
#include <unordered_map>
#include <unordered_set>
#include <utility>
#include <vector>

#include "core/SteamTypes.h"

// ---------------------------------------------------------------------------
// Pure codec for `<AetherData>\state\retired_depot_keys.json` and ACF depot
// extraction. Header-only with no filesystem or logging dependencies so the
// parsing, serialization and ACF scanning rules stay unit-testable.
//
// Shared contract: `docs/shared_contracts.md`.
// Format: `{"version":1,"keys":{"<depot_id>":"<hex_key>",...}}`
// ---------------------------------------------------------------------------
namespace ac::retiredkeys {

inline bool IsValidHexKey(std::string_view hex) {
    if (hex.empty() || (hex.size() % 2) != 0)
        return false;
    for (const char ch : hex) {
        if (!std::isxdigit(static_cast<unsigned char>(ch)))
            return false;
    }
    return true;
}

inline std::optional<steam::AppId> ParsePositiveDepotId(std::string_view text) {
    if (text.empty())
        return std::nullopt;
    std::uint32_t value = 0;
    const auto [ptr, ec] = std::from_chars(text.data(), text.data() + text.size(), value);
    if (ec != std::errc{} || ptr != text.data() + text.size() || value == 0)
        return std::nullopt;
    return value;
}

inline std::string SerializeJson(const std::unordered_map<steam::AppId, std::string>& keys) {
    std::vector<std::pair<steam::AppId, std::string_view>> sorted;
    sorted.reserve(keys.size());
    for (const auto& [depotId, hexKey] : keys) {
        if (depotId != 0 && IsValidHexKey(hexKey))
            sorted.emplace_back(depotId, hexKey);
    }
    std::sort(sorted.begin(), sorted.end(), [](const auto& a, const auto& b) { return a.first < b.first; });

    std::string out = "{\"version\":1,\"keys\":{";
    for (std::size_t i = 0; i < sorted.size(); ++i) {
        if (i != 0)
            out.push_back(',');
        out.push_back('"');
        out.append(std::to_string(sorted[i].first));
        out.append("\":\"");
        out.append(sorted[i].second);
        out.push_back('"');
    }
    out.append("}}");
    return out;
}

namespace detail {

inline void SkipWs(std::string_view s, std::size_t& pos) {
    while (pos < s.size() && std::isspace(static_cast<unsigned char>(s[pos])))
        ++pos;
}

inline bool ParseJsonString(std::string_view s, std::size_t& pos, std::string& out) {
    SkipWs(s, pos);
    if (pos >= s.size() || s[pos] != '"')
        return false;
    ++pos;
    out.clear();
    while (pos < s.size()) {
        const char ch = s[pos++];
        if (ch == '"')
            return true;
        if (ch == '\\') {
            if (pos >= s.size())
                return false;
            out.push_back(s[pos++]);
        } else {
            out.push_back(ch);
        }
    }
    return false;
}

inline bool EqualsIgnoreCase(std::string_view a, std::string_view b) {
    if (a.size() != b.size())
        return false;
    for (std::size_t i = 0; i < a.size(); ++i) {
        if (std::tolower(static_cast<unsigned char>(a[i])) != std::tolower(static_cast<unsigned char>(b[i])))
            return false;
    }
    return true;
}

} // namespace detail

// Parses `{"version":1,"keys":{"250905":"<hex>",...}}`.
// Returns std::nullopt when the body is malformed or has no `"keys"` object.
// Individual malformed entries inside `"keys"` are skipped rather than failing
// the whole file so one bad line cannot block teardown of valid depots.
inline std::optional<std::unordered_map<steam::AppId, std::string>> ParseJson(std::string_view body) {
    const std::size_t keysTag = body.find("\"keys\"");
    if (keysTag == std::string_view::npos)
        return std::nullopt;

    std::size_t pos = keysTag + 6;
    detail::SkipWs(body, pos);
    if (pos >= body.size() || body[pos] != ':')
        return std::nullopt;
    ++pos;
    detail::SkipWs(body, pos);
    if (pos >= body.size() || body[pos] != '{')
        return std::nullopt;
    ++pos;

    std::unordered_map<steam::AppId, std::string> result;
    detail::SkipWs(body, pos);
    if (pos < body.size() && body[pos] == '}')
        return result;

    while (pos < body.size()) {
        std::string keyStr;
        if (!detail::ParseJsonString(body, pos, keyStr))
            return std::nullopt;
        detail::SkipWs(body, pos);
        if (pos >= body.size() || body[pos] != ':')
            return std::nullopt;
        ++pos;
        std::string valueStr;
        if (!detail::ParseJsonString(body, pos, valueStr))
            return std::nullopt;

        if (const auto depotId = ParsePositiveDepotId(keyStr); depotId && IsValidHexKey(valueStr))
            result[*depotId] = std::move(valueStr);

        detail::SkipWs(body, pos);
        if (pos >= body.size())
            return std::nullopt;
        if (body[pos] == '}')
            return result;
        if (body[pos] != ',')
            return std::nullopt;
        ++pos;
    }
    return std::nullopt;
}

// Extracts every depot id referenced in `InstalledDepots` or `MountedDepots`
// of a Valve text VDF `appmanifest_*.acf` file and inserts it into `out`.
inline void ExtractAcfReferencedDepots(std::string_view acfContent, std::unordered_set<steam::AppId>& out) {
    enum class Section { None, InstalledDepots, MountedDepots };

    Section section = Section::None;
    int braceDepth = 0;
    int sectionDepth = -1;
    std::string pendingKey;

    std::size_t pos = 0;
    while (pos < acfContent.size()) {
        const char ch = acfContent[pos];
        if (std::isspace(static_cast<unsigned char>(ch))) {
            ++pos;
            continue;
        }
        if (ch == '/' && pos + 1 < acfContent.size() && acfContent[pos + 1] == '/') {
            while (pos < acfContent.size() && acfContent[pos] != '\n')
                ++pos;
            continue;
        }
        if (ch == '{') {
            ++braceDepth;
            if (section == Section::None && braceDepth == 2) {
                if (detail::EqualsIgnoreCase(pendingKey, "InstalledDepots")) {
                    section = Section::InstalledDepots;
                    sectionDepth = braceDepth;
                } else if (detail::EqualsIgnoreCase(pendingKey, "MountedDepots")) {
                    section = Section::MountedDepots;
                    sectionDepth = braceDepth;
                }
            } else if (section == Section::InstalledDepots && braceDepth == sectionDepth + 1) {
                if (const auto depotId = ParsePositiveDepotId(pendingKey))
                    out.insert(*depotId);
            }
            pendingKey.clear();
            ++pos;
            continue;
        }
        if (ch == '}') {
            if (section != Section::None && braceDepth == sectionDepth) {
                section = Section::None;
                sectionDepth = -1;
            }
            if (braceDepth > 0)
                --braceDepth;
            pendingKey.clear();
            ++pos;
            continue;
        }
        if (ch == '"') {
            std::string token;
            if (!detail::ParseJsonString(acfContent, pos, token))
                break;
            if (section == Section::MountedDepots && braceDepth == sectionDepth) {
                if (pendingKey.empty()) {
                    pendingKey = std::move(token);
                } else {
                    // Key-value pair inside MountedDepots: `"250908" "gid"`.
                    if (const auto depotId = ParsePositiveDepotId(pendingKey))
                        out.insert(*depotId);
                    pendingKey.clear();
                }
            } else {
                pendingKey = std::move(token);
            }
            continue;
        }
        ++pos;
    }
}

} // namespace ac::retiredkeys
