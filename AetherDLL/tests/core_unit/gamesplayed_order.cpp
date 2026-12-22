#include "cases.h"
#include "hooks/wire/GamesPlayedFormat.h"
#include "hooks/wire/GamesPlayedRewriter.h"
#include "steam_messages.pb.h"

namespace fmt = ac::hooks::GamesPlayedFormat;

void GamesPlayedOrderTest() {
    // Xevio/Medal case: 480 registered at spawn, then MedalSteamUtils pushes
    // the real owned appid (3164500) on top. 480 must be promoted back to tail.
    {
        CMsgClientGamesPlayed msg;
        msg.add_games_played()->set_game_id(480);
        msg.add_games_played()->set_game_id(3164500);

        CHECK(ac::hooks::GamesPlayedRewriter::PromoteSpacewarAboveSpoofReal(msg, 3164500));
        CHECK_EQ(msg.games_played_size(), 2);
        CHECK_EQ(fmt::AppIdFromGameId(msg.games_played(0).game_id()), 3164500u);
        CHECK_EQ(fmt::AppIdFromGameId(msg.games_played(1).game_id()), 480u);

        // Idempotent when 480 is already topmost.
        CHECK(!ac::hooks::GamesPlayedRewriter::PromoteSpacewarAboveSpoofReal(msg, 3164500));
    }

    // Unrelated second game (e.g. 730) on top of 480 must NOT be reordered.
    {
        CMsgClientGamesPlayed msg;
        msg.add_games_played()->set_game_id(480);
        msg.add_games_played()->set_game_id(730);

        CHECK(!ac::hooks::GamesPlayedRewriter::PromoteSpacewarAboveSpoofReal(msg, 3164500));
        CHECK_EQ(fmt::AppIdFromGameId(msg.games_played(0).game_id()), 480u);
        CHECK_EQ(fmt::AppIdFromGameId(msg.games_played(1).game_id()), 730u);
    }

    // Empty or single-entry frames are left untouched.
    {
        CMsgClientGamesPlayed empty;
        CHECK(!ac::hooks::GamesPlayedRewriter::PromoteSpacewarAboveSpoofReal(empty, 3164500));

        CMsgClientGamesPlayed single;
        single.add_games_played()->set_game_id(480);
        CHECK(!ac::hooks::GamesPlayedRewriter::PromoteSpacewarAboveSpoofReal(single, 3164500));
    }

    // RewriteWith: exclude_apps hard opt-out across foreign spoof, normal and
    // showonline paths.
    auto lookupSts2 = [](ac::steam::AppId appId) -> std::string {
        return appId == 2868840u ? "Slay the Spire 2" : std::string{};
    };
    auto isManaged = [](ac::steam::AppId appId) { return appId == 2868840u; };
    const ac::hooks::GamesPlayedRewriter::RewriteCallbacks cb{lookupSts2, isManaged};

    // Foreign spoof for an excluded app: no reorder, no game_extra_info.
    {
        ac::Settings s;
        s.presenceAlwaysExtraInfo = true;
        s.presenceExcludeApps = {2868840u};

        CMsgClientGamesPlayed msg;
        msg.add_games_played()->set_game_id(480);
        msg.add_games_played()->set_game_id(2868840);

        const ac::hooks::GamesPlayedRewriter::RewriteContext ctx{
            .settings = s,
            .soSession = 0,
            .foreignSpoof = true,
            .spoofReal = 2868840u,
        };
        CHECK(!ac::hooks::GamesPlayedRewriter::RewriteWith(msg, ctx, cb));
        CHECK_EQ(fmt::AppIdFromGameId(msg.games_played(0).game_id()), 480u);
        CHECK_EQ(fmt::AppIdFromGameId(msg.games_played(1).game_id()), 2868840u);
        CHECK(msg.games_played(0).game_extra_info().empty());
        CHECK(msg.games_played(1).game_extra_info().empty());
    }

    // Foreign spoof for a non-excluded app: annotates 480 with display name and
    // clears blob + high bits.
    {
        ac::Settings s;
        s.presenceAlwaysExtraInfo = true;

        CMsgClientGamesPlayed msg;
        auto* g = msg.add_games_played();
        g->set_game_id((2868840ull << 32) | 480ull);
        g->set_game_data_blob("stale-blob");

        const ac::hooks::GamesPlayedRewriter::RewriteContext ctx{
            .settings = s,
            .soSession = 0,
            .foreignSpoof = true,
            .spoofReal = 2868840u,
        };
        CHECK(ac::hooks::GamesPlayedRewriter::RewriteWith(msg, ctx, cb));
        CHECK_EQ(msg.games_played(0).game_extra_info(), std::string("Slay the Spire 2"));
        CHECK(!msg.games_played(0).has_game_data_blob());
        CHECK_EQ(msg.games_played(0).game_id() >> 32, 0ull);
    }

    // Normal managed app in exclude_apps: no game_extra_info written.
    {
        ac::Settings s;
        s.presenceAlwaysExtraInfo = true;
        s.presenceExcludeApps = {2868840u};

        CMsgClientGamesPlayed msg;
        msg.add_games_played()->set_game_id(2868840u);

        const ac::hooks::GamesPlayedRewriter::RewriteContext ctx{
            .settings = s,
            .soSession = 0,
            .foreignSpoof = false,
            .spoofReal = 0,
        };
        CHECK(!ac::hooks::GamesPlayedRewriter::RewriteWith(msg, ctx, cb));
        CHECK(msg.games_played(0).game_extra_info().empty());
    }

    // ShowOnline session for an excluded app (defense-in-depth): game_id stays real.
    {
        ac::Settings s;
        s.presenceShowOnlineBroadcast = true;
        s.presenceExcludeApps = {2868840u};

        CMsgClientGamesPlayed msg;
        msg.add_games_played()->set_game_id(2868840u);

        const ac::hooks::GamesPlayedRewriter::RewriteContext ctx{
            .settings = s,
            .soSession = 2868840u,
            .foreignSpoof = false,
            .spoofReal = 0,
        };
        CHECK(!ac::hooks::GamesPlayedRewriter::RewriteWith(msg, ctx, cb));
        CHECK_EQ(fmt::AppIdFromGameId(msg.games_played(0).game_id()), 2868840u);
    }
}
