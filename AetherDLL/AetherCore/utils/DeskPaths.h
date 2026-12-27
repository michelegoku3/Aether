#pragma once
#include "utils/Strings.h"
#include "utils/WinFile.h"
#include <filesystem>
#include <fstream>
#include <string>
#include <system_error>
namespace ac::deskpaths {

// The pointer AetherDesk writes is a hint, not a guarantee: the portable data
// folder can be moved while AetherDesk is closed, so the target is validated
// before any consumer writes under it. A stale pointer must never be turned
// back into a folder: recreating it would leave an AetherData tree (and, worse,
// fresh backups) at the old location while the real one lives elsewhere.
enum class BridgeStatus : int {
    Absent = 0, // no pointer: AetherDesk never ran against this Steam install
    Ok = 1,
    Stale = 2, // the pointer names a folder that does not exist
};

struct Bridge {
    BridgeStatus status = BridgeStatus::Absent;
    std::string dataDir; // set only when status == Ok
    std::string rawPath; // trimmed pointer content, set when the file has one
};

inline const char* BridgeStatusName(BridgeStatus status) {
    switch (status) {
    case BridgeStatus::Ok:
        return "ok";
    case BridgeStatus::Stale:
        return "stale";
    default:
        return "absent";
    }
}

// Resolve once at startup; config and backup consumers share the same path.
inline std::string ReadDataDir(const std::filesystem::path& coreDir) {
    std::ifstream file(coreDir / "desk_path.cfg", std::ios::binary);
    std::string line;
    if (!std::getline(file, line))
        return {};
    if (line.compare(0, 3, "\xEF\xBB\xBF") == 0)
        line.erase(0, 3);
    line = strings::Trim(line);
    if (line.empty() || line.find('\0') != std::string::npos)
        return {};
    return line;
}

// Reads the pointer and validates its target. Existence is the whole rule: a
// folder the user emptied is still the data root, so content heuristics would
// report a move that never happened.
inline Bridge ResolveBridge(const std::filesystem::path& coreDir) {
    Bridge bridge;
    bridge.rawPath = ReadDataDir(coreDir);
    if (bridge.rawPath.empty())
        return bridge;
    std::error_code ec;
    if (!std::filesystem::is_directory(winfile::ToPath(bridge.rawPath), ec) || ec) {
        bridge.status = BridgeStatus::Stale;
        return bridge;
    }
    bridge.status = BridgeStatus::Ok;
    bridge.dataDir = bridge.rawPath;
    return bridge;
}

inline std::filesystem::path ConfigPath(const std::string& dataDir) {
    return winfile::ToPath(dataDir) / "config" / "aethercore.toml";
}
} // namespace ac::deskpaths
