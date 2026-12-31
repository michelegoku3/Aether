#include "cases.h"

#include <cstdint>
#include <vector>

#include "hooks/license/LicenseDispatchPolicy.h"

namespace {

using ac::hooks::license::policy::CanDrainLicenseWork;
using ac::hooks::license::policy::LicenseDispatchBatch;
using ac::hooks::license::policy::LicenseDispatchQueue;
using ac::steam::AppId;

void OnlyDrainsOnMainThreadOutermostUnnested() {
    CHECK(!CanDrainLicenseWork(false, 0, false));
    CHECK(!CanDrainLicenseWork(true, 1, false));
    CHECK(!CanDrainLicenseWork(true, 2, false));
    CHECK(!CanDrainLicenseWork(true, 0, true));
    CHECK(CanDrainLicenseWork(true, 0, false));
}

void CoalescesRequestsAndPreservesFirstSeenOrder() {
    LicenseDispatchQueue q;
    CHECK(!q.HasPendingWork());
    CHECK(!q.HasPendingLicenseState());

    q.RequestAcquirePackage0();
    q.RequestHotReload();
    q.RequestRefresh();
    q.RequestApp(0);
    q.RequestApp(3618390);
    q.RequestApp(4809710);
    q.RequestApp(3618390);
    q.RequestUpdateCheck(0);
    q.RequestUpdateCheck(3618390);
    q.RequestUpdateCheck(3618390);

    CHECK(q.HasPendingWork());
    CHECK(q.HasPendingLicenseState());

    const LicenseDispatchBatch batch = q.TakeBatch();
    CHECK(!batch.Empty());
    CHECK(batch.acquirePackage0);
    CHECK(batch.hotReload);
    CHECK(batch.refresh);
    CHECK(batch.apps == (std::vector<AppId>{3618390, 4809710}));
    CHECK(batch.updateCheckApps == (std::vector<AppId>{3618390}));

    // Taking the batch empties the pending queue until new work arrives.
    CHECK(!q.HasPendingWork());
    CHECK(!q.HasPendingLicenseState());
    CHECK(q.TakeBatch().Empty());
}

void UpdateChecksAloneDoNotDeferUiRecheck() {
    LicenseDispatchQueue q;
    q.RequestUpdateCheck(3618390);
    CHECK(q.HasPendingWork());
    CHECK(!q.HasPendingLicenseState());
    CHECK(!q.ShouldDeferUiRecheck(1000, 500));
}

void UiRecheckDefersWhileLicenseWorkPendingUpToTimeout() {
    LicenseDispatchQueue q;
    q.RequestHotReload();

    CHECK(q.ShouldDeferUiRecheck(1000, 500));
    CHECK(q.ShouldDeferUiRecheck(1499, 500));
    // Once the wait budget expires, UI rechecks stop waiting so an idle or
    // offline client cannot stall card updates indefinitely.
    CHECK(!q.ShouldDeferUiRecheck(1500, 500));

    // Draining clears the state and resets the defer timer for future batches.
    const auto batch = q.TakeBatch();
    CHECK(!batch.Empty());
    CHECK(!q.ShouldDeferUiRecheck(1600, 500));

    q.RequestApp(3618390);
    CHECK(q.ShouldDeferUiRecheck(2000, 500));
    CHECK(q.ShouldDeferUiRecheck(2400, 500));
    CHECK(!q.ShouldDeferUiRecheck(2500, 500));
}

void RemoveAppCancelsPendingAddAndDefersUiRecheck() {
    LicenseDispatchQueue q;
    q.RequestRemoveApp(0);
    CHECK(!q.HasPendingWork());

    // App queued for Package 0 before Steam confirms family share: removal must
    // supersede the pending add so one drain does not add then leave stale.
    q.RequestApp(2868840);
    q.RequestRemoveApp(2868840);
    q.RequestRemoveApp(2868840);
    CHECK(q.HasPendingWork());
    CHECK(q.HasPendingLicenseState());
    CHECK(q.ShouldDeferUiRecheck(3000, 500));

    const auto batch1 = q.TakeBatch();
    CHECK(batch1.apps.empty());
    CHECK(batch1.removeApps == (std::vector<AppId>{2868840}));
    CHECK(!q.HasPendingWork());
    CHECK(!q.HasPendingLicenseState());

    // Conversely, re-classifying back to spoofed cancels a pending removal.
    q.RequestRemoveApp(2868840);
    q.RequestApp(2868840);
    const auto batch2 = q.TakeBatch();
    CHECK(batch2.apps == (std::vector<AppId>{2868840}));
    CHECK(batch2.removeApps.empty());

    // Removed library roots wait in retireApps (deferring UI rechecks) until
    // BMainLoop drains package-0 pruning and probes Steam ownership.
    q.RequestRetireApp(0);
    q.RequestRetireApp(383980);
    q.RequestRetireApp(383980);
    CHECK(q.HasPendingWork());
    CHECK(q.HasPendingLicenseState());
    CHECK(q.ShouldDeferUiRecheck(4000, 500));
    const auto batch3 = q.TakeBatch();
    CHECK(batch3.retireApps == (std::vector<AppId>{383980}));
    CHECK(!q.HasPendingWork());
    CHECK(!q.HasPendingLicenseState());
}

void UnappliedRefreshRetriesWithinBudgetAndRechecksOnlyWhenApplied() {
    using ac::hooks::license::policy::ShouldNotifyUiAfterRefresh;
    using ac::hooks::license::policy::ShouldRunLicenseRefresh;

    // Unrelated refreshes before package 0 has been acquired/seeded (and without
    // any package-0 mutation) must not ask Steam to mark license 0 changed.
    CHECK(!ShouldRunLicenseRefresh(/*package0Seeded=*/false, /*package0Published=*/false, /*didMutate=*/false));
    CHECK(ShouldRunLicenseRefresh(/*package0Seeded=*/true, /*package0Published=*/false, /*didMutate=*/false));
    CHECK(ShouldRunLicenseRefresh(/*package0Seeded=*/false, /*package0Published=*/true, /*didMutate=*/false));
    CHECK(ShouldRunLicenseRefresh(/*package0Seeded=*/false, /*package0Published=*/false, /*didMutate=*/true));

    CHECK(!ShouldNotifyUiAfterRefresh(true, true, false, true));
    CHECK(!ShouldNotifyUiAfterRefresh(true, true, true, false));
    CHECK(ShouldNotifyUiAfterRefresh(false, true, true, true));
    CHECK(ShouldNotifyUiAfterRefresh(true, false, true, true));

    LicenseDispatchQueue q;
    q.RequestRemoveApp(2868840);
    const auto initial = q.TakeBatch();
    CHECK(initial.removeApps == (std::vector<AppId>{2868840}));

    bool cleared = false;
    q.NoteRefreshResult(/*applied=*/false, /*nowMs=*/1000, cleared);
    CHECK(!cleared);
    CHECK(q.rebuildPending);
    CHECK_EQ(q.refreshRetryCount, 1u);

    // Does not spin before the retry interval elapses.
    CHECK(!q.MaybeQueuePendingRetry(/*nowMs=*/2500, /*retryIntervalMs=*/2000, /*maxAttempts=*/3));
    CHECK(!q.HasPendingWork());

    // Once the interval elapses, queues a coalesced poll-only refresh retry.
    CHECK(q.MaybeQueuePendingRetry(/*nowMs=*/3000, /*retryIntervalMs=*/2000, /*maxAttempts=*/3));
    CHECK(q.HasPendingWork());
    const auto retry1 = q.TakeBatch();
    CHECK(retry1.retryPoll);
    CHECK(!retry1.refresh);

    // Failing again bumps attempt count; reaching maxAttempts stops polling.
    q.NoteRefreshResult(false, 3000, cleared);
    CHECK_EQ(q.refreshRetryCount, 2u);
    CHECK(q.MaybeQueuePendingRetry(5000, 2000, 3));
    (void)q.TakeBatch();
    q.NoteRefreshResult(false, 5000, cleared);
    CHECK_EQ(q.refreshRetryCount, 3u);
    CHECK(!q.MaybeQueuePendingRetry(9000, 2000, 3));

    // A later Steam-native ProcessPendingLicenseUpdates() == true resolves
    // the pending rebuild cleanly; a second call is a no-op.
    CHECK(q.NoteExternalUpdatesApplied());
    CHECK(!q.rebuildPending);
    CHECK_EQ(q.refreshRetryCount, 0u);
    CHECK(!q.NoteExternalUpdatesApplied());

    // A real dirtying refresh resets the retry budget to 1 on failure; a
    // subsequent applied=true clears rebuildPending and reports cleared=true.
    q.NoteRefreshResult(false, 10000, cleared, /*resetRetryBudget=*/true);
    q.NoteRefreshResult(false, 12000, cleared, /*resetRetryBudget=*/false);
    CHECK_EQ(q.refreshRetryCount, 2u);
    q.NoteRefreshResult(false, 13000, cleared, /*resetRetryBudget=*/true);
    CHECK_EQ(q.refreshRetryCount, 1u);
    q.NoteRefreshResult(true, 14000, cleared, /*resetRetryBudget=*/false);
    CHECK(cleared);
    CHECK(!q.rebuildPending);
}

void GuardsAppLicensesReloadForcingUntilPackage0Ready() {
    using ac::hooks::license::policy::ShouldForceAppLicensesReload;

    // On a 0-license account before package 0 has been seeded/published,
    // forcing m_bReloadAll on Steam's empty AppLicensesChanged traps SteamUI in
    // GetAppsToSendToLibrary ("failed to get subscribed apps").
    CHECK(!ShouldForceAppLicensesReload(/*package0Ready=*/false, /*package0AppCount=*/0,
                                        /*aetherRefreshInFlight=*/false));
    CHECK(!ShouldForceAppLicensesReload(/*package0Ready=*/true, /*package0AppCount=*/0,
                                        /*aetherRefreshInFlight=*/false));
    CHECK(!ShouldForceAppLicensesReload(/*package0Ready=*/false, /*package0AppCount=*/5,
                                        /*aetherRefreshInFlight=*/false));

    // Once package 0 is ready with configured/owned apps, or while Aether's
    // own license refresh is actively executing, m_bReloadAll is forced.
    CHECK(ShouldForceAppLicensesReload(/*package0Ready=*/true, /*package0AppCount=*/1,
                                       /*aetherRefreshInFlight=*/false));
    CHECK(ShouldForceAppLicensesReload(/*package0Ready=*/false, /*package0AppCount=*/0,
                                       /*aetherRefreshInFlight=*/true));
}

void HotReloadPruneIdsSkipsStillSeedableIds() {
    using ac::hooks::license::policy::ComputeHotReloadPruneIds;

    // Pin-only edit on 2868840.lua: unload queued [2868840..2868843] into
    // pendingRemovals, then parse re-added the exact same IDs into seedableIds.
    // Net prune list must be empty so Package 0 is not needlessly churned.
    const std::vector<AppId> pinOnlyRemovals = {2868840, 2868841, 2868842, 2868843};
    const std::vector<AppId> seedable = {2868840, 2868841, 2868842, 2868843, 993090};
    CHECK(ComputeHotReloadPruneIds(pinOnlyRemovals, seedable, {}).empty());

    // Real removal + family root: IDs no longer in seedableIds and family roots
    // are both returned (deduplicated, excluding 0).
    const std::vector<AppId> mixedRemovals = {0, 2868840, 555000, 555001, 555000};
    const std::vector<AppId> familyRoots = {431960, 555000, 0};
    const std::vector<AppId> pruned = ComputeHotReloadPruneIds(mixedRemovals, seedable, familyRoots);
    CHECK(pruned == (std::vector<AppId>{555000, 555001, 431960}));
}

void DefersUpdateChecksWhileRebuildPendingUntilResolved() {
    LicenseDispatchQueue q;
    bool cleared = false;
    q.NoteRefreshResult(/*applied=*/false, /*nowMs=*/1000, cleared);
    CHECK(q.rebuildPending);

    // Update checks queued while rebuildPending is true must stay deferred
    // (and must not mark HasPendingWork true, avoiding BMainLoop spin).
    q.RequestUpdateCheck(2868840);
    q.RequestUpdateCheck(2868840);
    CHECK(!q.HasPendingWork());
    CHECK(q.TakeBatch().Empty());

    // Even when a retry refresh is queued, TakeBatch drains only the retry poll
    // while keeping updateCheckApps parked until rebuildPending clears.
    CHECK(q.MaybeQueuePendingRetry(/*nowMs=*/3000, /*retryIntervalMs=*/2000, /*maxAttempts=*/3));
    const auto retryBatch = q.TakeBatch();
    CHECK(retryBatch.retryPoll);
    CHECK(!retryBatch.refresh);
    CHECK(retryBatch.updateCheckApps.empty());

    // Once Steam applies the license rebuild, HasPendingWork wakes up and
    // TakeBatch releases the deferred update checks.
    CHECK(q.NoteExternalUpdatesApplied());
    CHECK(!q.rebuildPending);
    CHECK(q.HasPendingWork());
    const auto releaseBatch = q.TakeBatch();
    CHECK(releaseBatch.updateCheckApps == (std::vector<AppId>{2868840}));
    CHECK(!q.HasPendingWork());

    // Same release path when NoteRefreshResult(applied=true) clears pending.
    q.NoteRefreshResult(/*applied=*/false, /*nowMs=*/5000, cleared);
    q.RequestUpdateCheck(3618390);
    CHECK(!q.HasPendingWork());
    q.NoteRefreshResult(/*applied=*/true, /*nowMs=*/6000, cleared);
    CHECK(cleared);
    CHECK(!q.rebuildPending);
    CHECK(q.HasPendingWork());
    const auto appliedBatch = q.TakeBatch();
    CHECK(appliedBatch.updateCheckApps == (std::vector<AppId>{3618390}));
}

void RetryBudgetExhaustionClearsRebuildPendingAndReleasesUpdateChecks() {
    LicenseDispatchQueue q;
    bool cleared = false;
    q.NoteRefreshResult(false, 1000, cleared);
    q.NoteRefreshResult(false, 3000, cleared);
    q.RequestUpdateCheck(2868840);

    // Budget not yet exhausted (2 < 3).
    CHECK(!q.NoteRetryBudgetExhausted(/*maxAttempts=*/3));
    CHECK(q.rebuildPending);

    // Third failure exhausts the budget; NoteRetryBudgetExhausted settles
    // rebuildPending so BuildDepotDependency is never deadlocked permanently
    // and queued update checks can run.
    q.NoteRefreshResult(false, 5000, cleared);
    CHECK(!q.MaybeQueuePendingRetry(9000, 2000, 3));
    CHECK(q.NoteRetryBudgetExhausted(/*maxAttempts=*/3));
    CHECK(!q.rebuildPending);
    CHECK_EQ(q.refreshRetryCount, 0u);
    CHECK(!q.NoteRetryBudgetExhausted(/*maxAttempts=*/3));

    CHECK(q.HasPendingWork());
    const auto batch = q.TakeBatch();
    CHECK(batch.updateCheckApps == (std::vector<AppId>{2868840}));
}

void PendingRetryPollsWithoutReMarkingLicense() {
    using ac::hooks::license::policy::ShouldMarkLicenseAsChanged;

    // A pure pending-retry polls ProcessPendingLicenseUpdates without calling
    // MarkLicenseAsChanged(0, true) again, which would re-dirty package 0 and
    // restart Steam's PICS round-trip.
    CHECK(!ShouldMarkLicenseAsChanged(/*didMutate=*/false, /*explicitRefresh=*/false, /*retryPoll=*/false));
    CHECK(!ShouldMarkLicenseAsChanged(/*didMutate=*/false, /*explicitRefresh=*/false, /*retryPoll=*/true));
    CHECK(ShouldMarkLicenseAsChanged(/*didMutate=*/true, /*explicitRefresh=*/false, /*retryPoll=*/false));
    CHECK(ShouldMarkLicenseAsChanged(/*didMutate=*/false, /*explicitRefresh=*/true, /*retryPoll=*/false));
    CHECK(ShouldMarkLicenseAsChanged(/*didMutate=*/true, /*explicitRefresh=*/false, /*retryPoll=*/true));
    CHECK(ShouldMarkLicenseAsChanged(/*didMutate=*/false, /*explicitRefresh=*/true, /*retryPoll=*/true));

    LicenseDispatchQueue q;
    bool cleared = false;
    q.NoteRefreshResult(/*applied=*/false, /*nowMs=*/1000, cleared);
    CHECK(q.MaybeQueuePendingRetry(/*nowMs=*/3000, /*retryIntervalMs=*/2000, /*maxAttempts=*/3));
    CHECK(q.HasPendingWork());
    CHECK(q.HasPendingLicenseState());
    CHECK(!q.MaybeQueuePendingRetry(/*nowMs=*/5000, /*retryIntervalMs=*/2000, /*maxAttempts=*/3));

    // Coalescing an explicit RequestRefresh() with a queued retryPoll upgrades
    // the batch to mark license 0 changed.
    q.RequestRefresh();
    const auto coalesced = q.TakeBatch();
    CHECK(coalesced.refresh);
    CHECK(coalesced.retryPoll);
    CHECK(ShouldMarkLicenseAsChanged(false, coalesced.refresh, coalesced.retryPoll));
}

void NoOpQueueRequestsPreserveRetryBudget() {
    LicenseDispatchQueue q;
    bool cleared = false;

    // Initial dirtying refresh defers (attempt 1/3), then poll retry fails (2/3).
    q.NoteRefreshResult(/*applied=*/false, /*nowMs=*/1000, cleared, /*resetRetryBudget=*/true);
    CHECK_EQ(q.refreshRetryCount, 1u);
    CHECK(q.MaybeQueuePendingRetry(3000, 2000, 3));
    (void)q.TakeBatch();
    q.NoteRefreshResult(/*applied=*/false, /*nowMs=*/3000, cleared, /*resetRetryBudget=*/false);
    CHECK_EQ(q.refreshRetryCount, 2u);

    // Repeated enqueue of already-pruned / already-present / pin-only requests
    // must NOT reset refreshRetryCount before BMainLoop knows whether Package 0
    // actually mutated.
    q.RequestRemoveApp(2399830);
    CHECK_EQ(q.refreshRetryCount, 2u);
    q.RequestApp(2399830);
    CHECK_EQ(q.refreshRetryCount, 2u);
    q.RequestHotReload();
    CHECK_EQ(q.refreshRetryCount, 2u);
    (void)q.TakeBatch();

    // Third poll exhausts the 3-attempt budget cleanly instead of looping 1/3.
    CHECK(q.MaybeQueuePendingRetry(5000, 2000, 3));
    (void)q.TakeBatch();
    q.NoteRefreshResult(/*applied=*/false, /*nowMs=*/5000, cleared, /*resetRetryBudget=*/false);
    CHECK_EQ(q.refreshRetryCount, 3u);
    CHECK(!q.MaybeQueuePendingRetry(7000, 2000, 3));
    CHECK(q.NoteRetryBudgetExhausted(3));
    CHECK(!q.rebuildPending);
    CHECK_EQ(q.refreshRetryCount, 0u);
}

void SeedExclusionKeepsOwnedFamilyAndUnmaskPendingOutOfPackage0() {
    using ac::hooks::license::policy::ShouldExcludeFromPackage0Seed;
    CHECK(!ShouldExcludeFromPackage0Seed(false, false, false));
    CHECK(ShouldExcludeFromPackage0Seed(true, false, false));
    CHECK(ShouldExcludeFromPackage0Seed(false, true, false));
    CHECK(ShouldExcludeFromPackage0Seed(false, false, true));
}

} // namespace

void LicenseDispatchTest() {
    OnlyDrainsOnMainThreadOutermostUnnested();
    CoalescesRequestsAndPreservesFirstSeenOrder();
    UpdateChecksAloneDoNotDeferUiRecheck();
    UiRecheckDefersWhileLicenseWorkPendingUpToTimeout();
    RemoveAppCancelsPendingAddAndDefersUiRecheck();
    UnappliedRefreshRetriesWithinBudgetAndRechecksOnlyWhenApplied();
    GuardsAppLicensesReloadForcingUntilPackage0Ready();
    HotReloadPruneIdsSkipsStillSeedableIds();
    DefersUpdateChecksWhileRebuildPendingUntilResolved();
    RetryBudgetExhaustionClearsRebuildPendingAndReleasesUpdateChecks();
    PendingRetryPollsWithoutReMarkingLicense();
    NoOpQueueRequestsPreserveRetryBudget();
    SeedExclusionKeepsOwnedFamilyAndUnmaskPendingOutOfPackage0();
}
