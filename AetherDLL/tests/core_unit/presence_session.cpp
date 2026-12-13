#include "cases.h"
#include "hooks/aetheronline/PresenceSession.h"

void PresenceSessionTest() {
    ac::presence::EndSession();
    CHECK_EQ(ac::presence::RealAppId(), 0u);
    CHECK_EQ(ac::presence::SpoofedRealAppId(), 0u);
    CHECK_EQ(ac::presence::ShowOnlineAppId(), 0u);
    CHECK(!ac::presence::SpacewarSpoofExpected());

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
}
