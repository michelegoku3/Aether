#include "cases.h"
#include "hooks/aetheronline/PresenceSession.h"
#include "hooks/aetheronline/SpawnEnvPatch.h"

void PresenceSessionTest() {
    ac::presence::EndSession();
    CHECK_EQ(ac::presence::RealAppId(), 0u);
    CHECK_EQ(ac::presence::SpoofedRealAppId(), 0u);
    CHECK_EQ(ac::presence::ShowOnlineAppId(), 0u);
    CHECK_EQ(ac::presence::SpawnedAppId(), 0u);
    CHECK(!ac::presence::SpacewarSpoofExpected());

    // spawnedAppId alone must be tracked and cleared by EndSession so an earlier
    // Steam Library launch never leaks into a later direct-exe 480 launch.
    {
        ac::presence::SessionSnapshot snap;
        snap.spawnedAppId = 2868840u;
        ac::presence::Publish(snap);
        CHECK_EQ(ac::presence::SpawnedAppId(), 2868840u);

        ac::presence::EndSession();
        CHECK_EQ(ac::presence::SpawnedAppId(), 0u);

        // Publishing a snapshot with spawnedAppId = 0 clears it immediately.
        snap.spawnedAppId = 2868840u;
        ac::presence::Publish(snap);
        CHECK_EQ(ac::presence::SpawnedAppId(), 2868840u);
        ac::presence::SessionSnapshot cleared;
        ac::presence::Publish(cleared);
        CHECK_EQ(ac::presence::SpawnedAppId(), 0u);
    }

    // UCO2/OFME launch: spoofedRealAppId is set for overlay/stats/callbacks,
    // while RealAppId stays 0 so AetherPayload.dll is never injected.
    {
        ac::presence::SessionSnapshot snap;
        snap.spoofedRealAppId = 4001890u;
        snap.spacewarSpoofExpected = true;
        ac::presence::Publish(snap);

        CHECK_EQ(ac::presence::RealAppId(), 0u);
        CHECK_EQ(ac::presence::SpoofedRealAppId(), 4001890u);
        CHECK(ac::presence::SpacewarSpoofExpected());
        CHECK_EQ(std::string(ac::presence::Current()->ModeText()), std::string("none"));
    }

    // EndSession clears spoofedRealAppId too so the next game cannot inherit it.
    ac::presence::EndSession();
    CHECK_EQ(ac::presence::RealAppId(), 0u);
    CHECK_EQ(ac::presence::SpoofedRealAppId(), 0u);
    CHECK(!ac::presence::SpacewarSpoofExpected());

    // AetherOnline launch: both payload (RealAppId) and spoofedRealAppId are set.
    {
        ac::presence::SessionSnapshot snap;
        snap.realAppId = 4809710u;
        snap.spoofedRealAppId = 4809710u;
        ac::presence::Publish(snap);

        CHECK_EQ(ac::presence::RealAppId(), 4809710u);
        CHECK_EQ(ac::presence::SpoofedRealAppId(), 4809710u);
        CHECK_EQ(std::string(ac::presence::Current()->ModeText()), std::string("aetheronline"));
    }

    // ClearShowOnline preserves spoofedRealAppId and realAppId.
    {
        ac::presence::SessionSnapshot snap;
        snap.spoofedRealAppId = 3164500u;
        snap.showOnlineAppId = 3164500u;
        ac::presence::Publish(snap);
        ac::presence::ClearShowOnline();

        CHECK_EQ(ac::presence::ShowOnlineAppId(), 0u);
        CHECK_EQ(ac::presence::SpoofedRealAppId(), 3164500u);
    }

    ac::presence::EndSession();
    CHECK_EQ(ac::presence::SpoofedRealAppId(), 0u);

    // SpawnEnvPatch: patches overlayGameId (+0x10) from 480 -> realAppId while
    // preserving upper CGameID bits and leaving gameId/origGameId on 480.
    {
        ac::presence::SpawnEnvParams params;
        params.gameId = 480u;
        params.origGameId = 480u;
        params.overlayGameId = (0x0100000000000000ull) | 480u;

        CHECK(ac::presence::PatchSpawnEnvOverlay(&params, 4001890u));
        CHECK_EQ(params.gameId, 480u);
        CHECK_EQ(params.origGameId, 480u);
        CHECK_EQ(params.overlayGameId, (0x0100000000000000ull) | 4001890u);

        // Already patched or non-480 overlay is left untouched.
        CHECK(!ac::presence::PatchSpawnEnvOverlay(&params, 4001890u));
        CHECK_EQ(params.overlayGameId, (0x0100000000000000ull) | 4001890u);
    }

    // SpawnEnvPatch: no-ops on null, zero realAppId, or realAppId == 480.
    {
        ac::presence::SpawnEnvParams params;
        params.overlayGameId = 480u;
        CHECK(!ac::presence::PatchSpawnEnvOverlay(nullptr, 4001890u));
        CHECK(!ac::presence::PatchSpawnEnvOverlay(&params, 0u));
        CHECK(!ac::presence::PatchSpawnEnvOverlay(&params, 480u));
        CHECK_EQ(params.overlayGameId, 480u);
    }
}
