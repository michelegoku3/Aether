#pragma once

#include <cstdint>
#include <memory>

#include "core/SteamTypes.h"

// ---------------------------------------------------------------------------
// PresenceSession — the AetherOnline/ShowOnline masquerade, owned by ONE
// module (hooks/steamclient/AetherOnlineHooks.cpp) and read by everyone
// else through an immutable snapshot.
//
// Invariants:
//   * Publish() is the ONLY writer (called from h_SpawnProcess) and stores
//     all fields together — readers can never observe a half-updated state.
//   * ClearShowOnline() is the single narrow exception (foreign-crack 480
//     session takes over: GamesPlayedModule clears only the showonline bit).
//   * EndSession() resets everything when Steam reports zero running games,
//     so no stale identity survives after the game process exits.
//   * Readers take Current() (shared_ptr<const SessionSnapshot>, never null)
//     or the hot-path accessors (plain atomic loads, zero allocations).
// ---------------------------------------------------------------------------
namespace ac::presence {

struct SessionSnapshot {
    steam::AppId realAppId = 0;         // AetherOnline: arms 480 mask + EOS payload
    steam::AppId spoofedRealAppId = 0;  // AetherOnline or UCO2/OFME: real app behind 480 mask
    steam::AppId showOnlineAppId = 0;   // ShowOnline: wire-only presence rewrite
    steam::AppId spawnedAppId = 0;      // Last non-480 app Steam asked us to spawn (cleared on EndSession)
    steam::AppId payloadAppId = 0;      // Target appId for AetherPayload (EOS and/or Achievements)
    std::uint32_t payloadFeatures = 0;  // ac::payloadcfg::kFeature* bitmask
    bool spacewarSpoofExpected = false; // UCO2/OFME spoof on disk at spawn time

    // "aetheronline" | "showonline" | "none" (diagnostics only).
    const char* ModeText() const {
        if (realAppId != 0)
            return "aetheronline";
        if (showOnlineAppId != 0)
            return "showonline";
        return "none";
    }
};

// Owner: AetherOnlineHooks::h_SpawnProcess. Publishes the full session state
// atomically and logs the transition (one INFO per launch decision).
void Publish(SessionSnapshot next);

// GamesPlayedModule only: a foreign crack (UCO2/OFME) owns the 480 session,
// so the showonline rewrite must stop. No-op when already zero.
void ClearShowOnline();

// GamesPlayedModule only: Steam just reported zero running games — the
// masquerade (if any) is over. Resets to the empty session and logs it.
void EndSession();

// Immutable snapshot; never null. Cheap: one mutex + shared_ptr copy.
std::shared_ptr<const SessionSnapshot> Current();

// Hot-path accessors (atomic loads, no allocation, no lock):
steam::AppId RealAppId();
steam::AppId SpoofedRealAppId();
steam::AppId ShowOnlineAppId();
steam::AppId SpawnedAppId();
steam::AppId PayloadAppId();
std::uint32_t PayloadFeatures();
bool SpacewarSpoofExpected();

} // namespace ac::presence
