#pragma once

#include <charconv>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <string>
#include <string_view>
#include <unordered_map>
#include <unordered_set>
#include <vector>

// ---------------------------------------------------------------------------
// CrackAchievementPolicy — pure bridge wire codec and schema-wait state
// machine for external (crack/emulator) achievement ingestion.
//
// Zero Win32, zero disk I/O, zero globals. Shared between AetherPayload
// (client formatter), AetherCore (server parser + pending buffer), and
// core_unit_tests.
// ---------------------------------------------------------------------------
namespace ac::achieve::crack {

inline constexpr std::size_t kMaxBridgeLineLen = 512u;
inline constexpr std::size_t kMaxApiNameLen = 128u;
inline constexpr std::size_t kMaxPendingPerApp = 256u;
inline constexpr std::size_t kMaxPendingApps = 32u;

enum class BridgeMsgKind {
    Invalid,
    Achievement,
    StatInt,
    StatFloat,
    Store,
};

struct BridgeMessage {
    BridgeMsgKind kind = BridgeMsgKind::Invalid;
    std::uint32_t appId = 0;
    std::uint32_t unlockTime = 0;
    std::int32_t intValue = 0;
    float floatValue = 0.0f;
    std::string name;
};

inline bool IsSafeToken(std::string_view name) noexcept {
    if (name.empty() || name.size() > kMaxApiNameLen)
        return false;
    for (char c : name) {
        const unsigned char u = static_cast<unsigned char>(c);
        if (u < 0x20u || c == '\t' || c == '\r' || c == '\n')
            return false;
    }
    return true;
}

inline std::string FormatAchievementMsg(std::uint32_t appId, std::uint32_t unlockTime, std::string_view apiName) {
    if (appId == 0u || !IsSafeToken(apiName))
        return {};
    std::string out = "ACH\t" + std::to_string(appId) + "\t" + std::to_string(unlockTime) + "\t";
    out.append(apiName);
    out.push_back('\n');
    return out;
}

inline std::string FormatStatIntMsg(std::uint32_t appId, std::int32_t value, std::string_view statName) {
    if (appId == 0u || !IsSafeToken(statName))
        return {};
    std::string out = "STAT_I\t" + std::to_string(appId) + "\t" + std::to_string(value) + "\t";
    out.append(statName);
    out.push_back('\n');
    return out;
}

inline std::string FormatStatFloatMsg(std::uint32_t appId, float value, std::string_view statName) {
    if (appId == 0u || !IsSafeToken(statName))
        return {};
    std::string out = "STAT_F\t" + std::to_string(appId) + "\t" + std::to_string(value) + "\t";
    out.append(statName);
    out.push_back('\n');
    return out;
}

inline std::string FormatStoreMsg(std::uint32_t appId) {
    if (appId == 0u)
        return {};
    return "STORE\t" + std::to_string(appId) + "\n";
}

inline bool ParseBridgeMessage(std::string_view raw, BridgeMessage& out) {
    out = BridgeMessage{};
    while (!raw.empty() && (raw.back() == '\n' || raw.back() == '\r'))
        raw.remove_suffix(1);
    if (raw.empty() || raw.size() > kMaxBridgeLineLen)
        return false;

    auto nextField = [&](std::size_t& pos, std::string_view& field) -> bool {
        if (pos > raw.size())
            return false;
        const std::size_t tab = raw.find('\t', pos);
        if (tab == std::string_view::npos) {
            field = raw.substr(pos);
            pos = raw.size() + 1;
        } else {
            field = raw.substr(pos, tab - pos);
            pos = tab + 1;
        }
        return true;
    };

    std::size_t pos = 0;
    std::string_view verb;
    std::string_view appStr;
    if (!nextField(pos, verb) || !nextField(pos, appStr))
        return false;

    std::uint32_t appId = 0;
    const auto [appEnd, appEc] = std::from_chars(appStr.data(), appStr.data() + appStr.size(), appId);
    if (appEc != std::errc{} || appEnd != appStr.data() + appStr.size() || appId == 0u)
        return false;
    out.appId = appId;

    if (verb == "STORE") {
        out.kind = BridgeMsgKind::Store;
        return true;
    }

    std::string_view valStr;
    std::string_view nameStr;
    if (!nextField(pos, valStr) || !nextField(pos, nameStr) || !IsSafeToken(nameStr))
        return false;
    out.name = std::string(nameStr);

    if (verb == "ACH") {
        std::uint32_t t = 0;
        const auto [tEnd, tEc] = std::from_chars(valStr.data(), valStr.data() + valStr.size(), t);
        if (tEc != std::errc{} || tEnd != valStr.data() + valStr.size())
            return false;
        out.kind = BridgeMsgKind::Achievement;
        out.unlockTime = t;
        return true;
    }
    if (verb == "STAT_I") {
        std::int32_t v = 0;
        const auto [vEnd, vEc] = std::from_chars(valStr.data(), valStr.data() + valStr.size(), v);
        if (vEc != std::errc{} || vEnd != valStr.data() + valStr.size())
            return false;
        out.kind = BridgeMsgKind::StatInt;
        out.intValue = v;
        return true;
    }
    if (verb == "STAT_F") {
        const std::string copy(valStr);
        char* endPtr = nullptr;
        const float v = std::strtof(copy.c_str(), &endPtr);
        if (endPtr == copy.c_str() || *endPtr != '\0')
            return false;
        out.kind = BridgeMsgKind::StatFloat;
        out.floatValue = v;
        return true;
    }
    return false;
}

// ---------------------------------------------------------------------------
// PendingIngestBuffer — bounded schema/account-wait buffer.
//
// When a crack unlocks an achievement before UserGameStatsSchema_<appid>.bin
// has been transcribed (or before login completes), unlocks and stats are
// staged here, deduplicated by API name, and drained atomically when
// OnSchemaReady(appId) fires.
// ---------------------------------------------------------------------------
struct PendingUnlockItem {
    std::string apiName;
    std::uint32_t unlockTime = 0;
    std::string source;
};

struct PendingStatItem {
    std::string statName;
    float value = 0.0f;
    bool isFloat = false;
    std::string source;
};

struct DrainedPending {
    std::vector<PendingUnlockItem> unlocks;
    std::vector<PendingStatItem> stats;
};

class PendingIngestBuffer {
  public:
    // Returns true if a new entry was inserted, false if merged/dropped.
    bool BufferUnlock(std::uint32_t appId, const std::string& apiName, std::uint32_t unlockTime, const char* source) {
        if (appId == 0u || apiName.empty())
            return false;
        auto it = byApp_.find(appId);
        if (it == byApp_.end()) {
            if (byApp_.size() >= kMaxPendingApps)
                return false;
            it = byApp_.emplace(appId, AppBucket{}).first;
        }
        AppBucket& bucket = it->second;
        for (auto& existing : bucket.unlocks) {
            if (existing.apiName == apiName) {
                if (unlockTime != 0u && (existing.unlockTime == 0u || unlockTime < existing.unlockTime))
                    existing.unlockTime = unlockTime;
                return false;
            }
        }
        if (bucket.unlocks.size() >= kMaxPendingPerApp)
            return false;
        bucket.unlocks.push_back(PendingUnlockItem{apiName, unlockTime, source ? source : ""});
        return true;
    }

    // Returns true if a new stat entry was inserted, false if updated/dropped.
    bool BufferStat(std::uint32_t appId, const std::string& statName, float value, bool isFloat, const char* source) {
        if (appId == 0u || statName.empty())
            return false;
        auto it = byApp_.find(appId);
        if (it == byApp_.end()) {
            if (byApp_.size() >= kMaxPendingApps)
                return false;
            it = byApp_.emplace(appId, AppBucket{}).first;
        }
        AppBucket& bucket = it->second;
        for (auto& existing : bucket.stats) {
            if (existing.statName == statName) {
                existing.value = value;
                existing.isFloat = isFloat;
                return false;
            }
        }
        if (bucket.stats.size() >= kMaxPendingPerApp)
            return false;
        bucket.stats.push_back(PendingStatItem{statName, value, isFloat, source ? source : ""});
        return true;
    }

    // Returns true the first time prefetch is marked for `appId`.
    bool MarkPrefetchRequested(std::uint32_t appId) { return prefetchRequested_.insert(appId).second; }

    DrainedPending TakeForApp(std::uint32_t appId) {
        DrainedPending out;
        const auto it = byApp_.find(appId);
        if (it == byApp_.end())
            return out;
        out.unlocks = std::move(it->second.unlocks);
        out.stats = std::move(it->second.stats);
        byApp_.erase(it);
        return out;
    }

    std::vector<std::uint32_t> PendingAppIds() const {
        std::vector<std::uint32_t> ids;
        ids.reserve(byApp_.size());
        for (const auto& [appId, _] : byApp_)
            ids.push_back(appId);
        return ids;
    }

  private:
    struct AppBucket {
        std::vector<PendingUnlockItem> unlocks;
        std::vector<PendingStatItem> stats;
    };
    std::unordered_map<std::uint32_t, AppBucket> byApp_;
    std::unordered_set<std::uint32_t> prefetchRequested_;
};

// Steamworks UserAchievementStored_t callback payload (callback ID 1103 / 0x44F).
// Layout matches CNotificationController::OnAchievementStored in SteamUI and
// CUserStats in steamclient64 (152 bytes total).
#pragma pack(push, 8)
struct UserAchievementStoredPayload {
    std::uint64_t gameId = 0;          // +0x00: pure 32-bit appId (high 32 bits must be 0)
    std::uint8_t groupAchievement = 0; // +0x08
    char achievementName[128] = {};    // +0x09: null-terminated API name
    std::uint8_t pad[3] = {};          // +0x89
    std::uint32_t curProgress = 0;     // +0x8C
    std::uint32_t maxProgress = 0;     // +0x90
    std::uint32_t tailPad = 0;         // +0x94
};
#pragma pack(pop)

static_assert(sizeof(UserAchievementStoredPayload) == 0x98u, "UserAchievementStoredPayload must be 152 bytes");

inline bool BuildAchievementStoredPayload(std::uint32_t appId, std::string_view apiName,
                                          UserAchievementStoredPayload& out) noexcept {
    out = UserAchievementStoredPayload{};
    if (appId == 0u || apiName.empty())
        return false;
    out.gameId = static_cast<std::uint64_t>(appId);
    out.groupAchievement = 0u;
    const std::size_t copyLen = apiName.size() < 127u ? apiName.size() : 127u;
    std::memcpy(out.achievementName, apiName.data(), copyLen);
    out.achievementName[copyLen] = '\0';
    return true;
}

// Retroactive startup imports must never spam toasts on Steam boot; only live
// unlock sources emit the native Steam achievement notification.
inline bool ShouldEmitToastForSource(std::string_view source) noexcept {
    return source == "level1_hook" || source == "level2_watcher" || source == "level2_session_end";
}

} // namespace ac::achieve::crack
