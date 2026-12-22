#pragma once

#include <cstdint>
#include <string>

#include "core/Constants.h"
#include "core/Settings.h"
#include "core/SteamTypes.h"
#include "hooks/aetheronline/LaunchPolicy.h"
#include "hooks/wire/GamesPlayedFormat.h"

class CMsgClientGamesPlayed;

// ---------------------------------------------------------------------------
// Wire-level games_played rewriter (P9).
//
// Rewrite() runs BOTH presence passes over the message, in order, with
// matching gating and logging:
//   1. -showonline presence rewrite (real appid entry -> masked 480 entry);
//   2. game_extra_info annotation (foreign 480 spoof / managed apps).
// It is deterministic in (msg, ctx): no global state besides logging
// deduplication, so the handler (GamesPlayedModule) stays pure glue.
// ---------------------------------------------------------------------------
namespace ac::hooks::GamesPlayedRewriter {

struct RewriteContext {
    const Settings& settings;
    steam::AppId soSession = 0; // 0 = no -showonline session to rewrite
    bool foreignSpoof = false;  // UCO2/OFME owns the 480 session
    steam::AppId spoofReal = 0; // real app behind the foreign 480
};

struct RewriteCallbacks {
    std::string (*lookupName)(steam::AppId) = nullptr;
    bool (*isManagedApp)(steam::AppId) = nullptr;
};

struct RewriteReport {
    bool promotedSpacewar = false;
    bool skippedExcludedSpoof = false;
    bool skippedExcludedShowOnline = false;
    bool skippedExcludedNormal = false;
    steam::AppId skippedExcludedNormalApp = 0;
    bool rewroteShowOnline = false;
    std::string showOnlineName;
    bool rewroteForeignSpoof = false;
    std::string foreignSpoofName;
    bool rewroteNormal = false;
    steam::AppId normalApp = 0;
    std::string normalName;
};

namespace detail {

inline std::string ResolveDisplayName(steam::AppId appId, const Settings& settings, const RewriteCallbacks& cb) {
    if (appId == 0 || appId == constants::kSpacewarAppId)
        return {};
    if (!settings.presenceCustomGameName.empty())
        return settings.presenceCustomGameName;
    if (!cb.lookupName)
        return {};
    const std::string name = cb.lookupName(appId);
    return GamesPlayedFormat::NameIsUsable(name) ? name : std::string{};
}

template <typename TGamePlayed>
inline void AnnotateMaskedEntry(TGamePlayed& game, const std::string& name, steam::AppId appId, bool packGameIdHighBits,
                                const Settings& settings) {
    if (packGameIdHighBits) {
        game.set_game_id((game.game_id() & 0x00000000FFFFFFFFull) | (static_cast<std::uint64_t>(appId) << 32));
    }
    if (settings.presenceAppIdBlob) {
        game.set_game_data_blob(GamesPlayedFormat::MakeAppIdBlob(appId));
        game.set_game_extra_info(name);
        return;
    }
    game.set_game_extra_info(GamesPlayedFormat::WithAppIdSuffix(name, appId, settings));
}

} // namespace detail

// Promotes a Spacewar (480) entry back to the tail (topmost) when a helper
// process such as MedalSteamUtils pushes `spoofReal` on top of it, so the CM
// keeps the session and Spacewar invites keyed on 480. Leaves unrelated apps
// untouched. Returns true when the order changed.
template <typename TGamesPlayedMsg>
inline bool PromoteSpacewarAboveSpoofReal(TGamesPlayedMsg& msg, steam::AppId spoofReal) {
    if (spoofReal == 0 || spoofReal == constants::kSpacewarAppId || msg.games_played_size() < 2)
        return false;
    const int lastIdx = msg.games_played_size() - 1;
    if (GamesPlayedFormat::AppIdFromGameId(msg.games_played(lastIdx).game_id()) != spoofReal)
        return false;
    int idx480 = -1;
    for (int i = lastIdx - 1; i >= 0; --i) {
        if (GamesPlayedFormat::AppIdFromGameId(msg.games_played(i).game_id()) == constants::kSpacewarAppId) {
            idx480 = i;
            break;
        }
    }
    if (idx480 < 0)
        return false;
    auto* repeated = msg.mutable_games_played();
    for (int i = idx480; i < lastIdx; ++i)
        repeated->SwapElements(i, i + 1);
    return true;
}

// Pure rewrite entry point parameterized on name lookup and managed-app check
// so unit tests exercise the exact production logic without linking steamclient.
template <typename TGamesPlayedMsg>
inline bool RewriteWith(TGamesPlayedMsg& msg, const RewriteContext& ctx, const RewriteCallbacks& cb,
                        RewriteReport* report = nullptr) {
    const Settings& settings = ctx.settings;
    bool patched = false;
    const bool spoofExcluded = ctx.foreignSpoof && ac::presence::IsAppExcluded(settings, ctx.spoofReal);
    if (spoofExcluded && report)
        report->skippedExcludedSpoof = true;

    // Keep Spacewar (480) topmost when a foreign spoof (UCO2/OFME) is active
    // and a helper tool (e.g. MedalSteamUtils) registers the real app after
    // launch. Excluded apps are never reordered.
    if (ctx.foreignSpoof && !spoofExcluded && PromoteSpacewarAboveSpoofReal(msg, ctx.spoofReal)) {
        patched = true;
        if (report)
            report->promotedSpacewar = true;
    }

    // ---- -showonline wire presence rewrite ----------------------------------
    if (ctx.soSession != 0 && ctx.soSession != constants::kSpacewarAppId && settings.presenceShowOnlineBroadcast) {
        if (ac::presence::IsAppExcluded(settings, ctx.soSession)) {
            if (report)
                report->skippedExcludedShowOnline = true;
        } else {
            const std::string soName = detail::ResolveDisplayName(ctx.soSession, settings, cb);
            for (int i = 0; i < msg.games_played_size(); ++i) {
                auto* game = msg.mutable_games_played(i);
                if (!game->has_game_id())
                    continue;
                if (GamesPlayedFormat::AppIdFromGameId(game->game_id()) != ctx.soSession)
                    continue;

                game->set_game_id((game->game_id() & ~constants::kGameIdAppIdMask) |
                                  static_cast<std::uint64_t>(constants::kSpacewarAppId));
                if (!soName.empty()) {
                    detail::AnnotateMaskedEntry(*game, soName, ctx.soSession, /*packGameIdHighBits=*/true, settings);
                }
                patched = true;
                if (report) {
                    report->rewroteShowOnline = true;
                    report->showOnlineName = soName;
                }
            }
        }
    }

    // ---- game_extra_info (always-on when enabled) --------------------------
    if (settings.presenceAlwaysExtraInfo) {
        for (int i = 0; i < msg.games_played_size(); ++i) {
            auto* game = msg.mutable_games_played(i);
            if (!game->has_game_id())
                continue;
            const steam::AppId app = GamesPlayedFormat::AppIdFromGameId(game->game_id());

            if (ctx.foreignSpoof) {
                if (app != constants::kSpacewarAppId || spoofExcluded)
                    continue;
                const steam::AppId nameApp = ctx.spoofReal;
                const std::string name = detail::ResolveDisplayName(nameApp, settings, cb);
                if (name.empty())
                    continue;
                if (game->has_game_data_blob()) {
                    game->clear_game_data_blob();
                    patched = true;
                }
                if ((game->game_id() >> 32) != 0) {
                    game->set_game_id(game->game_id() & 0x00000000FFFFFFFFull);
                    patched = true;
                }
                if (!game->has_game_extra_info() || game->game_extra_info() != name) {
                    game->set_game_extra_info(name);
                    patched = true;
                }
                if (report) {
                    report->rewroteForeignSpoof = true;
                    report->foreignSpoofName = name;
                }
                continue;
            }

            if (app == 0 || app == constants::kSpacewarAppId)
                continue;
            if (ac::presence::IsAppExcluded(settings, app)) {
                if (report) {
                    report->skippedExcludedNormal = true;
                    report->skippedExcludedNormalApp = app;
                }
                continue;
            }
            if (!cb.isManagedApp || !cb.isManagedApp(app))
                continue;
            const std::string name = detail::ResolveDisplayName(app, settings, cb);
            if (name.empty())
                continue;
            if (game->has_game_extra_info() && game->game_extra_info() == name)
                continue;
            game->set_game_extra_info(name);
            patched = true;
            if (report) {
                report->rewroteNormal = true;
                report->normalApp = app;
                report->normalName = name;
            }
        }
    }

    return patched;
}

// Returns true when the message was modified and must be re-serialized.
bool Rewrite(CMsgClientGamesPlayed& msg, const RewriteContext& ctx);

} // namespace ac::hooks::GamesPlayedRewriter
