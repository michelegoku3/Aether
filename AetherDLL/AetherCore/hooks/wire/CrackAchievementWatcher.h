#pragma once

#include <cstdint>
#include <string>

#include "hooks/wire/CrackEmuParsers.h"

// ---------------------------------------------------------------------------
// CrackAchievementWatcher — Level 2 fallback & launch-time crack detector.
//
// Responsibilities:
//   * Detect whether a launched game uses an emulator/cracked steam_api(64).dll
//     (marker files + PE version info check for Valve Corporation).
//   * Watch known emulator save files during an active cracked session
//     (Goldberg/gbe_fork, RUNE, CODEX, EMPRESS, TENOKE), gated by mtime+size.
//   * Run one final delayed scan on session end (in case the emulator flushed
//     on exit) and a one-shot retroactive startup scan for all managed apps.
// ---------------------------------------------------------------------------
namespace ac::hooks::CrackAchievementWatcher {

struct DetectResult {
    achieve::emu::CrackKind kind = achieve::emu::CrackKind::None;
    bool valveDll = true;
    std::string inspectedDir;
};

// Fast launch-time check on the game directory (exe parent + workDir).
DetectResult DetectCrackInDir(const char* exePath, const char* workDir);

// Starts/updates Level 2 watching for an active cracked game session.
void OnGameLaunched(std::uint32_t appId, achieve::emu::CrackKind kind, const std::string& gameDir);

// Schedules one final delayed scan (+2s) for the ending session and stops
// active polling.
void OnSessionEnded(std::uint32_t appId);

// Async one-shot startup scan across all managed library apps to import any
// prior unlocks written by Goldberg/RUNE/CODEX/EMPRESS/TENOKE.
void ScanStartupForManagedApps();

// Signals the watcher thread to exit cleanly (<1 ms).
void Shutdown();

} // namespace ac::hooks::CrackAchievementWatcher
