#pragma once

#include <algorithm>
#include <cstdint>
#include <vector>

#include "core/Constants.h"
#include "core/Settings.h"
#include "core/SteamTypes.h"

// ---------------------------------------------------------------------------
// Centralised per-app launch policy (header-only so unit tests exercise the
// exact production decision table without linking steamclient hooks).
//
// Precedence: exclude > aetheronline > showonline > custom_game_name >
//             argv tokens > default_mode.
// `exclude_apps` is a HARD opt-out: it defeats every array, custom_game_name,
// argv tokens, default_mode, and on-disk UCO2/OFME Spacewar masking.
// ---------------------------------------------------------------------------
namespace ac::presence {

enum class LaunchMode : std::uint8_t { None, ShowOnline, AetherOnline };

struct LaunchDecision {
    steam::AppId realApp = 0;
    LaunchMode mode = LaunchMode::None;
    const char* modeSource = nullptr;
    bool excluded = false;
    bool spoofOnDisk = false;
    bool spacewarMask = false;
    bool hasAetherOnlineToken = false;
    bool hasShowOnlineToken = false;
};

inline bool InAppList(const std::vector<std::uint32_t>& list, steam::AppId app) {
    return app != 0 && std::find(list.begin(), list.end(), static_cast<std::uint32_t>(app)) != list.end();
}

inline bool IsAppExcluded(const Settings& settings, steam::AppId app) {
    return InAppList(settings.presenceExcludeApps, app);
}

inline LaunchMode ResolveLaunchMode(const Settings& s, steam::AppId app, bool aetherOnlineToken, bool showOnlineToken,
                                    const char** sourceOut) {
    if (sourceOut)
        *sourceOut = "none";
    if (IsAppExcluded(s, app)) {
        if (sourceOut)
            *sourceOut = "exclude_apps (hard opt-out)";
        return LaunchMode::None;
    }
    if (InAppList(s.presenceAetherOnlineApps, app)) {
        if (sourceOut)
            *sourceOut = "aetheronline_apps";
        return LaunchMode::AetherOnline;
    }
    if (InAppList(s.presenceShowOnlineApps, app)) {
        if (sourceOut)
            *sourceOut = "showonline_apps";
        return LaunchMode::ShowOnline;
    }
    // Global custom presence name: every app without an explicit entry behaves
    // like a -showonline session (presence-only, never the AetherOnline mask).
    if (!s.presenceCustomGameName.empty()) {
        if (sourceOut)
            *sourceOut = "custom_game_name (global presence override)";
        return LaunchMode::ShowOnline;
    }
    if (aetherOnlineToken) {
        if (sourceOut)
            *sourceOut = "-aetheronline argv token";
        return LaunchMode::AetherOnline;
    }
    if (showOnlineToken) {
        if (sourceOut)
            *sourceOut = "legacy -showonline argv token";
        return LaunchMode::ShowOnline;
    }
    if (s.presenceDefaultShowOnline) {
        if (sourceOut)
            *sourceOut = "default_mode=showonline";
        return LaunchMode::ShowOnline;
    }
    return LaunchMode::None;
}

inline LaunchDecision ResolveLaunchDecision(const Settings& settings, steam::AppId realApp, bool hasAetherOnlineToken,
                                            bool hasShowOnlineToken, bool spoofOnDisk) {
    LaunchDecision d;
    d.realApp = realApp;
    d.hasAetherOnlineToken = hasAetherOnlineToken;
    d.hasShowOnlineToken = hasShowOnlineToken;
    d.spoofOnDisk = spoofOnDisk;
    d.excluded = IsAppExcluded(settings, realApp);
    if (d.excluded) {
        d.mode = LaunchMode::None;
        d.modeSource = "exclude_apps (hard opt-out)";
        d.spacewarMask = false;
        return d;
    }

    d.mode = ResolveLaunchMode(settings, realApp, hasAetherOnlineToken, hasShowOnlineToken, &d.modeSource);
    if (d.mode == LaunchMode::ShowOnline && d.spoofOnDisk) {
        d.mode = LaunchMode::None;
        d.modeSource = "UCO2/OFME on disk; skip showonline";
    }
    // UCO2/OFME launched from the Steam Library: the client registers the
    // process under its real appid before the crack runs, so apply the 480
    // process mask without any AetherOnline payload state.
    d.spacewarMask =
        d.spoofOnDisk && d.mode != LaunchMode::AetherOnline && d.realApp != 0 && d.realApp != constants::kSpacewarAppId;
    if (d.spacewarMask)
        d.modeSource = "UCO2/OFME on disk; Spacewar mask";
    return d;
}

} // namespace ac::presence
