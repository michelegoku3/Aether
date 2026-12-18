#pragma once

#include <cstddef>
#include <cstdint>
#include <cstring>

#include "core/Constants.h"
#include "core/SteamTypes.h"

// ---------------------------------------------------------------------------
// TicketReplyPolicy — pure decision logic for IClientUser::GetAppOwnershipTicketExtendedData.
//
// Determines whether Steam's post-call reply buffer should pass through
// untouched (Steam already served a real ticket), be skipped (unmanaged app or
// base/warmup app), or be replaced with a cached/forged ownership ticket.
// ---------------------------------------------------------------------------
namespace ac::ticket::policy {

enum class TicketReplyAction {
    PassThroughSteamTicket,
    SkipUnmanaged,
    SkipBaseApp,
    ForgeDirect,
    ForgePipeSubApp,
};

struct TicketReplyContext {
    steam::AppId reqAppId = 0;
    steam::AppId pipeAppId = 0;
    bool reqManaged = false;
    bool pipeManaged = false;
    std::uint32_t steamReplySize = 0;
};

inline constexpr bool IsBaseWarmupAppId(steam::AppId appId) {
    return appId == 7 || appId == constants::kSpacewarAppId || appId == 291550;
}

inline bool ReadSteamReplyTicketSize(const std::uint8_t* replyBase, std::size_t replyLen, std::uint32_t& sizeOut) {
    sizeOut = 0;
    if (!replyBase || replyLen < 1 + sizeof(std::uint32_t) || replyBase[0] != constants::kIpcReplyTag)
        return false;
    std::memcpy(&sizeOut, replyBase + 1, sizeof(sizeOut));
    return true;
}

inline TicketReplyAction DecideTicketReply(const TicketReplyContext& ctx) {
    if (ctx.steamReplySize > 0)
        return TicketReplyAction::PassThroughSteamTicket;
    if (ctx.reqAppId == 0)
        return TicketReplyAction::SkipUnmanaged;
    if (ctx.reqManaged)
        return TicketReplyAction::ForgeDirect;
    if (ctx.pipeManaged) {
        if (IsBaseWarmupAppId(ctx.reqAppId))
            return TicketReplyAction::SkipBaseApp;
        return TicketReplyAction::ForgePipeSubApp;
    }
    return TicketReplyAction::SkipUnmanaged;
}

} // namespace ac::ticket::policy
