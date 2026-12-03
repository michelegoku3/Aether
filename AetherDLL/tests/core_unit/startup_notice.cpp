#include "cases.h"

#include "core/StartupNoticePolicy.h"

// One box per Steam start, chosen by severity: an unsupported client defeats
// everything, a moved data folder defeats an inactive key, and each kind
// suppresses the ones below it instead of stacking popups.
void StartupNoticePolicyTest() {
    using ac::notices::Kind;
    using ac::notices::Select;

    // Steam beta wins over both other conditions.
    CHECK(Select(true, true, true) == Kind::SteamBeta);
    CHECK(Select(true, true, false) == Kind::SteamBeta);
    CHECK(Select(true, false, true) == Kind::SteamBeta);
    CHECK(Select(true, false, false) == Kind::SteamBeta);

    // Stable client with a moved data folder: the Hubcap box waits for a start
    // where Aether is connected again.
    CHECK(Select(false, true, true) == Kind::DeskMoved);
    CHECK(Select(false, true, false) == Kind::DeskMoved);

    // Only the saved key is unhealthy.
    CHECK(Select(false, false, true) == Kind::HubcapInactive);

    // Nothing to report.
    CHECK(Select(false, false, false) == Kind::None);

    // The pre-probe call (no verdict yet) can never schedule the Hubcap box.
    CHECK(Select(false, false, false) != Kind::HubcapInactive);
}
