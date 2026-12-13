#pragma once

#include <cstdint>
#include <filesystem>
#include <fstream>
#include <iterator>
#include <optional>
#include <string>
#include <unordered_map>
#include <vector>

#ifdef _WIN32
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <windows.h>
#endif

#include "utils/Paths.h"
#include "utils/Strings.h"
#include "utils/VdfText.h"
#include "utils/WinFile.h"

// ---------------------------------------------------------------------------
// Pure post-uninstall leftover folder cleanup policy.
//
// Header-only and g_state-free so core_unit tests verify every safety rule:
//   1. Never touch an app whose appmanifest_<id>.acf still exists in any
//      Steam library (atomic rewrite / update / reinstall).
//   2. Only accept a single-segment installdir parsed from an ACF file.
//   3. Require canonical direct-child containment under `<steamapps>/common/`
//      and reject symlinks / Windows reparse points (junctions).
//   4. Refuse removal if any OTHER active appmanifest_*.acf references the
//      same canonical folder.
// ---------------------------------------------------------------------------
namespace ac::cleanup::policy {

struct InstalledLocation {
    std::string steamAppsDir;
    std::string installDir;

    bool operator==(const InstalledLocation& other) const = default;
};

inline std::optional<std::uint32_t> AppIdFromAcfFileName(const std::string& fileName) {
    const std::string lower = paths::LowerAscii(fileName);
    constexpr const char* kPrefix = "appmanifest_";
    constexpr std::size_t kPrefixLen = 12;
    constexpr const char* kSuffix = ".acf";
    constexpr std::size_t kSuffixLen = 4;
    if (lower.size() <= kPrefixLen + kSuffixLen)
        return std::nullopt;
    if (lower.compare(0, kPrefixLen, kPrefix) != 0)
        return std::nullopt;
    if (lower.compare(lower.size() - kSuffixLen, kSuffixLen, kSuffix) != 0)
        return std::nullopt;

    const std::string digits = lower.substr(kPrefixLen, lower.size() - kPrefixLen - kSuffixLen);
    std::uint64_t value = 0;
    for (char ch : digits) {
        if (ch < '0' || ch > '9')
            return std::nullopt;
        value = value * 10 + static_cast<std::uint64_t>(ch - '0');
        if (value > 0xFFFFFFFFull)
            return std::nullopt;
    }
    if (value == 0)
        return std::nullopt;
    return static_cast<std::uint32_t>(value);
}

inline bool IsSafeInstallDirName(const std::string& dirName) {
    if (dirName.empty() || dirName == "." || dirName == "..")
        return false;
    for (unsigned char ch : dirName) {
        if (ch < 0x20 || ch == '/' || ch == '\\' || ch == ':')
            return false;
    }
    return true;
}

inline std::string ExtractInstallDir(const std::string& acfContent) {
    const auto values = vdf::ExtractQuotedValues(acfContent, "installdir");
    if (values.empty())
        return {};
    if (!IsSafeInstallDirName(values.front()))
        return {};
    return values.front();
}

inline bool IsReparsePointOrSymlink(const std::filesystem::path& path) {
    std::error_code ec;
    const auto st = std::filesystem::symlink_status(path, ec);
    if (ec || std::filesystem::is_symlink(st))
        return true;
#ifdef _WIN32
    const DWORD attrs = GetFileAttributesW(path.c_str());
    if (attrs == INVALID_FILE_ATTRIBUTES)
        return true;
    if ((attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0)
        return true;
#endif
    return false;
}

inline std::unordered_map<std::uint32_t, std::vector<InstalledLocation>>
ScanInstalledApps(const std::vector<std::string>& steamAppsDirs) {
    std::unordered_map<std::uint32_t, std::vector<InstalledLocation>> out;
    for (const std::string& dir : steamAppsDirs) {
        if (dir.empty())
            continue;
        std::error_code ec;
        const std::filesystem::path root = winfile::ToPath(dir);
        if (!std::filesystem::is_directory(root, ec) || ec)
            continue;
        for (const auto& entry : std::filesystem::directory_iterator(root, ec)) {
            if (ec)
                break;
            if (!entry.is_regular_file(ec) || ec)
                continue;
            const std::string name = strings::Narrow(entry.path().filename().wstring());
            const auto appId = AppIdFromAcfFileName(name);
            if (!appId)
                continue;
            std::ifstream input(entry.path(), std::ios::binary);
            if (!input.is_open())
                continue;
            const std::string content((std::istreambuf_iterator<char>(input)), std::istreambuf_iterator<char>());
            const std::string installDir = ExtractInstallDir(content);
            if (installDir.empty())
                continue;
            auto& locs = out[*appId];
            InstalledLocation loc{dir, installDir};
            if (std::find(locs.begin(), locs.end(), loc) == locs.end())
                locs.push_back(std::move(loc));
        }
    }
    return out;
}

inline std::vector<std::filesystem::path> CollectActiveGameDirs(const std::vector<std::string>& steamAppsDirs,
                                                                std::uint32_t targetAppId, bool& outTargetAcfPresent) {
    outTargetAcfPresent = false;
    std::vector<std::filesystem::path> active;
    for (const std::string& dir : steamAppsDirs) {
        if (dir.empty())
            continue;
        std::error_code ec;
        const std::filesystem::path root = winfile::ToPath(dir);
        if (!std::filesystem::is_directory(root, ec) || ec)
            continue;
        for (const auto& entry : std::filesystem::directory_iterator(root, ec)) {
            if (ec)
                break;
            if (!entry.is_regular_file(ec) || ec)
                continue;
            const std::string name = strings::Narrow(entry.path().filename().wstring());
            const auto appId = AppIdFromAcfFileName(name);
            if (!appId)
                continue;
            if (*appId == targetAppId) {
                outTargetAcfPresent = true;
                continue;
            }
            std::ifstream input(entry.path(), std::ios::binary);
            if (!input.is_open())
                continue;
            const std::string content((std::istreambuf_iterator<char>(input)), std::istreambuf_iterator<char>());
            const std::string installDir = ExtractInstallDir(content);
            if (installDir.empty())
                continue;
            std::error_code canonEc;
            const auto canon = std::filesystem::canonical(root / "common" / winfile::ToPath(installDir), canonEc);
            if (!canonEc)
                active.push_back(canon);
        }
    }
    return active;
}

inline bool VerifySafeLeftoverTarget(const std::filesystem::path& steamAppsDir, const std::string& installDir,
                                     const std::vector<std::filesystem::path>& activeCanonicalDirs,
                                     std::filesystem::path& outCanonicalTarget) {
    if (!IsSafeInstallDirName(installDir))
        return false;

    std::error_code ec;
    const std::filesystem::path commonDir = steamAppsDir / "common";
    const std::filesystem::path candidate = commonDir / winfile::ToPath(installDir);
    if (!std::filesystem::is_directory(candidate, ec) || ec)
        return false;
    if (IsReparsePointOrSymlink(candidate))
        return false;

    const std::filesystem::path canonCommon = std::filesystem::canonical(commonDir, ec);
    if (ec)
        return false;
    const std::filesystem::path canonCandidate = std::filesystem::canonical(candidate, ec);
    if (ec)
        return false;
    if (canonCandidate == canonCommon || canonCandidate.parent_path() != canonCommon)
        return false;

    for (const auto& active : activeCanonicalDirs) {
        if (active == canonCandidate)
            return false;
    }

    outCanonicalTarget = canonCandidate;
    return true;
}

} // namespace ac::cleanup::policy
