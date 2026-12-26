#pragma once

#include <windows.h>

#include <cstdint>

// ---------------------------------------------------------------------------
// SteamUserStatsHook — Level 1 in-process achievement hook inside
// AetherPayload.dll.
//
// Activated ONLY when PayloadConfig enables kFeatureAchievements. Hooks both
// the flat C API exports (Unity/Godot/Unreal) and the ISteamUserStats vtable
// (v011/v012/v013 native C++ games) on the loaded steam_api64.dll, always
// forwarding to the original crack/emulator first and shipping accepted
// unlocks/stats asynchronously to AetherCore over \\.\pipe\AetherAchievementBridge.
// ---------------------------------------------------------------------------
namespace ac::achievehook {

// Installs hooks on `steamApiModule` (idempotent; safe to call repeatedly).
// Returns true once hooks are installed.
bool InstallOn(HMODULE steamApiModule, std::uint32_t appId);

// Signals the background pipe-sender thread to stop (safe from DllMain detach).
void SignalStop();

} // namespace ac::achievehook
