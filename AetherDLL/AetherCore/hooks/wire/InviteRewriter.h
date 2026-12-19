#pragma once

#include <cstdint>
#include <cstring>
#include <string>
#include <string_view>
#include <vector>

#include "core/Constants.h"
#include "core/SteamTypes.h"

// ---------------------------------------------------------------------------
// Outbound invite rewriter for Spacewar-spoofed sessions (AetherOnline, UCO2,
// OFME).
//
// When BuildSpawnEnvBlock keeps the Steam overlay bound to the real appid (for
// native title, achievement icons and isolated stats cache), Steam's Shift+Tab
// invite action can stamp `realAppId` into the outbound invite instead of 480.
// Spacewar multiplayer lobbies live on AppID 480, so friends on Spacewar cannot
// join an invite carrying `realAppId`.
//
// This header provides pure, bounds-checked protobuf wire-format helpers that:
//   1. Rewrite `appid=<realAppId>` inside `[lobbyinvite ...]`, `[gameinvite ...]`
//      and `steam://joinlobby/<realAppId>/` inside length-delimited string
//      fields of `FriendMessages.SendMessage#1` / `ChatRoom.SendChatMessage#1`
//      (leaving ordinary chat messages completely untouched).
//   2. Rewrite varint field `app_id` (field 1) and header `routing_appid`
//      (field 3) from `realAppId` -> 480 in `CMsgClientMMSInviteToLobby`
//      (eMsg 6621).
// ---------------------------------------------------------------------------
namespace ac::hooks::invite {

inline constexpr std::uint32_t kClientFriendMsg = 791;
inline constexpr std::uint32_t kClientMMSCreateLobby = 6601;
inline constexpr std::uint32_t kClientMMSInviteToLobby = 6621;
inline constexpr std::uint32_t kProtoHeaderRoutingAppIdField = 3u;

namespace detail {

inline bool ReadVarint(const std::uint8_t* data, std::size_t len, std::size_t& pos, std::uint64_t& out) {
    out = 0;
    int shift = 0;
    while (pos < len && shift < 64) {
        const std::uint8_t b = data[pos++];
        out |= static_cast<std::uint64_t>(b & 0x7Fu) << shift;
        if ((b & 0x80u) == 0)
            return true;
        shift += 7;
    }
    return false;
}

inline void AppendVarint(std::vector<std::uint8_t>& out, std::uint64_t value) {
    while (value >= 0x80u) {
        out.push_back(static_cast<std::uint8_t>((value & 0x7Fu) | 0x80u));
        value >>= 7;
    }
    out.push_back(static_cast<std::uint8_t>(value));
}

inline bool SkipField(const std::uint8_t* data, std::size_t len, std::size_t& pos, std::uint32_t wireType) {
    switch (wireType) {
    case 0: { // varint
        std::uint64_t dummy = 0;
        return ReadVarint(data, len, pos, dummy);
    }
    case 1: // 64-bit
        if (len - pos < 8)
            return false;
        pos += 8;
        return true;
    case 2: { // length-delimited
        std::uint64_t subLen = 0;
        if (!ReadVarint(data, len, pos, subLen) || subLen > len - pos)
            return false;
        pos += static_cast<std::size_t>(subLen);
        return true;
    }
    case 5: // 32-bit
        if (len - pos < 4)
            return false;
        pos += 4;
        return true;
    default:
        return false;
    }
}

} // namespace detail

inline bool IsInviteServiceName(std::string_view name) {
    if (name == "FriendMessages.SendMessage#1" || name == "ChatRoom.SendChatMessage#1")
        return true;
    auto containsIgnoreCase = [](std::string_view haystack, std::string_view needle) {
        if (needle.empty() || haystack.size() < needle.size())
            return false;
        for (std::size_t i = 0; i + needle.size() <= haystack.size(); ++i) {
            bool match = true;
            for (std::size_t j = 0; j < needle.size(); ++j) {
                auto lower = [](char c) { return (c >= 'A' && c <= 'Z') ? static_cast<char>(c - 'A' + 'a') : c; };
                if (lower(haystack[i + j]) != lower(needle[j])) {
                    match = false;
                    break;
                }
            }
            if (match)
                return true;
        }
        return false;
    };
    return containsIgnoreCase(name, "invite") || containsIgnoreCase(name, "lobby");
}

// Rewrites Steam invite BBCode / joinlobby links in `text` from `realAppId` to
// Spacewar (480). Ordinary chat text without invite markers is never modified.
inline bool RewriteInviteText(std::string& text, steam::AppId realAppId) {
    if (realAppId == 0 || realAppId == constants::kSpacewarAppId)
        return false;

    const bool hasInviteMarker = text.find("[lobbyinvite") != std::string::npos ||
                                 text.find("[gameinvite") != std::string::npos ||
                                 text.find("steam://joinlobby/") != std::string::npos;
    if (!hasInviteMarker)
        return false;

    bool changed = false;
    const std::string realStr = std::to_string(realAppId);
    const std::string spacewarStr = std::to_string(constants::kSpacewarAppId);

    const std::string appAttr = "appid=" + realStr;
    const std::string appAttrNew = "appid=" + spacewarStr;
    std::size_t pos = 0;
    while ((pos = text.find(appAttr, pos)) != std::string::npos) {
        const std::size_t after = pos + appAttr.size();
        const bool boundary = after >= text.size() || (text[after] < '0' || text[after] > '9');
        if (boundary) {
            text.replace(pos, appAttr.size(), appAttrNew);
            pos += appAttrNew.size();
            changed = true;
        } else {
            pos = after;
        }
    }

    const std::string joinPrefix = "steam://joinlobby/" + realStr + "/";
    const std::string joinNew = "steam://joinlobby/" + spacewarStr + "/";
    pos = 0;
    while ((pos = text.find(joinPrefix, pos)) != std::string::npos) {
        text.replace(pos, joinPrefix.size(), joinNew);
        pos += joinNew.size();
        changed = true;
    }

    return changed;
}

// Rewrites invite BBCode inside length-delimited fields of a protobuf message.
// Returns true iff at least one field was modified and `out` holds the full
// re-encoded protobuf payload.
inline bool RewriteInviteStringsInProto(const std::uint8_t* data, std::size_t len, steam::AppId realAppId,
                                        std::vector<std::uint8_t>& out) {
    if (!data || len == 0 || realAppId == 0 || realAppId == constants::kSpacewarAppId)
        return false;

    out.clear();
    out.reserve(len + 16);
    std::size_t pos = 0;
    bool changed = false;

    while (pos < len) {
        const std::size_t fieldStart = pos;
        std::uint64_t tag = 0;
        if (!detail::ReadVarint(data, len, pos, tag) || tag == 0)
            return false;
        const std::uint32_t wireType = static_cast<std::uint32_t>(tag & 0x7u);
        if (wireType == 2) {
            std::uint64_t subLen = 0;
            if (!detail::ReadVarint(data, len, pos, subLen) || subLen > len - pos)
                return false;
            const std::size_t payloadStart = pos;
            pos += static_cast<std::size_t>(subLen);

            std::string candidate(reinterpret_cast<const char*>(data + payloadStart), static_cast<std::size_t>(subLen));
            if (RewriteInviteText(candidate, realAppId)) {
                detail::AppendVarint(out, tag);
                detail::AppendVarint(out, candidate.size());
                out.insert(out.end(), candidate.begin(), candidate.end());
                changed = true;
            } else {
                out.insert(out.end(), data + fieldStart, data + pos);
            }
        } else {
            if (!detail::SkipField(data, len, pos, wireType))
                return false;
            out.insert(out.end(), data + fieldStart, data + pos);
        }
    }
    return changed;
}

// Rewrites varint field `targetFieldNumber` from `realAppId` -> 480 in a
// protobuf payload (e.g. CMsgClientMMSInviteToLobby field 1 = app_id).
inline bool RewriteVarintAppIdInProto(const std::uint8_t* data, std::size_t len, std::uint32_t targetFieldNumber,
                                      steam::AppId realAppId, std::vector<std::uint8_t>& out) {
    if (!data || len == 0 || realAppId == 0 || realAppId == constants::kSpacewarAppId)
        return false;

    out.clear();
    out.reserve(len + 8);
    std::size_t pos = 0;
    bool changed = false;

    while (pos < len) {
        const std::size_t fieldStart = pos;
        std::uint64_t tag = 0;
        if (!detail::ReadVarint(data, len, pos, tag) || tag == 0)
            return false;
        const std::uint32_t fieldNum = static_cast<std::uint32_t>(tag >> 3);
        const std::uint32_t wireType = static_cast<std::uint32_t>(tag & 0x7u);
        if (wireType == 0 && fieldNum == targetFieldNumber) {
            std::uint64_t val = 0;
            if (!detail::ReadVarint(data, len, pos, val))
                return false;
            if (val == realAppId) {
                detail::AppendVarint(out, tag);
                detail::AppendVarint(out, constants::kSpacewarAppId);
                changed = true;
            } else {
                out.insert(out.end(), data + fieldStart, data + pos);
            }
        } else {
            if (!detail::SkipField(data, len, pos, wireType))
                return false;
            out.insert(out.end(), data + fieldStart, data + pos);
        }
    }
    return changed;
}

// Reads varint field `targetFieldNumber` without modifying the buffer.
// Returns true iff the field was found and decoded cleanly.
inline bool ExtractVarintField(const std::uint8_t* data, std::size_t len, std::uint32_t targetFieldNumber,
                               std::uint64_t& out) {
    if (!data || len == 0)
        return false;
    std::size_t pos = 0;
    while (pos < len) {
        std::uint64_t tag = 0;
        if (!detail::ReadVarint(data, len, pos, tag) || tag == 0)
            return false;
        const std::uint32_t fieldNum = static_cast<std::uint32_t>(tag >> 3);
        const std::uint32_t wireType = static_cast<std::uint32_t>(tag & 0x7u);
        if (wireType == 0 && fieldNum == targetFieldNumber) {
            return detail::ReadVarint(data, len, pos, out);
        }
        if (!detail::SkipField(data, len, pos, wireType))
            return false;
    }
    return false;
}

// Rewrites CMsgProtoBufHeader.routing_appid (field 3) from `realAppId` -> 480.
inline bool RewriteRoutingAppIdInHeader(const std::uint8_t* data, std::size_t len, steam::AppId realAppId,
                                        std::vector<std::uint8_t>& out) {
    return RewriteVarintAppIdInProto(data, len, kProtoHeaderRoutingAppIdField, realAppId, out);
}

} // namespace ac::hooks::invite
