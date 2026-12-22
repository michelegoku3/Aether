#include "pch.h"
#include "hooks/wire/GamesPlayedRewriter.h"

#include <string>

#include "core/Constants.h"
#include "core/Logger.h"
#include "hooks/wire/GamesPlayedFormat.h"
#include "scripting/LuaData.h"
#include "utils/GameNameResolver.h"

#include "steam_messages.pb.h"

namespace ac::hooks::GamesPlayedRewriter {
namespace {

constexpr const char* kModule = "Wire.GamesPlayed";

} // namespace

bool Rewrite(CMsgClientGamesPlayed& msg, const RewriteContext& ctx) {
    const RewriteCallbacks cb{
        .lookupName = &gamename::ForApp,
        .isManagedApp = [](steam::AppId app) { return luadata::IsConfigured(app) || luadata::HasDepot(app); },
    };
    RewriteReport report;
    const bool patched = RewriteWith(msg, ctx, cb, &report);

    if (report.skippedExcludedSpoof) {
        AC_LOG_INFO_ONCE(kModule, "foreign spoof: app %u is in exclude_apps; keeping Spacewar (480) untouched.",
                         ctx.spoofReal);
    }
    if (report.promotedSpacewar) {
        AC_LOG_INFO_ONCE(kModule,
                         "foreign spoof: promoted Spacewar (480) above secondary %u entry so invites stay on 480.",
                         ctx.spoofReal);
    }
    if (report.skippedExcludedShowOnline) {
        AC_LOG_INFO_ONCE(kModule, "showonline: app %u is in exclude_apps; leaving games_played untouched.",
                         ctx.soSession);
    }
    if (report.rewroteShowOnline) {
        const Settings& settings = ctx.settings;
        const char* channel = settings.presenceAppIdBlob         ? "blob (game_data_blob; extra_info = plain name)"
                              : settings.presenceSuffixInvisible ? "invisible suffix"
                                                                 : "ascii suffix";
        AC_LOG_INFO_ONCE(kModule,
                         "showonline: games_played %u -> 480 (name '%s', channel=%s); "
                         "the process stays registered under the real appid.",
                         ctx.soSession, report.showOnlineName.c_str(), channel);
    }
    if (report.rewroteForeignSpoof) {
        AC_LOG_INFO_ONCE(kModule, "game_extra_info spoof 480 -> '%s' (real=%u).", report.foreignSpoofName.c_str(),
                         ctx.spoofReal);
    }
    if (report.skippedExcludedNormal) {
        AC_LOG_INFO_ONCE(kModule, "game_extra_info: app %u is in exclude_apps; leaving entry untouched.",
                         report.skippedExcludedNormalApp);
    }
    if (report.rewroteNormal) {
        AC_LOG_INFO_ONCE(kModule, "game_extra_info appid=%u (wire=%u) -> '%s'.", report.normalApp, report.normalApp,
                         report.normalName.c_str());
    }

    return patched;
}

} // namespace ac::hooks::GamesPlayedRewriter
