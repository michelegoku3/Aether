#pragma once

#include <cstdint>

#include "core/Constants.h"
#include "core/Settings.h"
#include "core/SteamTypes.h"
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

// Returns true when the message was modified and must be re-serialized.
bool Rewrite(CMsgClientGamesPlayed& msg, const RewriteContext& ctx);

} // namespace ac::hooks::GamesPlayedRewriter
