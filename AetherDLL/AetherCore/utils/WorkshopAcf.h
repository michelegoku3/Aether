#pragma once

#include <cctype>
#include <charconv>
#include <cstddef>
#include <cstdint>
#include <filesystem>
#include <optional>
#include <string>
#include <string_view>
#include <unordered_set>
#include <vector>

#include "utils/VdfText.h"

// ---------------------------------------------------------------------------
// Steam appworkshop_<appid>.acf helpers.
//
// Extracts pending Workshop manifest GIDs (where WorkshopItemDetails lists a
// non-zero `latest_manifest` that differs from the installed `manifest`) so
// DirWatch can pre-fetch them before Steam calls GetManifestRequestCode.
//
// Header-only and pure: no Win32, no logging, no g_state.
// ---------------------------------------------------------------------------
namespace ac::workshopacf {

inline bool EqualsIgnoreCaseAscii(std::string_view a, std::string_view b) {
    if (a.size() != b.size())
        return false;
    for (std::size_t i = 0; i < a.size(); ++i) {
        if (std::tolower(static_cast<unsigned char>(a[i])) != std::tolower(static_cast<unsigned char>(b[i])))
            return false;
    }
    return true;
}

inline std::uint64_t ParseDecimalU64(std::string_view text) {
    if (text.empty())
        return 0;
    std::uint64_t value = 0;
    const char* begin = text.data();
    const char* end = text.data() + text.size();
    const auto [ptr, ec] = std::from_chars(begin, end, value, 10);
    if (ec != std::errc{} || ptr != end)
        return 0;
    return value;
}

// Returns the non-zero app ID when `path` is named `appworkshop_<appid>.acf`
// (case-insensitive prefix and extension), otherwise std::nullopt.
inline std::optional<std::uint32_t> AppIdFromWorkshopAcfPath(const std::filesystem::path& path) {
    if (!EqualsIgnoreCaseAscii(path.extension().string(), ".acf"))
        return std::nullopt;
    const std::string stem = path.stem().string();
    constexpr std::string_view kPrefix = "appworkshop_";
    if (stem.size() <= kPrefix.size())
        return std::nullopt;
    if (!EqualsIgnoreCaseAscii(std::string_view(stem).substr(0, kPrefix.size()), kPrefix))
        return std::nullopt;
    const std::string_view digits = std::string_view(stem).substr(kPrefix.size());
    for (const char ch : digits) {
        if (ch < '0' || ch > '9')
            return std::nullopt;
    }
    std::uint32_t appId = 0;
    const char* begin = digits.data();
    const char* end = digits.data() + digits.size();
    const auto [ptr, ec] = std::from_chars(begin, end, appId, 10);
    if (ec != std::errc{} || ptr != end || appId == 0)
        return std::nullopt;
    return appId;
}

// Extracts deduplicated pending Workshop manifest GIDs from an AppWorkshop VDF
// document, preserving first-seen order. Only entries inside
// `AppWorkshop.WorkshopItemDetails` are considered.
inline std::vector<std::uint64_t> ExtractPendingWorkshopManifests(std::string_view content) {
    std::vector<std::uint64_t> out;
    std::unordered_set<std::uint64_t> seen;

    int depth = 0;
    bool inDetails = false;
    std::string pendingSection;
    std::uint64_t installedGid = 0;
    std::uint64_t latestGid = 0;

    std::size_t lineStart = 0;
    while (lineStart <= content.size()) {
        std::size_t lineEnd = content.find('\n', lineStart);
        if (lineEnd == std::string_view::npos)
            lineEnd = content.size();
        std::string line(content.substr(lineStart, lineEnd - lineStart));
        if (!line.empty() && line.back() == '\r')
            line.pop_back();

        std::string key;
        std::string value;
        const vdf::LineKind kind = vdf::ParseLine(line, key, value);
        if (kind == vdf::LineKind::SectionKey) {
            pendingSection = key;
        } else if (kind == vdf::LineKind::KeyValue) {
            if (depth == 3 && inDetails) {
                if (EqualsIgnoreCaseAscii(key, "manifest")) {
                    installedGid = ParseDecimalU64(value);
                } else if (EqualsIgnoreCaseAscii(key, "latest_manifest")) {
                    latestGid = ParseDecimalU64(value);
                }
            }
        } else {
            std::size_t bracePos = 0;
            char brace = '\0';
            if (vdf::FindUnquotedBrace(line, bracePos, brace)) {
                if (brace == '{') {
                    ++depth;
                    if (depth == 2) {
                        inDetails = EqualsIgnoreCaseAscii(pendingSection, "WorkshopItemDetails");
                    } else if (depth == 3 && inDetails) {
                        installedGid = 0;
                        latestGid = 0;
                    }
                    pendingSection.clear();
                } else if (brace == '}') {
                    if (depth == 3 && inDetails) {
                        if (latestGid != 0 && latestGid != installedGid && seen.insert(latestGid).second) {
                            out.push_back(latestGid);
                        }
                        installedGid = 0;
                        latestGid = 0;
                    } else if (depth == 2) {
                        inDetails = false;
                    }
                    if (depth > 0)
                        --depth;
                    pendingSection.clear();
                }
            }
        }

        if (lineEnd == content.size())
            break;
        lineStart = lineEnd + 1;
    }

    return out;
}

} // namespace ac::workshopacf
