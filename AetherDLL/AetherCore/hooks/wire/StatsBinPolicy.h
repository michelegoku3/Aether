#pragma once

namespace ac::backup::statscache::policy {

// Explicit decision state machine for syncing a Steam UserGameStats_*.bin
// cache file with Aether's backup copy.
//
// `srcCount` / `dstCount` are achievement counts (>= 0 when the file parsed
// cleanly as binary KV1, -1 when unreadable or malformed).
enum class StatsBinAction {
    CopyToBackup,      // source is valid and >= backup (or backup missing/corrupt)
    RestoreFromBackup, // backup is valid and either source is corrupt or poorer
    SkipCorruptSource, // source is corrupt and no backup exists
    SkipBothCorrupt,   // both source and backup are corrupt: touch neither
};

constexpr StatsBinAction DecideStatsBinAction(int srcCount, bool dstExists, int dstCount) noexcept {
    if (srcCount < 0) {
        if (!dstExists)
            return StatsBinAction::SkipCorruptSource;
        return dstCount >= 0 ? StatsBinAction::RestoreFromBackup : StatsBinAction::SkipBothCorrupt;
    }
    if (dstExists && dstCount >= 0 && srcCount < dstCount)
        return StatsBinAction::RestoreFromBackup;
    return StatsBinAction::CopyToBackup;
}

// Explicit decision state machine for syncing UserGameStatsSchema_<appId>.bin.
enum class SchemaBinAction {
    CopyToBackup,      // source schema is valid KV1
    RestoreFromBackup, // source schema is corrupt and backup schema is valid
    SkipCorruptSource, // source schema is corrupt and no backup schema exists
    SkipBothCorrupt,   // both source and backup schemas are corrupt
};

constexpr SchemaBinAction DecideSchemaBinAction(bool srcValid, bool dstExists, bool dstValid) noexcept {
    if (!srcValid) {
        if (!dstExists)
            return SchemaBinAction::SkipCorruptSource;
        return dstValid ? SchemaBinAction::RestoreFromBackup : SchemaBinAction::SkipBothCorrupt;
    }
    return SchemaBinAction::CopyToBackup;
}

} // namespace ac::backup::statscache::policy
