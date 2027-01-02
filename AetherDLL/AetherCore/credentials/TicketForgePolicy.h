#pragma once

#include <cstddef>
#include <cstdint>
#include <cstring>
#include <vector>

#include "core/Constants.h"
#include "core/SteamTypes.h"

// ---------------------------------------------------------------------------
// TicketForgePolicy — pure binary timestamp validation and forge-source
// ranking for Steam AppOwnershipTickets.
//
// Keeps expiry checks, untrusted Lua-app filtering, origin priority
// (LiveCache > Registry), and warmup-completion rules free of Win32/registry
// dependencies so they are unit-tested deterministically.
// ---------------------------------------------------------------------------
namespace ac::ticket::forge {

inline constexpr std::uint32_t kTicketSteamIdOffset = 8;
inline constexpr std::uint32_t kTicketAppIdOffset = 16;
inline constexpr std::uint32_t kTicketIssueTimeOffset = 32;
inline constexpr std::uint32_t kTicketExpireTimeOffset = 36;
inline constexpr std::uint32_t kTicketTimestampEndOffset = kTicketExpireTimeOffset + sizeof(std::uint32_t);
inline constexpr std::uint32_t kTicketSignatureSize = 128;

struct TicketTimestamps {
    std::uint32_t issueTime = 0;
    std::uint32_t expireTime = 0;
    bool hasTimestamps = false;
};

// Extracts issueTime (offset 32) and expireTime (offset 36) from a standard or
// forged AppOwnershipTicket when the signed body is at least 40 bytes long.
inline TicketTimestamps ReadTicketTimestamps(const std::vector<std::uint8_t>& data, std::uint32_t signatureOffset) {
    TicketTimestamps out{};
    if (signatureOffset < kTicketTimestampEndOffset || signatureOffset > data.size())
        return out;
    std::memcpy(&out.issueTime, data.data() + kTicketIssueTimeOffset, sizeof(out.issueTime));
    std::memcpy(&out.expireTime, data.data() + kTicketExpireTimeOffset, sizeof(out.expireTime));
    out.hasTimestamps = true;
    return out;
}

// True when timestamps prove the ticket is expired at nowEpoch or carries an
// inverted [issueTime, expireTime] window. Returns false when timestamps are
// absent or nowEpoch is 0 (wall clock unavailable).
inline bool IsTicketExpired(const TicketTimestamps& ts, std::uint64_t nowEpoch) {
    if (!ts.hasTimestamps || ts.expireTime == 0)
        return false;
    if (ts.issueTime != 0 && ts.expireTime < ts.issueTime)
        return true;
    if (nowEpoch != 0 && nowEpoch >= static_cast<std::uint64_t>(ts.expireTime))
        return true;
    return false;
}

// Signed hours remaining until expireTime (0 when unknown, negative when past).
inline std::int64_t RemainingTtlHours(const TicketTimestamps& ts, std::uint64_t nowEpoch) {
    if (!ts.hasTimestamps || ts.expireTime == 0 || nowEpoch == 0)
        return 0;
    const std::int64_t deltaSec = static_cast<std::int64_t>(ts.expireTime) - static_cast<std::int64_t>(nowEpoch);
    return deltaSec / 3600;
}

enum class TicketOrigin {
    LiveCache, // In-memory ConfigStore / wire warmup ticket from this session.
    Registry,  // Persisted HKCU\Software\Valve\Steam\Apps\<id>\AppTicket.
};

inline constexpr const char* OriginName(TicketOrigin origin) {
    return origin == TicketOrigin::LiveCache ? "live-cache" : "registry";
}

struct ForgeCandidate {
    steam::AppId appId = 0;
    TicketOrigin origin = TicketOrigin::Registry;
    bool isUntrustedLuaApp = false;
    std::uint32_t expireTime = 0;
};

inline constexpr bool IsPreferredWarmupSource(steam::AppId appId) {
    return appId == constants::kSpacewarAppId || appId == 7;
}

namespace detail {

inline bool IsBetterCandidate(const ForgeCandidate& a, const ForgeCandidate& b) {
    if (a.origin != b.origin)
        return a.origin == TicketOrigin::LiveCache;
    if (a.expireTime != b.expireTime)
        return a.expireTime > b.expireTime;
    const bool aPref = IsPreferredWarmupSource(a.appId);
    const bool bPref = IsPreferredWarmupSource(b.appId);
    if (aPref != bPref)
        return aPref;
    return a.appId < b.appId;
}

} // namespace detail

// Picks the highest-ranked eligible forge source among already-inspected
// (OkStandard, non-expired) candidates:
//   1. Rejects Registry candidates belonging to untrusted Lua-managed/spoofed
//      apps (LiveCache is trusted because it comes directly from Steam).
//   2. LiveCache always beats Registry.
//   3. Fresher expireTime beats older or unknown expireTime.
//   4. Preferred warmup AppIDs (480, 7) beat arbitrary AppIDs.
//   5. Lowest AppID as a deterministic tie-breaker.
inline bool SelectBestForgeSource(const std::vector<ForgeCandidate>& candidates, ForgeCandidate& chosenOut) {
    chosenOut = {};
    bool found = false;
    for (const ForgeCandidate& c : candidates) {
        if (c.appId == 0)
            continue;
        if (c.origin == TicketOrigin::Registry && c.isUntrustedLuaApp)
            continue;
        if (!found || detail::IsBetterCandidate(c, chosenOut)) {
            chosenOut = c;
            found = true;
        }
    }
    return found;
}

// Only a LiveCache source satisfies session warmup; falling back to a
// persisted Registry ticket offline must not suppress an online refresh later
// in the same Steam session.
inline constexpr bool ShouldMarkWarmupReady(TicketOrigin origin) { return origin == TicketOrigin::LiveCache; }

} // namespace ac::ticket::forge
