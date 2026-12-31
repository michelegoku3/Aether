#pragma once

#include <cstdint>

#include "core/SteamTypes.h"

// ---------------------------------------------------------------------------
// Pure ownership decision table for CheckAppOwnership.
//
// Steam's own answer is the source of truth only until Aether has classified
// the app. Package 0 is filled after that first answer, so later calls can see
// a synthetic "owned" result that Aether itself created. The sticky state in
// `spoofed` and `familyLenderAccountId` tells the table to ignore that
// synthetic result and keep the classification:
//   * a released app present in more than one package is Steam-provided;
//   * among those, borrowed/familyShared marks a real Steam Family license;
//   * everything else is Aether's to spoof from the .lua data.
//
// The app-details page reads the owner from `AppOwnership.steamId32`. A spoofed
// app must carry the signed-in account (or the opt-in banner account) there or
// Steam renders the generic "From your Steam Family library" banner. A banner
// app is attributed to the stamp account so its banner survives the synthetic
// license; a real Steam Family licence is never spoofed at all.
// ---------------------------------------------------------------------------
namespace ac::ownership {

struct OwnershipFacts {
    bool steamResult = false;
    std::uint32_t existInPackageNums = 0;
    steam::AppReleaseState releaseState = steam::AppReleaseState::Invalid;
    bool borrowed = false;
    bool familyShared = false;
    // The app is configured by a .lua (Aether has data for it).
    bool hasDepot = false;
    // Account Aether puts in AppOwnership.steamId32 when it spoofs; 0 when the
    // live account is not known yet.
    std::uint32_t spoofOwnerAccountId = 0;
    // Sticky Aether classification: Steam did not provide the app and Aether
    // already answered as owned. Package 0 now makes Steam report owned too.
    bool spoofed = false;
    // Sticky family lender, non-zero once a family answer was observed. It names
    // the banner account for an app Aether provides, and the real lender for a
    // Valve licence (see valveFamilyLicense).
    std::uint32_t familyLenderAccountId = 0;
    // The family answer is a licence Valve granted to another account. Nothing
    // in package 0 or in the answer may contradict it.
    bool valveFamilyLicense = false;
    // True when Steam's answer came from package 0 (packageId == 0 and
    // freeLicense): package 0 is where Aether seeds unowned apps and can count
    // >1 during license cache rebuilds without representing a real Steam buy.
    bool freePackage0Only = false;
    // True when Steam returned packageId == 0 with freeLicense == false
    // (package 0 sits in appToLicenses alongside another non-free Valve
    // package and overwrote familyShared/borrowed/steamId32 with self).
    bool package0Masked = false;
    // True when Steam returned a released, non-shared, non-zero real package
    // license (`existInPackageNums >= 1` and `packageId` neither `0` nor
    // `kPackageIdInvalid`). Proves genuine ownership even when Package 0 was
    // stripped or not yet rebuilt into `appToLicenses`.
    bool directSteamLicense = false;
    // True when Steam returned a released, shared/borrowed, non-zero real
    // package license (`existInPackageNums >= 1` and `packageId` neither `0`
    // nor `kPackageIdInvalid`). Proves a genuine Valve Steam Family license
    // even when Package 0 has not been rebuilt into `appToLicenses` yet.
    bool directSteamFamilyLicense = false;
    // True when the app is a numeric .lua library root rather than a companion
    // DLC/depot id. Only library roots undergo speculative Package-0 unmasking.
    bool isLibraryRoot = true;
    // True when a library root already completed one Package-0 unmask probe and
    // turned out unowned. Prevents repeating speculative unmasking in a loop.
    bool unmaskProbed = false;
};

enum class OwnershipAction {
    PassThrough, // leave Steam's answer untouched
    Spoof,       // answer as owned by spoofOwnerAccountId
};

struct OwnershipDecision {
    OwnershipAction action = OwnershipAction::PassThrough;
    bool steamOwned = false;          // pass-through: mark genuinely owned
    bool steamFamilyShared = false;   // pass-through: mark real family license
    bool familyBanner = false;        // spoof: keep the family bit for the banner
    bool needsPackage0Unmask = false; // pass-through: strip root from package 0 to reveal real license
    std::uint32_t ownerAccountId = 0; // spoof: value for steamId32
};

// True when `packageId` identifies an actual Steam sub rather than Package 0 or
// CheckAppOwnership's no-license sentinel (`kPackageIdInvalid`).
inline bool IsRealNonZeroPackageId(std::uint32_t packageId) noexcept {
    return packageId != 0 && packageId != steam::kPackageIdInvalid;
}

// Steam already provides the game: a released app either directly licensed by a
// valid non-zero Steam package on the active account, or present in more than
// one non-Package-0 package. The hook uses this before reading the live
// account, which costs a registry lookup.
inline bool IsSteamProvided(const OwnershipFacts& facts) {
    if (!facts.hasDepot || !facts.steamResult || facts.freePackage0Only || facts.package0Masked ||
        facts.releaseState != steam::AppReleaseState::Released) {
        return false;
    }
    return facts.directSteamLicense || facts.directSteamFamilyLicense || facts.existInPackageNums > 1;
}

// True when Steam's raw answer proves a direct non-shared license on the active
// account via at least one matched package (`existInPackageNums >= 1`) with a
// valid non-zero package id. Excluding `existInPackageNums == 0` and
// `kPackageIdInvalid` prevents unowned `.lua` apps from appearing owned while
// `appToLicenses` has not indexed Package 0 yet.
inline bool IsDirectNonZeroPackageLicense(bool steamResult, std::uint32_t existInPackageNums,
                                          steam::AppReleaseState releaseState, std::uint32_t packageId, bool borrowed,
                                          bool familyShared) noexcept {
    return steamResult && existInPackageNums >= 1 && releaseState == steam::AppReleaseState::Released &&
           IsRealNonZeroPackageId(packageId) && !borrowed && !familyShared;
}

// True when Steam's raw answer proves a real Valve Steam Family / borrowed
// license via at least one matched package (`existInPackageNums >= 1`) with a
// valid non-zero package id. Excluding `packageId == 0` prevents synthetic
// Package 0 banner entries from being treated as real Valve family licenses.
inline bool IsDirectNonZeroFamilyLicense(bool steamResult, std::uint32_t existInPackageNums,
                                         steam::AppReleaseState releaseState, std::uint32_t packageId, bool borrowed,
                                         bool familyShared) noexcept {
    return steamResult && existInPackageNums >= 1 && releaseState == steam::AppReleaseState::Released &&
           IsRealNonZeroPackageId(packageId) && (borrowed || familyShared);
}

// True when Steam's raw CheckAppOwnership response reports a real Valve Steam
// Family license, either directly via a non-zero package id (`exist >= 1`) or
// across multiple packages (`exist > 1`).
inline bool IsSteamReportedFamily(bool steamResult, std::uint32_t existInPackageNums,
                                  steam::AppReleaseState releaseState, std::uint32_t packageId, bool borrowed,
                                  bool familyShared) noexcept {
    if (!steamResult || releaseState != steam::AppReleaseState::Released || (!borrowed && !familyShared)) {
        return false;
    }
    return existInPackageNums > 1 || (existInPackageNums >= 1 && IsRealNonZeroPackageId(packageId));
}

inline OwnershipDecision DecideOwnership(const OwnershipFacts& facts) {
    // No Aether data: nothing to spoof and nothing to mark.
    if (!facts.hasDepot)
        return {};

    // A real Steam Family licence belongs to Valve. Answering owned here is what
    // makes the library offer PLAY for a session the CM stops minutes later, so
    // the decision is Steam's own answer, marked as the family share it is.
    // Even if Aether speculatively spoofed the app at boot before Steam loaded
    // CM family state, a fresh unmasked borrowed/familyShared answer wins.
    const bool steamReportedFamily =
        facts.hasDepot && facts.steamResult && facts.releaseState == steam::AppReleaseState::Released &&
        (facts.borrowed || facts.familyShared) && (facts.directSteamFamilyLicense || facts.existInPackageNums > 1);
    if (facts.valveFamilyLicense || (facts.familyLenderAccountId == 0 && steamReportedFamily)) {
        OwnershipDecision decision;
        decision.action = OwnershipAction::PassThrough;
        decision.steamFamilyShared = true;
        return decision;
    }

    // Reclaim a premature spoof classification only when Steam explicitly proves
    // a real non-Package-0 license (a valid direct package id or a non-free
    // Valve license masked by Package 0). An unowned Package-0 app reports
    // packageId == 0 with freeLicense == true (`freePackage0Only`) or
    // `exist == 0` with `kPackageIdInvalid`, and ambiguous multi-package counts
    // without `directSteamLicense`/`package0Masked` preserve sticky spoofing.
    // Speculative Package-0 unmasking applies only to library roots that have
    // not already completed an unmask probe.
    const bool maskedRealLicense = facts.isLibraryRoot && !facts.unmaskProbed && facts.package0Masked &&
                                   facts.steamResult && facts.existInPackageNums > 1 &&
                                   facts.releaseState == steam::AppReleaseState::Released;
    if (facts.spoofed && facts.familyLenderAccountId == 0) {
        if (maskedRealLicense) {
            OwnershipDecision decision;
            decision.action = OwnershipAction::PassThrough;
            decision.needsPackage0Unmask = true;
            return decision;
        }
        if (facts.directSteamLicense && facts.steamResult && !facts.freePackage0Only && !facts.package0Masked &&
            facts.releaseState == steam::AppReleaseState::Released) {
            OwnershipDecision decision;
            decision.action = OwnershipAction::PassThrough;
            decision.steamFamilyShared = facts.borrowed || facts.familyShared;
            decision.steamOwned = !decision.steamFamilyShared;
            return decision;
        }
    }

    // Sticky classification wins over Steam's current answer. Once package 0
    // carries the app, Steam reports it as owned; re-classifying it as a real
    // Steam license would lose the spoof or the family banner.
    if (facts.spoofed || facts.familyLenderAccountId != 0) {
        OwnershipDecision decision;
        decision.action = OwnershipAction::Spoof;
        decision.ownerAccountId = facts.spoofOwnerAccountId;
        // A banner app stays a family app in the UI even though package 0
        // makes the license answer owned; that bit is what renders the banner.
        decision.familyBanner = facts.familyLenderAccountId != 0;
        return decision;
    }

    // Package 0 overwrites packageId=0, familyShared=0, borrowed=0, and
    // steamId32=self even when a real Valve license exists in appToLicenses.
    // Unmask by stripping the root id from package 0 before classifying owned.
    if (maskedRealLicense) {
        OwnershipDecision decision;
        decision.action = OwnershipAction::PassThrough;
        decision.needsPackage0Unmask = true;
        return decision;
    }

    if (IsSteamProvided(facts)) {
        OwnershipDecision decision;
        decision.action = OwnershipAction::PassThrough;
        decision.steamFamilyShared = facts.borrowed || facts.familyShared;
        decision.steamOwned = !decision.steamFamilyShared;
        return decision;
    }

    OwnershipDecision decision;
    decision.action = OwnershipAction::Spoof;
    decision.ownerAccountId = facts.spoofOwnerAccountId;
    return decision;
}

// Resolves the family lender when PassThrough handles a real family share.
// Only accepts reportedSteamId32 when Steam itself flagged the response as
// borrowed/familyShared and it is not the active account (Package 0 entries
// carry activeAccountId with borrowed=0 and familyShared=0).
inline std::uint32_t ResolveObservedFamilyLender(bool steamReportedFamily, std::uint32_t reportedSteamId32,
                                                 std::uint32_t existingLender, std::uint32_t activeAccountId) {
    if (steamReportedFamily && reportedSteamId32 != 0 && reportedSteamId32 != activeAccountId)
        return reportedSteamId32;
    if (existingLender != 0 && existingLender != activeAccountId)
        return existingLender;
    return 0;
}

// True when Steam already proves a direct non-shared license on the active
// user's account via a non-zero real package id (paid or free, e.g. free base
// app + DLC lua). FamilyLenders must not reclassify these as RealShare.
inline bool IsDirectlyLicensedByActiveAccount(bool steamResult, std::uint32_t existInPackageNums,
                                              steam::AppReleaseState releaseState, std::uint32_t packageId,
                                              bool borrowed, bool familyShared, bool freeLicense) {
    return steamResult && existInPackageNums >= 1 && releaseState == steam::AppReleaseState::Released &&
           IsRealNonZeroPackageId(packageId) && !borrowed && !familyShared && (existInPackageNums > 1 || freeLicense);
}

enum class RetireProbeOutcome {
    AllowRetire,        // Steam reports unowned or freePackage0Only
    KeepGuardRejected,  // AppOwnership layout guard failed (fail safe)
    KeepSteamFamily,    // Raw Steam flags report borrowed or familyShared
    KeepPackage0Masked, // Still masked by Package 0 alongside a non-free license
    KeepDirectOwned,    // Valid non-zero Steam package license (`exist >= 1`)
};

// Classifies a raw `o_CheckAppOwnership` probe run on `BMainLoop` after
// package-0 hot-reload pruning before retiring a removed `.lua` root card.
inline RetireProbeOutcome ClassifyRetireProbe(bool guardPassed, bool steamResult, std::uint32_t existInPackageNums,
                                              steam::AppReleaseState releaseState, std::uint32_t packageId,
                                              bool borrowed, bool familyShared, bool freeLicense) noexcept {
    if (!guardPassed)
        return RetireProbeOutcome::KeepGuardRejected;
    if (!steamResult || releaseState != steam::AppReleaseState::Released || existInPackageNums == 0)
        return RetireProbeOutcome::AllowRetire;
    if (borrowed || familyShared)
        return RetireProbeOutcome::KeepSteamFamily;
    if (packageId == 0 && !freeLicense && existInPackageNums > 1)
        return RetireProbeOutcome::KeepPackage0Masked;
    if (IsDirectNonZeroPackageLicense(steamResult, existInPackageNums, releaseState, packageId, borrowed, familyShared))
        return RetireProbeOutcome::KeepDirectOwned;
    return RetireProbeOutcome::AllowRetire;
}

} // namespace ac::ownership
