#include "cases.h"

#include <cstdint>
#include <cstring>
#include <vector>

#include "credentials/TicketForgePolicy.h"

namespace {

std::vector<std::uint8_t> MakeSyntheticTicket(std::uint32_t signatureOffset, std::uint64_t steamId,
                                              ac::steam::AppId appId, std::uint32_t issueTime,
                                              std::uint32_t expireTime) {
    using namespace ac::ticket::forge;
    std::vector<std::uint8_t> blob(static_cast<std::size_t>(signatureOffset) + kTicketSignatureSize, 0u);
    auto put32 = [&](std::size_t off, std::uint32_t val) {
        if (off + sizeof(val) <= signatureOffset)
            std::memcpy(blob.data() + off, &val, sizeof(val));
    };
    auto put64 = [&](std::size_t off, std::uint64_t val) {
        if (off + sizeof(val) <= signatureOffset)
            std::memcpy(blob.data() + off, &val, sizeof(val));
    };
    put32(0, signatureOffset);
    put32(4, 4u); // ticketVersion
    put64(kTicketSteamIdOffset, steamId);
    put32(kTicketAppIdOffset, appId);
    put32(kTicketIssueTimeOffset, issueTime);
    put32(kTicketExpireTimeOffset, expireTime);
    return blob;
}

} // namespace

void TicketForgePolicyTest() {
    using namespace ac::ticket::forge;

    // 1. Timestamp extraction & expiration boundaries on a standard 178-byte ticket.
    {
        constexpr std::uint32_t kIssue = 1700000000u;
        constexpr std::uint32_t kExpire = kIssue + 21u * 24u * 3600u; // +21 days
        const auto blob = MakeSyntheticTicket(50u, 76561198654480801ull, 480u, kIssue, kExpire);

        const TicketTimestamps ts = ReadTicketTimestamps(blob, 50u);
        CHECK(ts.hasTimestamps);
        CHECK_EQ(ts.issueTime, kIssue);
        CHECK_EQ(ts.expireTime, kExpire);

        CHECK(!IsTicketExpired(ts, kIssue + 3600u));
        CHECK(RemainingTtlHours(ts, kIssue + 3600u) > 0);
        // Exact expiration boundary is expired.
        CHECK(IsTicketExpired(ts, kExpire));
        CHECK(IsTicketExpired(ts, kExpire + 1u));
        CHECK(RemainingTtlHours(ts, kExpire + 7200u) < 0);
        // Unknown wall clock (0) does not falsely expire a valid window.
        CHECK(!IsTicketExpired(ts, 0u));
    }

    // 2. Inverted [issueTime, expireTime] window is treated as expired even without wall clock.
    {
        const auto badWindow = MakeSyntheticTicket(50u, 76561198654480801ull, 480u, 1700005000u, 1700001000u);
        const TicketTimestamps ts = ReadTicketTimestamps(badWindow, 50u);
        CHECK(ts.hasTimestamps);
        CHECK(IsTicketExpired(ts, 1700000000u));
        CHECK(IsTicketExpired(ts, 0u));
    }

    // 3. Short body (< 40 bytes) has no timestamps and is not falsely expired.
    {
        const auto shortBlob = MakeSyntheticTicket(32u, 76561198654480801ull, 480u, 0u, 0u);
        const TicketTimestamps ts = ReadTicketTimestamps(shortBlob, 32u);
        CHECK(!ts.hasTimestamps);
        CHECK(!IsTicketExpired(ts, 1700000000u));
        CHECK_EQ(RemainingTtlHours(ts, 1700000000u), std::int64_t{0});
    }

    // 4. Registry candidates from untrusted Lua-managed/spoofed apps are rejected.
    {
        ForgeCandidate chosen{};
        CHECK(!SelectBestForgeSource({}, chosen));

        const std::vector<ForgeCandidate> onlySpoofed = {
            {921570u, TicketOrigin::Registry, true, 1800000000u},
        };
        CHECK(!SelectBestForgeSource(onlySpoofed, chosen));

        // Legitimate higher-AppId registry ticket beats lower-AppId Lua-managed ticket.
        const std::vector<ForgeCandidate> mixed = {
            {921570u, TicketOrigin::Registry, true, 1800000000u},
            {1091500u, TicketOrigin::Registry, false, 1750000000u},
        };
        CHECK(SelectBestForgeSource(mixed, chosen));
        CHECK_EQ(chosen.appId, 1091500u);
        CHECK(chosen.origin == TicketOrigin::Registry);
    }

    // 5. LiveCache always beats Registry (even lower AppId or higher expireTime in Registry).
    {
        const std::vector<ForgeCandidate> candidates = {
            {240u, TicketOrigin::Registry, false, 1900000000u},
            {7u, TicketOrigin::Registry, false, 1850000000u},
            {480u, TicketOrigin::LiveCache, false, 1750000000u},
        };
        ForgeCandidate chosen{};
        CHECK(SelectBestForgeSource(candidates, chosen));
        CHECK_EQ(chosen.appId, 480u);
        CHECK(chosen.origin == TicketOrigin::LiveCache);
    }

    // 6. Within Registry, fresher expireTime wins; ties prefer warmup sources (480, 7), then lowest AppId.
    {
        const std::vector<ForgeCandidate> byExpiry = {
            {7u, TicketOrigin::Registry, false, 1700001000u},
            {480u, TicketOrigin::Registry, false, 1700005000u},
            {730u, TicketOrigin::Registry, false, 1700009000u},
        };
        ForgeCandidate chosen{};
        CHECK(SelectBestForgeSource(byExpiry, chosen));
        CHECK_EQ(chosen.appId, 730u);

        const std::vector<ForgeCandidate> tiePreferred = {
            {240u, TicketOrigin::Registry, false, 1700005000u},
            {480u, TicketOrigin::Registry, false, 1700005000u},
        };
        CHECK(SelectBestForgeSource(tiePreferred, chosen));
        CHECK_EQ(chosen.appId, 480u);

        const std::vector<ForgeCandidate> tieLowest = {
            {730u, TicketOrigin::Registry, false, 1700005000u},
            {240u, TicketOrigin::Registry, false, 1700005000u},
        };
        CHECK(SelectBestForgeSource(tieLowest, chosen));
        CHECK_EQ(chosen.appId, 240u);
    }

    // 7. LiveCache is trusted even if appId is configured in Lua.
    {
        const std::vector<ForgeCandidate> liveLua = {
            {921570u, TicketOrigin::LiveCache, true, 1750000000u},
        };
        ForgeCandidate chosen{};
        CHECK(SelectBestForgeSource(liveLua, chosen));
        CHECK_EQ(chosen.appId, 921570u);
    }

    // 8. Only LiveCache satisfies session warmup; Registry fallback must not suppress online refresh.
    {
        CHECK(ShouldMarkWarmupReady(TicketOrigin::LiveCache));
        CHECK(!ShouldMarkWarmupReady(TicketOrigin::Registry));
    }
}
