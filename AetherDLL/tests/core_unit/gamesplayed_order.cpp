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
}
