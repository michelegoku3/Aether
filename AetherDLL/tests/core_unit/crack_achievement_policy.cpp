#include "cases.h"

#include <cstddef>
#include <string>
#include <vector>

#include "hooks/wire/CrackAchievementPolicy.h"

void CrackAchievementPolicyTest() {
    using namespace ac::achieve::crack;

    // 1. Bridge line protocol round-trip: ACH, STAT_I, STAT_F, STORE
    {
        const std::string line = FormatAchievementMsg(1091500u, 1700000123u, "ACH_FIRST_KILL");
        BridgeMessage msg;
        CHECK(ParseBridgeMessage(line, msg));
        CHECK(msg.kind == BridgeMsgKind::Achievement);
        CHECK_EQ(msg.appId, 1091500u);
        CHECK_EQ(msg.unlockTime, 1700000123u);
        CHECK_EQ(msg.name, std::string("ACH_FIRST_KILL"));
    }
    {
        const std::string line = FormatStatIntMsg(1091500u, 42, "STAT_KILLS");
        BridgeMessage msg;
        CHECK(ParseBridgeMessage(line, msg));
        CHECK(msg.kind == BridgeMsgKind::StatInt);
        CHECK_EQ(msg.appId, 1091500u);
        CHECK_EQ(msg.intValue, 42);
        CHECK_EQ(msg.name, std::string("STAT_KILLS"));
    }
    {
        const std::string line = FormatStatFloatMsg(1091500u, 3.5f, "STAT_DIST");
        BridgeMessage msg;
        CHECK(ParseBridgeMessage(line, msg));
        CHECK(msg.kind == BridgeMsgKind::StatFloat);
        CHECK_EQ(msg.appId, 1091500u);
        CHECK(msg.floatValue == 3.5f);
        CHECK_EQ(msg.name, std::string("STAT_DIST"));
    }
    {
        const std::string line = FormatStoreMsg(1091500u);
        BridgeMessage msg;
        CHECK(ParseBridgeMessage(line, msg));
        CHECK(msg.kind == BridgeMsgKind::Store);
        CHECK_EQ(msg.appId, 1091500u);
    }

    // 2. Rejects malformed / oversized / injection lines
    {
        BridgeMessage msg;
        CHECK(!ParseBridgeMessage("", msg));
        CHECK(!ParseBridgeMessage("BOGUS\t1\t2\tACH", msg));
        CHECK(!ParseBridgeMessage("ACH\t0\t100\tACH_ZERO_APP", msg));
        CHECK(!ParseBridgeMessage("ACH\t100\t100\t", msg));
        CHECK(!ParseBridgeMessage(std::string(600, 'A'), msg));
    }

    // 3. PendingIngestBuffer state machine: dedup, earliest timestamp wins, flush on schema ready
    {
        PendingIngestBuffer buf;
        CHECK(buf.BufferUnlock(100u, "ACH_A", 2000u, "level1_hook"));
        // Earlier timestamp updates the buffered entry instead of duplicating.
        CHECK(!buf.BufferUnlock(100u, "ACH_A", 1500u, "level2_watcher"));
        // Later timestamp does not overwrite earlier one.
        CHECK(!buf.BufferUnlock(100u, "ACH_A", 3000u, "level2_watcher"));
        // Zero timestamp never replaces a dated unlock.
        CHECK(!buf.BufferUnlock(100u, "ACH_A", 0u, "level2_watcher"));

        CHECK(buf.BufferStat(100u, "STAT_X", 10.0f, false, "level1_hook"));
        CHECK(!buf.BufferStat(100u, "STAT_X", 15.0f, false, "level1_hook")); // updates value in place

        CHECK(buf.MarkPrefetchRequested(100u));
        CHECK(!buf.MarkPrefetchRequested(100u)); // dedup prefetch trigger

        const auto drained = buf.TakeForApp(100u);
        CHECK_EQ(drained.unlocks.size(), 1u);
        CHECK_EQ(drained.unlocks[0].apiName, std::string("ACH_A"));
        CHECK_EQ(drained.unlocks[0].unlockTime, 1500u);
        CHECK_EQ(drained.stats.size(), 1u);
        CHECK(drained.stats[0].value == 15.0f);

        // Second drain is empty.
        const auto empty = buf.TakeForApp(100u);
        CHECK(empty.unlocks.empty());
        CHECK(empty.stats.empty());
    }

    // 4. Bounded capacity prevents unbounded growth
    {
        PendingIngestBuffer buf;
        for (std::uint32_t i = 0; i < kMaxPendingPerApp + 20u; ++i) {
            buf.BufferUnlock(200u, "ACH_" + std::to_string(i), 1000u + i, "level1_hook");
        }
        const auto drained = buf.TakeForApp(200u);
        CHECK_EQ(drained.unlocks.size(), kMaxPendingPerApp);
    }

    // 5. Native Steam toast payload ABI matches SteamUI CNotificationController::OnAchievementStored
    {
        static_assert(sizeof(UserAchievementStoredPayload) == 0x98u, "UserAchievementStored_t must be 152 bytes");
        static_assert(offsetof(UserAchievementStoredPayload, gameId) == 0x00u);
        static_assert(offsetof(UserAchievementStoredPayload, groupAchievement) == 0x08u);
        static_assert(offsetof(UserAchievementStoredPayload, achievementName) == 0x09u);
        static_assert(offsetof(UserAchievementStoredPayload, curProgress) == 0x8Cu);
        static_assert(offsetof(UserAchievementStoredPayload, maxProgress) == 0x90u);

        UserAchievementStoredPayload p{};
        CHECK(BuildAchievementStoredPayload(1091500u, "ACH_FIRST_KILL", p));
        CHECK_EQ(p.gameId, 1091500ull);
        CHECK_EQ(p.groupAchievement, 0u);
        CHECK_EQ(std::string(p.achievementName), std::string("ACH_FIRST_KILL"));
        CHECK_EQ(p.curProgress, 0u);
        CHECK_EQ(p.maxProgress, 0u);

        // Rejects invalid inputs.
        CHECK(!BuildAchievementStoredPayload(0u, "ACH_X", p));
        CHECK(!BuildAchievementStoredPayload(1091500u, "", p));

        // Safely truncates names >= 128 bytes with null terminator.
        const std::string longName(150, 'X');
        CHECK(BuildAchievementStoredPayload(1091500u, longName, p));
        CHECK_EQ(std::string(p.achievementName).size(), 127u);
    }

    // 6. Toast source policy: live unlocks emit toast, retroactive startup scans do not
    {
        CHECK(ShouldEmitToastForSource("level1_hook"));
        CHECK(ShouldEmitToastForSource("level2_watcher"));
        CHECK(ShouldEmitToastForSource("level2_session_end"));
        CHECK(!ShouldEmitToastForSource("level2_startup"));
        CHECK(!ShouldEmitToastForSource(""));
        CHECK(!ShouldEmitToastForSource("unknown"));
    }
}
