#pragma once

// ---------------------------------------------------------------------------
// The one startup notice Aether shows per Steam start.
//
// Three conditions can ask for a box at boot: an unsupported Steam beta client,
// an AetherDesk data folder that was moved away, and an inactive Hubcap key.
// They are ordered by severity and each one suppresses the ones below it, so a
// player is never asked to fix a key before being told the client is
// unsupported, and Steam never opens two popups.
//
// Pure and header-only: the policy is unit-tested directly and the caller states
// the decision it makes (Select before the Hubcap probe, and again with the
// verdict it produced).
// ---------------------------------------------------------------------------
namespace ac::notices {

enum class Kind : int {
    None = 0,
    SteamBeta = 1,
    DeskMoved = 2,
    HubcapInactive = 3,
};

inline Kind Select(bool beta, bool deskMoved, bool hubcapInactive) {
    if (beta)
        return Kind::SteamBeta;
    if (deskMoved)
        return Kind::DeskMoved;
    if (hubcapInactive)
        return Kind::HubcapInactive;
    return Kind::None;
}

} // namespace ac::notices
