#include "cases.h"
#include "hooks/wire/InviteRewriter.h"

#include <cstdint>
#include <string>
#include <vector>

namespace inv = ac::hooks::invite;

void InviteRewriterTest() {
    // 1. BBCode lobbyinvite + joinlobby link are rewritten to 480.
    {
        std::string msg = "[lobbyinvite appid=3164500 lobbyid=109775241234567890][/lobbyinvite]";
        CHECK(inv::RewriteInviteText(msg, 3164500u));
        CHECK_EQ(msg, std::string("[lobbyinvite appid=480 lobbyid=109775241234567890][/lobbyinvite]"));
    }
    {
        std::string msg = "Join me: steam://joinlobby/4001890/109775241234567890/76561198000000000";
        CHECK(inv::RewriteInviteText(msg, 4001890u));
        CHECK_EQ(msg, std::string("Join me: steam://joinlobby/480/109775241234567890/76561198000000000"));
    }

    // 2. Ordinary chat text or wrong appid is never touched.
    {
        std::string chat = "My favorite appid=3164500 game";
        CHECK(!inv::RewriteInviteText(chat, 3164500u));
        CHECK_EQ(chat, std::string("My favorite appid=3164500 game"));

        std::string otherInvite = "[lobbyinvite appid=31645000 lobbyid=123][/lobbyinvite]";
        CHECK(!inv::RewriteInviteText(otherInvite, 3164500u));
    }

    // 3. Protobuf string field rewrite preserves surrounding fields cleanly.
    {
        // Field 1 (varint steamid=42), Field 3 (string invite), Field 4 (varint chat_entry_type=1).
        std::vector<std::uint8_t> raw;
        inv::detail::AppendVarint(raw, (1u << 3) | 0u);
        inv::detail::AppendVarint(raw, 42u);
        const std::string body = "[lobbyinvite appid=4001890 lobbyid=999][/lobbyinvite]";
        inv::detail::AppendVarint(raw, (3u << 3) | 2u);
        inv::detail::AppendVarint(raw, body.size());
        raw.insert(raw.end(), body.begin(), body.end());
        inv::detail::AppendVarint(raw, (4u << 3) | 0u);
        inv::detail::AppendVarint(raw, 1u);

        std::vector<std::uint8_t> out;
        CHECK(inv::RewriteInviteStringsInProto(raw.data(), raw.size(), 4001890u, out));
        // Re-running on already rewritten buffer is a no-op.
        std::vector<std::uint8_t> second;
        CHECK(!inv::RewriteInviteStringsInProto(out.data(), out.size(), 4001890u, second));
    }

    // 4. Protobuf varint app_id rewrite (e.g. CMsgClientMMSInviteToLobby field 1).
    {
        CHECK_EQ(inv::kClientMMSInviteToLobby, 6621u);

        std::vector<std::uint8_t> raw;
        inv::detail::AppendVarint(raw, (1u << 3) | 0u);
        inv::detail::AppendVarint(raw, 3164500u);
        inv::detail::AppendVarint(raw, (2u << 3) | 1u); // 64-bit fixed lobby id
        for (int i = 0; i < 8; ++i)
            raw.push_back(static_cast<std::uint8_t>(i + 1));

        std::vector<std::uint8_t> out;
        CHECK(inv::RewriteVarintAppIdInProto(raw.data(), raw.size(), 1u, 3164500u, out));
        CHECK(!inv::RewriteVarintAppIdInProto(raw.data(), raw.size(), 1u, 999999u, out));
    }

    // 4b. CMsgProtoBufHeader routing_appid (field 3) rewrite preserves surrounding fields.
    {
        std::vector<std::uint8_t> hdr;
        inv::detail::AppendVarint(hdr, (1u << 3) | 1u); // fixed64 steamid
        for (int i = 0; i < 8; ++i)
            hdr.push_back(static_cast<std::uint8_t>(0x10 + i));
        inv::detail::AppendVarint(hdr, (2u << 3) | 0u); // int32 client_sessionid
        inv::detail::AppendVarint(hdr, 12345u);
        inv::detail::AppendVarint(hdr, (3u << 3) | 0u); // uint32 routing_appid
        inv::detail::AppendVarint(hdr, 4001890u);
        inv::detail::AppendVarint(hdr, (10u << 3) | 1u); // fixed64 jobid_source
        for (int i = 0; i < 8; ++i)
            hdr.push_back(static_cast<std::uint8_t>(0x20 + i));

        std::vector<std::uint8_t> out;
        CHECK(inv::RewriteRoutingAppIdInHeader(hdr.data(), hdr.size(), 4001890u, out));
        std::vector<std::uint8_t> second;
        CHECK(!inv::RewriteRoutingAppIdInHeader(out.data(), out.size(), 4001890u, second));
        CHECK(!inv::RewriteRoutingAppIdInHeader(hdr.data(), hdr.size(), 999999u, second));
    }

    // 5. Truncated/corrupt protobuf returns false safely.
    {
        const std::uint8_t bad[] = {0x1Au, 0x7Fu, 0x01u};
        std::vector<std::uint8_t> out;
        CHECK(!inv::RewriteInviteStringsInProto(bad, sizeof(bad), 3164500u, out));
    }

    // 6. Service name matcher.
    CHECK(inv::IsInviteServiceName("FriendMessages.SendMessage#1"));
    CHECK(inv::IsInviteServiceName("ChatRoom.SendChatMessage#1"));
    CHECK(inv::IsInviteServiceName("Friends.InviteUserToCurrentGame#1"));
    CHECK(!inv::IsInviteServiceName("Player.GetUserStats#1"));

    // 7. Read-only varint extraction for lobby/invite diagnostic logging.
    {
        CHECK_EQ(inv::kClientMMSCreateLobby, 6601u);

        std::vector<std::uint8_t> raw;
        inv::detail::AppendVarint(raw, (1u << 3) | 0u);
        inv::detail::AppendVarint(raw, 480u);
        inv::detail::AppendVarint(raw, (3u << 3) | 0u);
        inv::detail::AppendVarint(raw, 4001890u);

        std::uint64_t val = 0;
        CHECK(inv::ExtractVarintField(raw.data(), raw.size(), 1u, val));
        CHECK_EQ(val, 480u);
        CHECK(inv::ExtractVarintField(raw.data(), raw.size(), 3u, val));
        CHECK_EQ(val, 4001890u);
        CHECK(!inv::ExtractVarintField(raw.data(), raw.size(), 9u, val));

        const std::uint8_t bad[] = {0x08u, 0x80u};
        CHECK(!inv::ExtractVarintField(bad, sizeof(bad), 1u, val));
    }
}
