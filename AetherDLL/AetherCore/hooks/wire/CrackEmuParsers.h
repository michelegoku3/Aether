#pragma once

#include <cstdint>
#include <string>
#include <string_view>
#include <vector>

#include "hooks/wire/AchievementSchemaExport.h"

// ---------------------------------------------------------------------------
// CrackEmuParsers — pure parsers for emulator achievement/stat save files,
// crack marker classification, and Goldberg schema JSON export.
//
// Zero disk I/O, zero Win32 calls, zero globals. Used by Level 2 fallback
// (CrackAchievementWatcher) and launch-time crack detection.
// ---------------------------------------------------------------------------
namespace ac::achieve::emu {

struct ParsedUnlock {
    std::string apiName;
    std::uint32_t unlockTime = 0;
};

struct ParsedStat {
    std::string apiName;
    float value = 0.0f;
    bool isFloat = false;
};

struct ParsedSave {
    std::vector<ParsedUnlock> unlocks;
    std::vector<ParsedStat> stats;
};

enum class CrackKind {
    None,
    Goldberg,
    Rune,
    Codex,
    Empress,
    Tenoke,
    SmartSteamEmu,
    OnlineFix,
    UnknownEmu,
};

const char* CrackKindName(CrackKind kind) noexcept;

// Parses Goldberg / gbe_fork achievements.json (object-keyed format).
// Malformed or truncated trailing entries are ignored; valid entries survive.
ParsedSave ParseGoldbergAchievementsJson(std::string_view json);

// Parses Goldberg / gbe_fork stats.json (flat numbers or {"value": N} objects).
ParsedSave ParseGoldbergStatsJson(std::string_view json);

// Parses RUNE / CODEX / EMPRESS / TENOKE / FLT achievements.ini
// (both [ACH_NAME] section format and [SteamAchievements] flat format).
ParsedSave ParseIniAchievements(std::string_view ini);

// Generates Goldberg / gbe_fork steam_settings/achievements.json from Steam's
// captured schema so the emulator overlay has localized titles and icons
// without downloading third-party packs.
std::string ExportGoldbergAchievementsJson(const SchemaFileInput& schema);

// Classifies a game's Steam API status from filenames/directories next to its
// executable and whether steam_api(64).dll carries Valve's version info.
CrackKind ClassifyCrackMarkers(const std::vector<std::string>& presentFiles, bool valveVersioned);

} // namespace ac::achieve::emu
