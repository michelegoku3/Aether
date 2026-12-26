#include "cases.h"

#include "hooks/steamclient/CloudGatePolicy.h"

#include <cstring>

using namespace ac::hooks::cloud;

void CloudGateTest() {
    // 1. Managed-unowned app: blocked across all steamclient + SteamUI gates.
    {
        CloudGateInputs in{};
        in.tracked = true;
        in.managed = true;
        const auto d = EvaluateCloudGate(in);
        CHECK(std::strcmp(d.ownershipClass, "managed-unowned") == 0);
        CHECK(d.blocked);
        CHECK(d.cloudEnabled == CloudEnabledAction::Block);
        CHECK(d.uiBulkCloudEnabled == CloudEnabledAction::Block);
        CHECK(d.syncState == CloudSyncAction::ForceSynchronized);
        CHECK(d.closeCloud == CloudCloseAction::ImmediateSuccess);
    }

    // 2. Managed app that is genuinely owned by the Steam account: never blocked.
    {
        CloudGateInputs in{};
        in.tracked = true;
        in.managed = true;
        in.owned = true;
        const auto d = EvaluateCloudGate(in);
        CHECK(std::strcmp(d.ownershipClass, "steam-provided") == 0);
        CHECK(!d.blocked);
        CHECK(d.cloudEnabled == CloudEnabledAction::Passthrough);
        CHECK(d.uiBulkCloudEnabled == CloudEnabledAction::Passthrough);
        CHECK(d.syncState == CloudSyncAction::Passthrough);
        CHECK(d.closeCloud == CloudCloseAction::Passthrough);
    }

    // 3. Real family-shared app with a .lua: IsCloudEnabledForApp allows, SteamUI
    //    bulk check passes through (respecting user's Steam Cloud toggle), sync/close pass through.
    {
        CloudGateInputs in{};
        in.tracked = true;
        in.managed = true;
        in.familyShared = true;
        const auto d = EvaluateCloudGate(in);
        CHECK(std::strcmp(d.ownershipClass, "family-shared") == 0);
        CHECK(!d.blocked);
        CHECK(d.cloudEnabled == CloudEnabledAction::Allow);
        CHECK(d.uiBulkCloudEnabled == CloudEnabledAction::Passthrough);
        CHECK(d.syncState == CloudSyncAction::Passthrough);
        CHECK(d.closeCloud == CloudCloseAction::Passthrough);
    }

    // 4. Untracked app: passthrough everywhere and not marked interesting.
    {
        CloudGateInputs in{};
        CHECK(!in.IsInteresting());
        const auto d = EvaluateCloudGate(in);
        CHECK(std::strcmp(d.ownershipClass, "untracked") == 0);
        CHECK(!d.blocked);
        CHECK(d.cloudEnabled == CloudEnabledAction::Passthrough);
        CHECK(d.uiBulkCloudEnabled == CloudEnabledAction::Passthrough);
        CHECK(d.syncState == CloudSyncAction::Passthrough);
        CHECK(d.closeCloud == CloudCloseAction::Passthrough);
    }

    // 5. Tracked without depot (lua-tracked only): not blocked, passthrough.
    {
        CloudGateInputs in{};
        in.tracked = true;
        CHECK(in.IsInteresting());
        const auto d = EvaluateCloudGate(in);
        CHECK(std::strcmp(d.ownershipClass, "lua-tracked") == 0);
        CHECK(!d.blocked);
        CHECK(d.cloudEnabled == CloudEnabledAction::Passthrough);
        CHECK(d.syncState == CloudSyncAction::Passthrough);
    }

    // 6. Managed without tracked (hot-reload edge): still blocked.
    {
        CloudGateInputs in{};
        in.managed = true;
        const auto d = EvaluateCloudGate(in);
        CHECK(std::strcmp(d.ownershipClass, "managed-unowned") == 0);
        CHECK(d.blocked);
        CHECK(d.cloudEnabled == CloudEnabledAction::Block);
        CHECK(d.uiBulkCloudEnabled == CloudEnabledAction::Block);
        CHECK(d.syncState == CloudSyncAction::ForceSynchronized);
    }

    // 7. Sync state and stage names for diagnostic logs.
    CHECK(std::strcmp(RemoteSyncStateName(static_cast<std::int32_t>(ERemoteSyncState::Disabled)), "disabled") == 0);
    CHECK(std::strcmp(RemoteSyncStateName(static_cast<std::int32_t>(ERemoteSyncState::Synchronized)), "synchronized") ==
          0);
    CHECK(std::strcmp(RemoteSyncStateName(static_cast<std::int32_t>(ERemoteSyncState::ChangesLocally)),
                      "changeslocally") == 0);
    CHECK(std::strcmp(RemoteSyncStateName(99), "invalid") == 0);
    CHECK(std::strcmp(CloudGateStageName(CloudGateStage::GetLastKnownSyncState), "get_last_known_sync_state") == 0);
    CHECK(std::strcmp(CloudGateStageName(CloudGateStage::UiBulkIsCloudEnabled), "ui_bulk_is_cloud_enabled") == 0);
    CHECK(std::strcmp(CloudGateStageName(CloudGateStage::UiBulkGetLastKnownSyncState),
                      "ui_bulk_get_last_known_sync_state") == 0);
    CHECK(std::strcmp(CloudGateOutcomeName(CloudGateOutcome::Block), "BLOCKED") == 0);
    CHECK(std::strcmp(CloudGateOutcomeName(CloudGateOutcome::Allow), "ALLOW") == 0);
    CHECK(std::strcmp(CloudGateOutcomeName(CloudGateOutcome::Passthrough), "passthrough") == 0);

    // 8. Transition tracker: logs once on first sight, deduplicates steady state,
    //    and re-logs on ownership/outcome transitions (e.g. startup ownership race
    //    or hot .lua removal).
    {
        CloudGateLogTracker tracker;
        const auto t1 = tracker.Record(4001890, CloudGateStage::UiBulkGetLastKnownSyncState, CloudGateOutcome::Block,
                                       "managed-unowned");
        CHECK(t1.shouldLog);
        CHECK(!t1.isTransition);
        CHECK(!t1.capacityReached);
        CHECK_EQ(tracker.Size(), std::size_t{1});

        // Repeat identical call: deduplicated.
        const auto t2 = tracker.Record(4001890, CloudGateStage::UiBulkGetLastKnownSyncState, CloudGateOutcome::Block,
                                       "managed-unowned");
        CHECK(!t2.shouldLog);
        CHECK(!t2.isTransition);

        // Same app, different stage: tracked independently.
        const auto t3 =
            tracker.Record(4001890, CloudGateStage::UiBulkIsCloudEnabled, CloudGateOutcome::Block, "managed-unowned");
        CHECK(t3.shouldLog);
        CHECK(!t3.isTransition);
        CHECK_EQ(tracker.Size(), std::size_t{2});

        // Ownership resolves later (startup race: managed-unowned -> steam-provided).
        const auto t4 = tracker.Record(4001890, CloudGateStage::UiBulkGetLastKnownSyncState,
                                       CloudGateOutcome::Passthrough, "steam-provided");
        CHECK(t4.shouldLog);
        CHECK(t4.isTransition);
        CHECK(t4.previousOutcome == CloudGateOutcome::Block);
        CHECK(std::strcmp(t4.previousClass, "managed-unowned") == 0);
        CHECK_EQ(tracker.Size(), std::size_t{2});

        // Steady state after transition: deduplicated again.
        const auto t5 = tracker.Record(4001890, CloudGateStage::UiBulkGetLastKnownSyncState,
                                       CloudGateOutcome::Passthrough, "steam-provided");
        CHECK(!t5.shouldLog);
    }

    // 9. Bounded capacity: refuses new keys once full, still updates existing keys.
    {
        CloudGateLogTracker tracker;
        const auto a =
            tracker.Record(100, CloudGateStage::GetLastKnownSyncState, CloudGateOutcome::Block, "managed-unowned", 2);
        const auto b =
            tracker.Record(200, CloudGateStage::GetLastKnownSyncState, CloudGateOutcome::Block, "managed-unowned", 2);
        CHECK(a.shouldLog && b.shouldLog);
        CHECK_EQ(tracker.Size(), std::size_t{2});

        const auto c =
            tracker.Record(300, CloudGateStage::GetLastKnownSyncState, CloudGateOutcome::Block, "managed-unowned", 2);
        CHECK(!c.shouldLog);
        CHECK(c.capacityReached);
        CHECK_EQ(tracker.Size(), std::size_t{2});

        // Existing key still transitions even at capacity.
        const auto a2 =
            tracker.Record(100, CloudGateStage::GetLastKnownSyncState, CloudGateOutcome::Passthrough, "untracked", 2);
        CHECK(a2.shouldLog);
        CHECK(a2.isTransition);
        CHECK(!a2.capacityReached);
    }
}
