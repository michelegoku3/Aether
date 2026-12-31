#include "cases.h"

#include <algorithm>

#include "core/OwnershipDecision.h"
#include "scripting/LuaData.h"

namespace {

// Package 0 is the only reason Steam lists a .lua app, and the ownership answer
// is what Aether classifies. These cases pin the seam between the two.

// A freshly published app is unclassified: Steam never asked about it because
// it does not list it. The seed must carry it anyway, or it stays invisible
// forever (the 1.0.0 egg-and-chicken).
void SeedIncludesUnclassifiedLuaApp() {
    const char* path = "C:/fixtures/2369390.lua";
    ac::luadata::BeginFile(path);
    ac::luadata::RecordDepot(2369390, "");
    ac::luadata::RecordLibraryApp(2369390);
    ac::luadata::EndFile();
    CHECK(!ac::luadata::IsOwned(2369390));
    CHECK(!ac::luadata::IsSpoofed(2369390));
    const auto ids = ac::luadata::SeedPackage0Ids();
    CHECK(std::find(ids.begin(), ids.end(), 2369390u) != ids.end());
    // The Lua store is global to this test binary: unload the fixture so the
    // recorded depot cannot leak into another suite's assertions.
    ac::luadata::UnloadFile(path);
    ac::luadata::ClearPendingChanges();
}

// Pre-seeded, Steam's first answer arrives with existInPackageNums == 1: it
// must stay a spoof, not become "owned".
void PreSeededLuaAppStaysSpoofed() {
    ac::ownership::OwnershipFacts f{};
    f.steamResult = true;
    f.existInPackageNums = 1;
    f.releaseState = ac::steam::AppReleaseState::Released;
    f.hasDepot = true;
    f.spoofOwnerAccountId = 1234;
    const auto d = ac::ownership::DecideOwnership(f);
    CHECK(d.action == ac::ownership::OwnershipAction::Spoof);
    CHECK_EQ(d.ownerAccountId, 1234u);
}

// A genuinely owned app stays owned: its real license plus the package-0 row
// brings the count to 2.
void PreSeededOwnedAppIsMarkedOwned() {
    ac::ownership::OwnershipFacts f{};
    f.steamResult = true;
    f.existInPackageNums = 2;
    f.releaseState = ac::steam::AppReleaseState::Released;
    f.hasDepot = true;
    const auto d = ac::ownership::DecideOwnership(f);
    CHECK(d.action == ac::ownership::OwnershipAction::PassThrough);
    CHECK(d.steamOwned);
}

// A pre-seeded banner app must not lose its lender/stamp.
void PreSeededFamilyAppKeepsBanner() {
    ac::ownership::OwnershipFacts f{};
    f.steamResult = true;
    f.existInPackageNums = 2;
    f.releaseState = ac::steam::AppReleaseState::Released;
    f.hasDepot = true;
    f.familyLenderAccountId = 4242;
    f.spoofOwnerAccountId = 4242;
    const auto d = ac::ownership::DecideOwnership(f);
    CHECK(d.action == ac::ownership::OwnershipAction::Spoof);
    CHECK(d.familyBanner);
}

// The status snapshot reports how many managed apps are actually classified.
// Configured ids, spoofed ids, genuinely owned ids and family-shared ids are
// four different populations: a single counter would hide the case where an app
// is configured but Steam never asked about it (so it is not classified yet).
void MembershipCountsTrackClassification() {
    const std::size_t owned0 = ac::luadata::OwnedCount();
    const std::size_t spoofed0 = ac::luadata::SpoofedCount();
    const std::size_t family0 = ac::luadata::FamilySharedCount();
    const std::size_t roots0 = ac::luadata::LibraryAppCount();

    const char* path = "C:/fixtures/424242.lua";
    ac::luadata::BeginFile(path);
    ac::luadata::RecordDepot(424242, "");
    ac::luadata::RecordDepot(424243, "");
    ac::luadata::RecordDepot(424244, "");
    // 424242 is also the numeric root of the file: only roots are library
    // entries, so the depot-only ids must not raise the root count.
    ac::luadata::RecordLibraryApp(424242);
    ac::luadata::EndFile();

    // Merely being configured classifies nothing.
    CHECK_EQ(ac::luadata::OwnedCount(), owned0);
    CHECK_EQ(ac::luadata::SpoofedCount(), spoofed0);
    CHECK_EQ(ac::luadata::FamilySharedCount(), family0);
    CHECK_EQ(ac::luadata::LibraryAppCount(), roots0 + 1);

    ac::luadata::MarkOwned(424242);
    ac::luadata::MarkSpoofed(424243);
    ac::luadata::MarkFamilyShared(424244, 777, /*ownBanner=*/false);
    CHECK_EQ(ac::luadata::OwnedCount(), owned0 + 1);
    CHECK_EQ(ac::luadata::SpoofedCount(), spoofed0 + 1);
    CHECK_EQ(ac::luadata::FamilySharedCount(), family0 + 1);

    // The flags are mutually exclusive per app: reclassifying moves the app
    // between populations instead of inflating two counters.
    ac::luadata::MarkSpoofed(424242);
    CHECK_EQ(ac::luadata::OwnedCount(), owned0);
    CHECK_EQ(ac::luadata::SpoofedCount(), spoofed0 + 2);

    // The Lua store is global to this test binary: unload the fixture so the
    // recorded ids cannot leak into another suite's assertions.
    ac::luadata::UnloadFile(path);
    CHECK_EQ(ac::luadata::OwnedCount(), owned0);
    CHECK_EQ(ac::luadata::SpoofedCount(), spoofed0);
    CHECK_EQ(ac::luadata::FamilySharedCount(), family0);
    CHECK_EQ(ac::luadata::LibraryAppCount(), roots0);
    // Genuine Steam ownership and real Steam Family shares belong to the
    // account, not the .lua file, so they survive UnloadFile and RecordDepot
    // while active status counts only reflect configured depots.
    CHECK(ac::luadata::IsRealFamilyShare(424244));
    const char* ownedPath = "C:/fixtures/424245.lua";
    ac::luadata::BeginFile(ownedPath);
    ac::luadata::RecordDepot(424245, "");
    ac::luadata::EndFile();
    ac::luadata::MarkOwned(424245);
    CHECK_EQ(ac::luadata::OwnedCount(), owned0 + 1);
    ac::luadata::UnloadFile(ownedPath);
    CHECK_EQ(ac::luadata::OwnedCount(), owned0);
    CHECK(ac::luadata::IsOwned(424245));
    ac::luadata::BeginFile(ownedPath);
    ac::luadata::RecordDepot(424245, "");
    ac::luadata::EndFile();
    CHECK(ac::luadata::IsOwned(424245));
    CHECK(!ac::luadata::HasDepot(424245));
    CHECK_EQ(ac::luadata::OwnedCount(), owned0 + 1);
    ac::luadata::UnloadFile(ownedPath);
    // RecordDepot queues additions and UnloadFile queues removals: drain them so
    // a no-argument run does not hand a stale queue to the next suite.
    ac::luadata::ClearPendingChanges();
}

// Two different populations feed two different requests. Package 0 must carry
// every configured id (a depot id is what gives the app its content), but the
// PICS request must ask only for library roots: a depot id has no product info
// and would burn one of the one-shot per-app requests.
void LibraryRootsExcludeDepots() {
    const char* path = "C:/fixtures/515151.lua";
    ac::luadata::BeginFile(path);
    ac::luadata::RecordDepot(515151, "");
    ac::luadata::RecordLibraryApp(515151);
    ac::luadata::RecordDepot(515152, std::string(64, 'a'));
    ac::luadata::RecordDepot(515153, "");
    ac::luadata::EndFile();

    const auto roots = ac::luadata::LibraryAppIds();
    CHECK(std::find(roots.begin(), roots.end(), 515151u) != roots.end());
    CHECK(std::find(roots.begin(), roots.end(), 515152u) == roots.end());

    const auto seed = ac::luadata::SeedPackage0Ids();
    CHECK(std::find(seed.begin(), seed.end(), 515151u) != seed.end());
    CHECK(std::find(seed.begin(), seed.end(), 515152u) != seed.end());
    // Unkeyed addappid for an id that is not the numeric root: it must still be
    // seeded (the license carries it) and must not become a library root.
    CHECK(std::find(roots.begin(), roots.end(), 515153u) == roots.end());
    CHECK(std::find(seed.begin(), seed.end(), 515153u) != seed.end());

    ac::luadata::UnloadFile(path);
    ac::luadata::ClearPendingChanges();
}

} // namespace

void OwnershipDecisionTest() {
    using ac::ownership::DecideOwnership;
    using ac::ownership::OwnershipAction;
    using ac::ownership::OwnershipFacts;
    using ac::steam::AppReleaseState;

    auto facts = [](bool result, std::uint32_t exist, AppReleaseState release) {
        OwnershipFacts f;
        f.steamResult = result;
        f.existInPackageNums = exist;
        f.releaseState = release;
        f.hasDepot = true;
        f.spoofOwnerAccountId = 222;
        return f;
    };

    {
        // A released app in more than one package, not borrowed: Steam owns it.
        OwnershipFacts f = facts(true, 2, AppReleaseState::Released);
        const auto d = DecideOwnership(f);
        CHECK(d.action == OwnershipAction::PassThrough);
        CHECK(d.steamOwned);
        CHECK(!d.steamFamilyShared);
        CHECK_EQ(d.ownerAccountId, 0u);
    }
    {
        // A real family license: pass through, mark family, keep the lender.
        OwnershipFacts f = facts(true, 2, AppReleaseState::Released);
        f.borrowed = true;
        const auto d = DecideOwnership(f);
        CHECK(d.action == OwnershipAction::PassThrough);
        CHECK(!d.steamOwned);
        CHECK(d.steamFamilyShared);
    }
    {
        // The familyShared flag alone is enough, even if borrowed is clear.
        OwnershipFacts f = facts(true, 2, AppReleaseState::Released);
        f.familyShared = true;
        const auto d = DecideOwnership(f);
        CHECK(d.action == OwnershipAction::PassThrough);
        CHECK(d.steamFamilyShared);
        CHECK(!d.steamOwned);
    }
    {
        // Steam does not provide it: Aether spoofs and attributes it.
        OwnershipFacts f = facts(false, 0, AppReleaseState::Invalid);
        const auto d = DecideOwnership(f);
        CHECK(d.action == OwnershipAction::Spoof);
        CHECK_EQ(d.ownerAccountId, 222u);
        CHECK(!d.steamOwned);
        CHECK(!d.steamFamilyShared);
    }
    {
        // Present in one package only: not Steam-provided (conservative).
        OwnershipFacts f = facts(true, 1, AppReleaseState::Released);
        const auto d = DecideOwnership(f);
        CHECK(d.action == OwnershipAction::Spoof);
        CHECK_EQ(d.ownerAccountId, 222u);
    }
    {
        // Package 0 free license alone even when counted twice stays spoofed.
        OwnershipFacts f = facts(true, 2, AppReleaseState::Released);
        f.freePackage0Only = true;
        const auto d = DecideOwnership(f);
        CHECK(d.action == OwnershipAction::Spoof);
        CHECK_EQ(d.ownerAccountId, 222u);
    }
    {
        // Package 0 combined with a paid Valve license overwrites packageId=0,
        // clears freeLicense/borrowed/familyShared, and bumps exist>1. For an
        // unclassified app, never MarkOwned from this masked answer: request
        // package-0 unmask so Steam reveals the real license.
        OwnershipFacts f = facts(true, 3, AppReleaseState::Released);
        f.package0Masked = true;
        const auto d = DecideOwnership(f);
        CHECK(d.action == OwnershipAction::PassThrough);
        CHECK(!d.steamOwned);
        CHECK(!d.steamFamilyShared);
        CHECK(d.needsPackage0Unmask);
    }
    {
        // A non-zero package license with exist >= 1 (paid single sub after
        // Package 0 strip, or free license) proves ownership; Steam's
        // kPackageIdInvalid sentinel (0xFFFFFFFF with exist == 0) must never
        // match or spoofed .lua games disappear as "owned".
        CHECK(!ac::ownership::IsDirectNonZeroPackageLicense(true, 0, AppReleaseState::Released, 0xFFFFFFFFu, false,
                                                            false));
        CHECK(!ac::ownership::IsDirectNonZeroPackageLicense(true, 1, AppReleaseState::Released, 0xFFFFFFFFu, false,
                                                            false));
        CHECK(!ac::ownership::IsDirectNonZeroPackageLicense(true, 1, AppReleaseState::Released, 0u, false, false));
        CHECK(!ac::ownership::IsDirectNonZeroPackageLicense(true, 0, AppReleaseState::Released, 161242u, false, false));
        CHECK(ac::ownership::IsDirectNonZeroPackageLicense(true, 1, AppReleaseState::Released, 161242u, false, false));
        CHECK(!ac::ownership::IsDirectNonZeroPackageLicense(true, 1, AppReleaseState::Released, 161242u, false, true));

        OwnershipFacts f = facts(true, 1, AppReleaseState::Released);
        f.directSteamLicense =
            ac::ownership::IsDirectNonZeroPackageLicense(true, 1, AppReleaseState::Released, 161242u, false, false);
        const auto d = DecideOwnership(f);
        CHECK(d.action == OwnershipAction::PassThrough);
        CHECK(d.steamOwned);
        CHECK(!d.steamFamilyShared);

        // Premature spoof (before Steam finished building license state) is
        // reclaimed once Steam answers with a direct valid package.
        f.spoofed = true;
        const auto reclaimed = DecideOwnership(f);
        CHECK(reclaimed.action == OwnershipAction::PassThrough);
        CHECK(reclaimed.steamOwned);
    }
    {
        // Premature spoof + package0Masked (exist > 1, pkg == 0, free == false)
        // unmasks package 0 so Steam reveals the real license instead of
        // keeping the owned game locked in Spoof.
        OwnershipFacts f = facts(true, 2, AppReleaseState::Released);
        f.spoofed = true;
        f.package0Masked = true;
        const auto d = DecideOwnership(f);
        CHECK(d.action == OwnershipAction::PassThrough);
        CHECK(d.needsPackage0Unmask);
    }
    {
        // Sticky Valve family license stays PassThrough+family even when package 0
        // temporarily masks flags with package0Masked.
        OwnershipFacts f = facts(true, 2, AppReleaseState::Released);
        f.valveFamilyLicense = true;
        f.familyLenderAccountId = 333;
        f.package0Masked = true;
        const auto d = DecideOwnership(f);
        CHECK(d.action == OwnershipAction::PassThrough);
        CHECK(d.steamFamilyShared);
        CHECK(!d.steamOwned);
    }
    {
        // Not released yet: not Steam-provided.
        OwnershipFacts f = facts(true, 2, AppReleaseState::Uninstalled);
        const auto d = DecideOwnership(f);
        CHECK(d.action == OwnershipAction::Spoof);
    }
    {
        // No Aether depot: never touch Steam's answer.
        OwnershipFacts f = facts(true, 2, AppReleaseState::Released);
        f.hasDepot = false;
        const auto d = DecideOwnership(f);
        CHECK(d.action == OwnershipAction::PassThrough);
        CHECK(!d.steamOwned);
        CHECK(!d.steamFamilyShared);
    }
    {
        // Spoofing before the live account is known is allowed; the caller
        // leaves steamId32 alone when the owner is 0.
        OwnershipFacts f = facts(false, 0, AppReleaseState::Invalid);
        f.spoofOwnerAccountId = 0;
        const auto d = DecideOwnership(f);
        CHECK(d.action == OwnershipAction::Spoof);
        CHECK_EQ(d.ownerAccountId, 0u);
    }
    {
        // Sticky spoof: package 0 now makes Steam report owned, but Aether
        // already classified this app as not provided. Keep spoofing.
        OwnershipFacts f = facts(true, 2, AppReleaseState::Released);
        f.spoofed = true;
        const auto d = DecideOwnership(f);
        CHECK(d.action == OwnershipAction::Spoof);
        CHECK_EQ(d.ownerAccountId, 222u);
        CHECK(!d.steamOwned);
        CHECK(!d.steamFamilyShared);
        CHECK(!d.familyBanner);
    }
    {
        // Even if Aether speculatively spoofed an app at boot before Steam
        // synced family licenses, a real Steam borrowed/familyShared response
        // must reclaim it as a Steam family share instead of keeping spoofed.
        OwnershipFacts f = facts(true, 2, AppReleaseState::Released);
        f.spoofed = true;
        f.familyShared = true;
        const auto d = DecideOwnership(f);
        CHECK(d.action == OwnershipAction::PassThrough);
        CHECK(d.steamFamilyShared);
        CHECK(!d.steamOwned);
    }
    {
        // Sticky banner app: package 0 keeps it owned and the banner must name
        // the stamp account.
        OwnershipFacts f = facts(true, 2, AppReleaseState::Released);
        f.familyLenderAccountId = 333;
        f.spoofOwnerAccountId = 333; // caller resolves the lender for the banner
        const auto d = DecideOwnership(f);
        CHECK(d.action == OwnershipAction::Spoof);
        CHECK_EQ(d.ownerAccountId, 333u);
        CHECK(!d.steamOwned);
        CHECK(!d.steamFamilyShared);
        CHECK(d.familyBanner);
    }
    {
        // A real Steam Family licence: Valve grants it, so the answer is Steam's
        // own even with a sticky lender and an owner for the banner.
        OwnershipFacts f = facts(true, 2, AppReleaseState::Released);
        f.familyLenderAccountId = 333;
        f.spoofOwnerAccountId = 333;
        f.valveFamilyLicense = true;
        const auto d = DecideOwnership(f);
        CHECK(d.action == OwnershipAction::PassThrough);
        CHECK(d.steamFamilyShared);
        CHECK(!d.steamOwned);
        CHECK(!d.familyBanner);
    }
    {
        // The licence alone is enough, before Steam's own answer says borrowed.
        OwnershipFacts f = facts(false, 0, AppReleaseState::Invalid);
        f.valveFamilyLicense = true;
        const auto d = DecideOwnership(f);
        CHECK(d.action == OwnershipAction::PassThrough);
        CHECK(d.steamFamilyShared);
        CHECK(!d.steamOwned);
    }
    {
        // A sticky classification without Aether data is inert.
        OwnershipFacts f = facts(true, 2, AppReleaseState::Released);
        f.hasDepot = false;
        f.spoofed = true;
        f.familyLenderAccountId = 333;
        const auto d = DecideOwnership(f);
        CHECK(d.action == OwnershipAction::PassThrough);
    }
    {
        // Package 0 can make a subsequent CheckAppOwnership call report the
        // active account as steamId32 with borrowed=0, familyShared=0. The
        // sticky real lender must survive and never be overwritten by self.
        constexpr std::uint32_t kActiveUser = 5550001;
        constexpr std::uint32_t kRealLender = 191847743;
        CHECK_EQ(ac::ownership::ResolveObservedFamilyLender(true, kRealLender, 0u, kActiveUser), kRealLender);
        CHECK_EQ(ac::ownership::ResolveObservedFamilyLender(false, kActiveUser, kRealLender, kActiveUser), kRealLender);
        CHECK_EQ(ac::ownership::ResolveObservedFamilyLender(true, kActiveUser, kRealLender, kActiveUser), kRealLender);
        CHECK_EQ(ac::ownership::ResolveObservedFamilyLender(false, 999999u, kRealLender, kActiveUser), kRealLender);
        CHECK_EQ(ac::ownership::ResolveObservedFamilyLender(false, 0u, kActiveUser, kActiveUser), 0u);
    }
    {
        // A non-zero free license or direct multi-package non-shared license on
        // the active user's account proves direct ownership (e.g. Desktop Mate
        // pkg=1169138 free=1); FamilyLenders must never reclassify it as shared.
        CHECK(ac::ownership::IsDirectlyLicensedByActiveAccount(true, 1, AppReleaseState::Released, 1169138u, false,
                                                               false, true));
        CHECK(ac::ownership::IsDirectlyLicensedByActiveAccount(true, 2, AppReleaseState::Released, 137730u, false,
                                                               false, false));
        CHECK(!ac::ownership::IsDirectlyLicensedByActiveAccount(true, 1, AppReleaseState::Released, 0u, false, false,
                                                                true));
        CHECK(!ac::ownership::IsDirectlyLicensedByActiveAccount(true, 4, AppReleaseState::Released, 1023134u, false,
                                                                true, false));
        CHECK(!ac::ownership::IsDirectlyLicensedByActiveAccount(true, 2, AppReleaseState::Released, 1023134u, true,
                                                                false, false));
        CHECK(!ac::ownership::IsDirectlyLicensedByActiveAccount(true, 1, AppReleaseState::Released, 1023134u, false,
                                                                false, false));
    }
    {
        // Post-removal retirement probe: keeps Steam-owned, Steam-family,
        // package0Masked, and guard-rejected apps; permits retiring genuinely
        // unowned or freePackage0Only .lua roots.
        using ac::ownership::ClassifyRetireProbe;
        using ac::ownership::RetireProbeOutcome;
        CHECK(ClassifyRetireProbe(/*guardPassed=*/false, false, 0, AppReleaseState::Invalid, 0, false, false, false) ==
              RetireProbeOutcome::KeepGuardRejected);
        CHECK(ClassifyRetireProbe(true, true, 0, AppReleaseState::Released, 0xFFFFFFFFu, false, false, false) ==
              RetireProbeOutcome::AllowRetire);
        CHECK(ClassifyRetireProbe(true, true, 1, AppReleaseState::Released, 0u, false, false, true) ==
              RetireProbeOutcome::AllowRetire);
        CHECK(ClassifyRetireProbe(true, true, 1, AppReleaseState::Released, 161242u, false, false, false) ==
              RetireProbeOutcome::KeepDirectOwned);
        CHECK(ClassifyRetireProbe(true, true, 1, AppReleaseState::Released, 1169138u, false, false, true) ==
              RetireProbeOutcome::KeepDirectOwned);
        CHECK(ClassifyRetireProbe(true, true, 2, AppReleaseState::Released, 0u, false, false, false) ==
              RetireProbeOutcome::KeepPackage0Masked);
        CHECK(ClassifyRetireProbe(true, true, 1, AppReleaseState::Released, 1023134u, true, false, false) ==
              RetireProbeOutcome::KeepSteamFamily);
        CHECK(ClassifyRetireProbe(true, true, 2, AppReleaseState::Released, 1023134u, false, true, false) ==
              RetireProbeOutcome::KeepSteamFamily);
    }

    {
        // Non-root DLCs reporting package0Masked (pkg=0, free=0, exist>1) must
        // stay Spoof rather than triggering package-0 unmask pruning: stripping
        // unowned DLCs causes a prune storm followed by an on-demand re-add
        // storm once Steam answers exist=0. Real non-zero or family DLC
        // licenses still pass through.
        OwnershipFacts dlc = facts(true, 3, AppReleaseState::Released);
        dlc.package0Masked = true;
        dlc.isLibraryRoot = false;
        const auto d = DecideOwnership(dlc);
        CHECK(d.action == OwnershipAction::Spoof);
        CHECK(!d.needsPackage0Unmask);

        dlc.spoofed = true;
        const auto dSpoofed = DecideOwnership(dlc);
        CHECK(dSpoofed.action == OwnershipAction::Spoof);
        CHECK(!dSpoofed.needsPackage0Unmask);

        OwnershipFacts ownedDlc = facts(true, 1, AppReleaseState::Released);
        ownedDlc.isLibraryRoot = false;
        ownedDlc.directSteamLicense = true;
        const auto dOwned = DecideOwnership(ownedDlc);
        CHECK(dOwned.action == OwnershipAction::PassThrough);
        CHECK(dOwned.steamOwned);

        OwnershipFacts familyDlc = facts(true, 2, AppReleaseState::Released);
        familyDlc.isLibraryRoot = false;
        familyDlc.familyShared = true;
        const auto dFamily = DecideOwnership(familyDlc);
        CHECK(dFamily.action == OwnershipAction::PassThrough);
        CHECK(dFamily.steamFamilyShared);
    }
    {
        // Once a library root has already been unmasked, rebuilt, and confirmed
        // unowned (`unmaskProbed == true`), a subsequent `package0Masked`
        // response after re-adding it to Package 0 must stay Spoof instead of
        // ping-ponging. Explicit direct or family Steam licenses still reclaim.
        OwnershipFacts f = facts(true, 2, AppReleaseState::Released);
        f.isLibraryRoot = true;
        f.spoofed = true;
        f.package0Masked = true;
        f.unmaskProbed = true;
        const auto d = DecideOwnership(f);
        CHECK(d.action == OwnershipAction::Spoof);
        CHECK(!d.needsPackage0Unmask);

        OwnershipFacts direct = facts(true, 1, AppReleaseState::Released);
        direct.isLibraryRoot = true;
        direct.spoofed = true;
        direct.unmaskProbed = true;
        direct.directSteamLicense = true;
        const auto dDirect = DecideOwnership(direct);
        CHECK(dDirect.action == OwnershipAction::PassThrough);
        CHECK(dDirect.steamOwned);

        OwnershipFacts family = facts(true, 2, AppReleaseState::Released);
        family.isLibraryRoot = true;
        family.spoofed = true;
        family.unmaskProbed = true;
        family.familyShared = true;
        const auto dFamily = DecideOwnership(family);
        CHECK(dFamily.action == OwnershipAction::PassThrough);
        CHECK(dFamily.steamFamilyShared);
    }
    {
        // LuaData distinguishes library roots from DLC depots and tracks the
        // one-shot unmask lifecycle: MarkUnmaskPending clears premature spoof
        // so Package 0 pruning can proceed, MarkSpoofed marks unmaskProbed, and
        // UnloadFile resets both.
        const char* path = "C:/fixtures/2399830_unmask.lua";
        ac::luadata::BeginFile(path);
        ac::luadata::RecordDepot(2399830, "");
        ac::luadata::RecordDepot(2399831, "");
        ac::luadata::RecordLibraryApp(2399830);
        ac::luadata::EndFile();

        CHECK(ac::luadata::IsLibraryApp(2399830));
        CHECK(!ac::luadata::IsLibraryApp(2399831));

        ac::luadata::MarkSpoofed(2399830);
        CHECK(ac::luadata::IsSpoofed(2399830));
        CHECK(!ac::luadata::IsUnmaskPending(2399830));
        CHECK(!ac::luadata::IsUnmaskProbed(2399830));

        CHECK(ac::luadata::MarkUnmaskPending(2399830));
        CHECK(!ac::luadata::MarkUnmaskPending(2399830));
        CHECK(!ac::luadata::IsSpoofed(2399830));
        CHECK(ac::luadata::IsUnmaskPending(2399830));
        CHECK(!ac::luadata::IsUnmaskProbed(2399830));

        // Confirmed unowned after rebuild -> re-spoof records unmaskProbed.
        ac::luadata::MarkSpoofed(2399830);
        CHECK(ac::luadata::IsSpoofed(2399830));
        CHECK(!ac::luadata::IsUnmaskPending(2399830));
        CHECK(ac::luadata::IsUnmaskProbed(2399830));

        ac::luadata::UnloadFile(path);
        ac::luadata::ClearPendingChanges();
        CHECK(!ac::luadata::IsLibraryApp(2399830));
        CHECK(!ac::luadata::IsUnmaskPending(2399830));
        CHECK(!ac::luadata::IsUnmaskProbed(2399830));
    }
    {
        // A real non-zero Valve package with exist == 1 and familyShared/borrowed
        // proves a genuine Steam Family license even before Package 0 is rebuilt
        // into appToLicenses. Package 0 (pkg == 0) and kPackageIdInvalid must NOT
        // qualify so synthetic cosmetic banners and unowned apps stay spoofed.
        CHECK(ac::ownership::IsDirectNonZeroFamilyLicense(true, 1, AppReleaseState::Released, 511844, false, true));
        CHECK(ac::ownership::IsDirectNonZeroFamilyLicense(true, 1, AppReleaseState::Released, 511844, true, false));
        CHECK(!ac::ownership::IsDirectNonZeroFamilyLicense(true, 1, AppReleaseState::Released, 0, false, true));
        CHECK(!ac::ownership::IsDirectNonZeroFamilyLicense(true, 1, AppReleaseState::Released,
                                                           ac::steam::kPackageIdInvalid, false, true));
        CHECK(!ac::ownership::IsDirectNonZeroFamilyLicense(true, 0, AppReleaseState::Released, 511844, false, true));
        CHECK(!ac::ownership::IsDirectNonZeroFamilyLicense(true, 1, AppReleaseState::Released, 511844, false, false));

        CHECK(ac::ownership::IsSteamReportedFamily(true, 1, AppReleaseState::Released, 511844, false, true));
        CHECK(ac::ownership::IsSteamReportedFamily(true, 2, AppReleaseState::Released, 0, false, true));
        CHECK(!ac::ownership::IsSteamReportedFamily(true, 1, AppReleaseState::Released, 0, false, true));

        // First call with exist == 1 and a real Valve family sub -> PassThrough + steamFamilyShared.
        OwnershipFacts f = facts(true, 1, AppReleaseState::Released);
        f.familyShared = true;
        f.directSteamFamilyLicense = true;
        CHECK(IsSteamProvided(f));
        const auto d = DecideOwnership(f);
        CHECK(d.action == OwnershipAction::PassThrough);
        CHECK(d.steamFamilyShared);
        CHECK(!d.steamOwned);
        CHECK(!d.needsPackage0Unmask);

        // Prematurely spoofed root reclaimed by a direct non-zero family license (exist == 1).
        OwnershipFacts reclaim = f;
        reclaim.spoofed = true;
        const auto dReclaim = DecideOwnership(reclaim);
        CHECK(dReclaim.action == OwnershipAction::PassThrough);
        CHECK(dReclaim.steamFamilyShared);
        CHECK(!dReclaim.steamOwned);

        // Synthetic Package 0 with exist == 1 and familyShared == true stays Spoof.
        OwnershipFacts synth = facts(true, 1, AppReleaseState::Released);
        synth.familyShared = true;
        synth.directSteamFamilyLicense = false;
        const auto dSynth = DecideOwnership(synth);
        CHECK(dSynth.action == OwnershipAction::Spoof);
    }

    SeedIncludesUnclassifiedLuaApp();
    PreSeededLuaAppStaysSpoofed();
    PreSeededOwnedAppIsMarkedOwned();
    PreSeededFamilyAppKeepsBanner();
    MembershipCountsTrackClassification();
    LibraryRootsExcludeDepots();
}
