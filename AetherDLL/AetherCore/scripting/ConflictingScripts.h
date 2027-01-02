#pragma once

// ---------------------------------------------------------------------------
// Conflicting third-party stplug-in script detection and removal.
//
// Some third-party Steam tools drop override scripts (such as
// 00_LetUpdate_override.lua) into Steam\config\stplug-in. Because their
// 00_ prefix sorts first, they execute ahead of <appid>.lua files and
// monkey-patch globals like setManifestid, silently dropping manifest pins.
//
// Both AetherDLL (startup + DirWatch hot-reload) and AetherDesk (startup +
// DLL install) remove these files before they can affect Steam.
// ---------------------------------------------------------------------------

#include <array>
#include <filesystem>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

namespace ac::script {

inline constexpr std::array<std::string_view, 1> kConflictingScriptFilenames = {
    "00_letupdate_override.lua",
};

inline bool EqualsAsciiIgnoreCase(std::string_view a, std::string_view b) {
    if (a.size() != b.size())
        return false;
    for (std::size_t i = 0; i < a.size(); ++i) {
        auto lower = [](char c) -> char { return (c >= 'A' && c <= 'Z') ? static_cast<char>(c - 'A' + 'a') : c; };
        if (lower(a[i]) != lower(b[i]))
            return false;
    }
    return true;
}

inline bool IsConflictingScriptFilename(std::string_view fileName) {
    if (fileName.empty())
        return false;
    for (std::string_view candidate : kConflictingScriptFilenames) {
        if (EqualsAsciiIgnoreCase(fileName, candidate))
            return true;
    }
    return false;
}

inline bool IsConflictingScriptPath(const std::filesystem::path& path) {
    const auto u8name = path.filename().u8string();
    const std::string_view name(reinterpret_cast<const char*>(u8name.data()), u8name.size());
    return IsConflictingScriptFilename(name);
}

enum class ConflictRemovalOutcome {
    NotConflicting,
    Removed,
    AlreadyAbsent,
    SkippedDirectory,
    Failed,
};

struct ConflictRemovalResult {
    ConflictRemovalOutcome outcome = ConflictRemovalOutcome::NotConflicting;
    std::string errorMessage;
};

// Attempts to delete a known conflicting script file. Safe against concurrent
// deletion races (AlreadyAbsent), read-only attributes (clears and retries
// once), and directories sharing the same name (SkippedDirectory).
inline ConflictRemovalResult TryRemoveConflictingScript(const std::filesystem::path& path) {
    namespace fs = std::filesystem;
    if (!IsConflictingScriptPath(path))
        return {ConflictRemovalOutcome::NotConflicting, {}};

    std::error_code ec;
    const fs::file_status st = fs::symlink_status(path, ec);
    if (ec == std::errc::no_such_file_or_directory || (fs::status_known(st) && !fs::exists(st))) {
        return {ConflictRemovalOutcome::AlreadyAbsent, {}};
    }
    if (ec) {
        return {ConflictRemovalOutcome::Failed, ec.message()};
    }
    if (fs::is_directory(st)) {
        return {ConflictRemovalOutcome::SkippedDirectory, {}};
    }

    ec.clear();
    const bool removed = fs::remove(path, ec);
    if (!ec) {
        return {removed ? ConflictRemovalOutcome::Removed : ConflictRemovalOutcome::AlreadyAbsent, {}};
    }

    // Retry once after clearing the read-only attribute.
    std::error_code permEc;
    fs::permissions(path, fs::perms::owner_write, fs::perm_options::add, permEc);
    ec.clear();
    const bool retriedRemoved = fs::remove(path, ec);
    if (!ec) {
        return {retriedRemoved ? ConflictRemovalOutcome::Removed : ConflictRemovalOutcome::AlreadyAbsent, {}};
    }
    if (ec == std::errc::no_such_file_or_directory) {
        return {ConflictRemovalOutcome::AlreadyAbsent, {}};
    }
    return {ConflictRemovalOutcome::Failed, ec.message()};
}

// Collects all matching conflicting scripts in `dir` first, then removes them
// so the directory iterator is never mutated during traversal.
inline std::vector<std::pair<std::filesystem::path, ConflictRemovalResult>>
RemoveConflictingScriptsInDir(const std::filesystem::path& dir) {
    namespace fs = std::filesystem;
    std::vector<std::pair<fs::path, ConflictRemovalResult>> results;
    std::error_code ec;
    if (!fs::is_directory(dir, ec))
        return results;

    std::vector<fs::path> targets;
    for (const auto& entry : fs::directory_iterator(dir, ec)) {
        if (IsConflictingScriptPath(entry.path())) {
            targets.push_back(entry.path());
        }
    }
    for (const fs::path& target : targets) {
        results.emplace_back(target, TryRemoveConflictingScript(target));
    }
    return results;
}

} // namespace ac::script
