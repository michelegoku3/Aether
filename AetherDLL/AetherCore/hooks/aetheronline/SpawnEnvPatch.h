#pragma once

#include <cstdint>

#include "core/Constants.h"
#include "core/SteamTypes.h"
#include "hooks/aetheronline/PresenceSession.h"

// ---------------------------------------------------------------------------
// SpawnEnvPatch — parameter struct layout and pure overlay-CGameID rewriter
// for steamclient64!BuildSpawnEnvBlock.
//
// Steam packs the spawn identity into a struct passed as arg 2 of
// BuildSpawnEnvBlock:
//   +0x00  gameId        -> written to SteamGameId and SteamAppId
//   +0x08  origGameId    -> original CGameID passed to SpawnProcess
//   +0x10  overlayGameId -> written to SteamOverlayGameId
//
// Patching overlayGameId from Spacewar (480) back to the real appid keeps the
// Steam overlay (title, icons, Shift+Tab achievements) bound to the real game
// while SteamAppId/SteamGameId stay on 480 for multiplayer routing.
// ---------------------------------------------------------------------------
namespace ac::presence {

struct SpawnEnvParams {
    std::uint64_t gameId = 0;        // +0x00 -> SteamGameId, SteamAppId
    std::uint64_t origGameId = 0;    // +0x08 -> original CGameID
    std::uint64_t overlayGameId = 0; // +0x10 -> SteamOverlayGameId
};

static_assert(offsetof(SpawnEnvParams, gameId) == 0x00);
static_assert(offsetof(SpawnEnvParams, origGameId) == 0x08);
static_assert(offsetof(SpawnEnvParams, overlayGameId) == 0x10);

inline steam::AppId OverlayPatchTarget(const SessionSnapshot& session) {
    // Foreign Spacewar spoofs (UCO2/OFME) own the game process, its DLC hooks,
    // and its 480 lobbies. Keeping SteamOverlayGameId on 480 ensures
    // gameoverlayui64.exe matches SELF PersonaState and the active 480 lobby,
    // so Shift+Tab Friends List and overlay invite dialogs stay functional.
    if (session.spacewarSpoofExpected)
        return 0;
    if (session.realAppId == 0 || session.realAppId == constants::kSpacewarAppId)
        return 0;
    return session.realAppId;
}

inline bool PatchSpawnEnvOverlay(SpawnEnvParams* params, steam::AppId realAppId) {
    if (!params || realAppId == 0 || realAppId == constants::kSpacewarAppId)
        return false;

    const auto overlayAppId = static_cast<steam::AppId>(params->overlayGameId & constants::kGameIdAppIdMask);
    if (overlayAppId != constants::kSpacewarAppId)
        return false;

    params->overlayGameId = (params->overlayGameId & ~static_cast<std::uint64_t>(constants::kGameIdAppIdMask)) |
                            static_cast<std::uint64_t>(realAppId);
    return true;
}

} // namespace ac::presence
