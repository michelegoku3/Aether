#include "cases.h"

#include <array>
#include <cstdint>
#include <cstring>

#include "credentials/TicketReplyPolicy.h"

void TicketReplyPolicyTest() {
    using namespace ac::ticket::policy;

    // 1. ReadSteamReplyTicketSize parses valid IPC reply headers and rejects malformed buffers.
    {
        std::array<std::uint8_t, 8> buf{};
        buf[0] = ac::constants::kIpcReplyTag;
        const std::uint32_t expectedSize = 236;
        std::memcpy(buf.data() + 1, &expectedSize, sizeof(expectedSize));

        std::uint32_t parsed = 999;
        CHECK(ReadSteamReplyTicketSize(buf.data(), buf.size(), parsed));
        CHECK_EQ(parsed, expectedSize);

        // Zero size is valid (Steam returned "no ticket").
        const std::uint32_t zero = 0;
        std::memcpy(buf.data() + 1, &zero, sizeof(zero));
        CHECK(ReadSteamReplyTicketSize(buf.data(), buf.size(), parsed));
        CHECK_EQ(parsed, 0u);

        // Wrong tag byte must be rejected.
        buf[0] = 0x00;
        CHECK(!ReadSteamReplyTicketSize(buf.data(), buf.size(), parsed));
        CHECK_EQ(parsed, 0u);

        // Truncated or null buffer must be rejected.
        buf[0] = ac::constants::kIpcReplyTag;
        CHECK(!ReadSteamReplyTicketSize(buf.data(), 4, parsed));
        CHECK(!ReadSteamReplyTicketSize(nullptr, 8, parsed));
    }

    // 2. Steam already returned a valid ticket (> 0 bytes) -> pass through even for managed apps.
    {
        TicketReplyContext ctx{};
        ctx.reqAppId = 12345;
        ctx.pipeAppId = 12345;
        ctx.reqManaged = true;
        ctx.pipeManaged = true;
        ctx.steamReplySize = 240;
        CHECK(DecideTicketReply(ctx) == TicketReplyAction::PassThroughSteamTicket);
    }

    // 3. Managed app with empty Steam reply -> ForgeDirect.
    {
        TicketReplyContext ctx{};
        ctx.reqAppId = 12345;
        ctx.pipeAppId = 12345;
        ctx.reqManaged = true;
        ctx.pipeManaged = true;
        ctx.steamReplySize = 0;
        CHECK(DecideTicketReply(ctx) == TicketReplyAction::ForgeDirect);
    }

    // 4. Unlisted sub-app / DLC requested by a managed game pipe -> ForgePipeSubApp.
    {
        TicketReplyContext ctx{};
        ctx.reqAppId = 55501;
        ctx.pipeAppId = 12345;
        ctx.reqManaged = false;
        ctx.pipeManaged = true;
        ctx.steamReplySize = 0;
        CHECK(DecideTicketReply(ctx) == TicketReplyAction::ForgePipeSubApp);
    }

    // 5. Base/warmup apps (7, 480, 291550) are never forged even from a managed pipe.
    for (const ac::steam::AppId baseId : {7u, 480u, 291550u}) {
        TicketReplyContext ctx{};
        ctx.reqAppId = baseId;
        ctx.pipeAppId = 12345;
        ctx.reqManaged = false;
        ctx.pipeManaged = true;
        ctx.steamReplySize = 0;
        CHECK(DecideTicketReply(ctx) == TicketReplyAction::SkipBaseApp);
    }

    // 6. Unmanaged app on unmanaged pipe or zero reqAppId -> SkipUnmanaged.
    {
        TicketReplyContext ctx{};
        ctx.reqAppId = 99999;
        ctx.pipeAppId = 88888;
        ctx.reqManaged = false;
        ctx.pipeManaged = false;
        ctx.steamReplySize = 0;
        CHECK(DecideTicketReply(ctx) == TicketReplyAction::SkipUnmanaged);

        ctx.reqAppId = 0;
        ctx.pipeManaged = true;
        CHECK(DecideTicketReply(ctx) == TicketReplyAction::SkipUnmanaged);
    }
}
