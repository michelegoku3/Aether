#include "cases.h"

#include <cstdint>

#include "hooks/steamclient/DepotPlanPolicy.h"

namespace {

// Steam rebuilds an app's depot plan from its AppInfo. While the client swaps
// that AppInfo in after a PICS refresh it answers with zero depots for a moment,
// and its caller stores whatever comes back. An empty plan is an app that
// "installs" instantly because there is nothing to download, and that is then
// stamped Fully Installed with no size on disk.
//
// These cases pin when Aether refuses that answer. The shared/dependency vector
// is not an input on purpose: its rows belong to other apps, so a row there
// cannot make an empty own list look planned.

using ac::hooks::steamclient::policy::DecidePlan;
using ac::hooks::steamclient::policy::DecideRefill;
using ac::hooks::steamclient::policy::ExtractAllUserAppConfigsFromLocalConfig;
using ac::hooks::steamclient::policy::GrowCoversRows;
using ac::hooks::steamclient::policy::GrowSlotsFor;
using ac::hooks::steamclient::policy::ParseSize;
using ac::hooks::steamclient::policy::PlanAnswer;
using ac::hooks::steamclient::policy::PlanVerdict;
using ac::hooks::steamclient::policy::PromotePinnedTarget;
using ac::hooks::steamclient::policy::PublicTargetFor;
using ac::hooks::steamclient::policy::RecordedDepot;
using ac::hooks::steamclient::policy::RefillSource;
using ac::hooks::steamclient::policy::RowSize;
using ac::hooks::steamclient::policy::SelectRecordedRows;
using ac::hooks::steamclient::policy::ShouldDeferPlanForLicenseRebuild;

void RefusesAnEmptyPlanForAManagedApp() {
    CHECK(DecidePlan(PlanAnswer{.ownRows = 0, .managed = true, .steamOk = true}) == PlanVerdict::Refuse);
}

void KeepsAPlanWithRows() {
    CHECK(DecidePlan(PlanAnswer{.ownRows = 1, .managed = true, .steamOk = true}) == PlanVerdict::Keep);
}

void KeepsAnEmptyPlanForAnUnmanagedApp() {
    // No `.lua` names this app, so an empty plan is Steam's own answer for it.
    // Refusing would leave a config the user cannot clear from Aether.
    CHECK(DecidePlan(PlanAnswer{.ownRows = 0, .managed = false, .steamOk = true}) == PlanVerdict::Keep);
}

void KeepsSteamsOwnFailure() {
    // Steam already failed the call; its caller keeps the previous config on
    // that path, so there is nothing to refuse and nothing to log.
    CHECK(DecidePlan(PlanAnswer{.ownRows = 0, .managed = true, .steamOk = false}) == PlanVerdict::Keep);
}

// --- Refill ----------------------------------------------------------------
//
// The plan is not only a race. On current builds Steam also answers with no own
// rows for a managed app whose content it does not license: the rows it does
// keep belong to other apps (shared redistributables), and the app reports 0 B.
// The `.lua` pins say exactly which depots the app is made of, so the rows can
// be put back. These cases pin which ones go back and in what order.

using ac::hooks::steamclient::policy::PinnedDepot;
using ac::hooks::steamclient::policy::SelectRefillRows;
using ac::steam::AppId;

void RefillsAnEmptyPlanFromThePins() {
    const auto rows = SelectRefillRows(100, {}, {{101, 11, 1100}, {102, 12, 1200}});
    CHECK(rows.size() == 2u);
    CHECK_EQ(rows[0].depotId, 101u);
    CHECK_EQ(rows[0].gid, 11u);
    CHECK_EQ(rows[0].size, 1100u);
    CHECK_EQ(rows[1].depotId, 102u);
}

void NeverAddsARowSteamAlreadyPlanned() {
    // Steam's own row carries the gid of the branch it selected; a second copy
    // for the same depot would download it twice.
    const auto rows = SelectRefillRows(100, {101}, {{101, 11, 1100}, {102, 12, 1200}});
    CHECK(rows.size() == 1u);
    CHECK_EQ(rows[0].depotId, 102u);
}

void NeverAddsTheAppItself() {
    // The root app is not a depot; a row for it would ask Steam to download the
    // app as content.
    const auto rows = SelectRefillRows(100, {}, {{100, 11, 1100}});
    CHECK(rows.empty());
}

void SkipsDepotsWithoutAPin() {
    // No gid means no manifest to install. A row with gid 0 would be a depot
    // Steam cannot resolve.
    const auto rows = SelectRefillRows(100, {}, {{101, 0, 0}, {102, 12, 1200}});
    CHECK(rows.size() == 1u);
    CHECK_EQ(rows[0].depotId, 102u);
}

void CollapsesRepeatedPinsKeepingTheFirst() {
    const auto rows = SelectRefillRows(100, {}, {{102, 12, 1200}, {102, 99, 9900}});
    CHECK(rows.size() == 1u);
    CHECK_EQ(rows[0].gid, 12u);
}

void OrdersRowsByDepotIdWhateverTheInputOrder() {
    const auto rows = SelectRefillRows(100, {}, {{105, 15, 1}, {101, 11, 1}, {103, 13, 1}});
    CHECK(rows.size() == 3u);
    CHECK_EQ(rows[0].depotId, 101u);
    CHECK_EQ(rows[1].depotId, 103u);
    CHECK_EQ(rows[2].depotId, 105u);
}

void RefillingTwiceAsksForNothingNew() {
    const std::vector<AppId> plan{101, 102};
    CHECK(SelectRefillRows(100, plan, {{101, 11, 1}, {102, 12, 1}}).empty());
}

void GrowRequestCoversTheRowsItMustHold() {
    // The pattern table's grow helper is the uint32 instantiation: it charges
    // four bytes per element. A plan row is 32 bytes, so one row needs eight
    // requested elements.
    CHECK_EQ(GrowSlotsFor(0), 0u);
    CHECK_EQ(GrowSlotsFor(1), 8u);
    CHECK_EQ(GrowSlotsFor(9), 72u);
    CHECK_EQ(GrowSlotsFor(28), 224u);
    CHECK(GrowCoversRows(GrowSlotsFor(28), 28));
    // One element short leaves the last row without bytes to live in.
    CHECK(!GrowCoversRows(GrowSlotsFor(28) - 1, 28));
}

void CapacityIsMeasuredInBytesNotRows() {
    // A plan of one existing row plus eight pinned ones needs nine rows of room,
    // and the helper reports what it reserved in uint32 elements.
    const std::uint32_t rows = 1 + 8;
    CHECK(!GrowCoversRows(rows, rows)); // what a row-wise request would reserve
    CHECK(GrowCoversRows(GrowSlotsFor(rows), rows));
}

void ReadsTheSizeAppInfoAnswersWith() {
    // AppInfo answers a manifest's size as a decimal string, sometimes NUL
    // padded to the caller's buffer.
    CHECK_EQ(ParseSize("27213723651", 11), 27213723651ull);
    CHECK_EQ(ParseSize("42", 2), 42ull);
    CHECK_EQ(ParseSize("0", 1), 0ull);
    // Junk stops the read rather than becoming a size.
    CHECK_EQ(ParseSize("", 0), 0ull);
    CHECK_EQ(ParseSize("abc", 3), 0ull);
    CHECK_EQ(ParseSize("12x7", 4), 12ull);
}

void RestoresTheDepotsAnInstalledAppRecords() {
    // An installed app's appmanifest records what is on disk, languages
    // included, so the plan is restored from it rather than from the `.lua`:
    // filling it from the `.lua` would mark each language pack as missing
    // content and the client would download it.
    CHECK(DecideRefill(true, 13, false) == RefillSource::Recorded);
    // Nothing installed: the plan is the only thing that can size the dialog.
    CHECK(DecideRefill(false, 13, false) == RefillSource::Pins);
    // No depot to put back.
    CHECK(DecideRefill(false, 0, false) == RefillSource::None);
}

void LeavesARealFamilyShareToSteam() {
    // The licence is Steam's, and its answer already plans the depots the
    // account may use: a row added here would claim content it does not.
    const std::vector<RefillSource> sources{DecideRefill(true, 13, true), DecideRefill(false, 13, true)};
    CHECK(sources[0] == RefillSource::None);
    CHECK(sources[1] == RefillSource::None);
}

// --- Recorded depots --------------------------------------------------------
//
// An installed app's plan is what keeps its content on disk: Steam removes a
// depot the plan leaves out and deletes the files only that depot carried. The
// client answers with no own rows for a managed app it does not license, even
// straight after its own commit wrote the ACF, so the depots the ACF records
// must go back into the plan. The `.lua` still selects the build: a pin wins
// over the recorded gid.

void SelectsOnlyTheDepotsTheAcfRecords() {
    // The `.lua` lists every depot the store has, language packs included; only
    // what the ACF records is content this install already carries.
    const std::vector<RecordedDepot> recorded{{101, 11, 1100}, {102, 12, 1200}};
    const std::vector<PinnedDepot> pinned{{101, 0, 0}, {102, 0, 0}, {103, 13, 1300}};
    const auto rows = SelectRecordedRows(100, {}, pinned, recorded);
    CHECK(rows.size() == 2u);
    CHECK_EQ(rows[0].depotId, 101u);
    CHECK_EQ(rows[1].depotId, 102u);
}

void UsesThePinForARecordedDepot() {
    // A version apply moves the pin and nothing else: the row must name the
    // build the user picked, not the gid Steam installed last time.
    const std::vector<RecordedDepot> recorded{{101, 11, 1100}};
    const std::vector<PinnedDepot> pinned{{101, 77, 7700}};
    const auto rows = SelectRecordedRows(100, {}, pinned, recorded);
    CHECK(rows.size() == 1u);
    CHECK_EQ(rows[0].gid, 77u);
    CHECK_EQ(rows[0].size, 7700u);
}

void FallsBackToTheRecordedGidWithoutAPin() {
    // AppInfo is mid-swap and the `.lua` leaves this depot unpinned: the ACF
    // names the manifest the content came from, which is enough for a row.
    const std::vector<RecordedDepot> recorded{{101, 11, 1100}};
    const auto rows = SelectRecordedRows(100, {}, {}, recorded);
    CHECK(rows.size() == 1u);
    CHECK_EQ(rows[0].gid, 11u);
    CHECK_EQ(rows[0].size, 1100u);
}

void KeepsTheRecordedSizeWhenThePinHasNone() {
    const std::vector<RecordedDepot> recorded{{101, 11, 1100}};
    const std::vector<PinnedDepot> pinned{{101, 77, 0}};
    const auto rows = SelectRecordedRows(100, {}, pinned, recorded);
    CHECK(rows.size() == 1u);
    CHECK_EQ(rows[0].gid, 77u);
    CHECK_EQ(rows[0].size, 1100u);
}

void NeverAddsARecordedDepotSteamAlreadyPlanned() {
    const std::vector<RecordedDepot> recorded{{101, 11, 1100}, {102, 12, 1200}};
    const auto rows = SelectRecordedRows(100, {101}, {}, recorded);
    CHECK(rows.size() == 1u);
    CHECK_EQ(rows[0].depotId, 102u);
}

void SkipsRecordedDepotsWithoutAGid() {
    // No gid means no manifest to install; a row would be a depot Steam cannot
    // resolve.
    const std::vector<RecordedDepot> recorded{{101, 0, 0}};
    CHECK(SelectRecordedRows(100, {}, {}, recorded).empty());
}

void OrdersRecordedRowsByDepotId() {
    const std::vector<RecordedDepot> recorded{{105, 15, 1}, {101, 11, 1}, {103, 13, 1}};
    const auto rows = SelectRecordedRows(100, {}, {}, recorded);
    CHECK(rows.size() == 3u);
    CHECK_EQ(rows[0].depotId, 101u);
    CHECK_EQ(rows[1].depotId, 103u);
    CHECK_EQ(rows[2].depotId, 105u);
}

void NeverAddsTheRecordedAppItself() {
    // The root app is not content, even if a corrupt record names it.
    const std::vector<RecordedDepot> recorded{{100, 11, 1100}};
    CHECK(SelectRecordedRows(100, {}, {}, recorded).empty());
}

void CollapsesRepeatedRecordedDepotsKeepingTheFirst() {
    const std::vector<RecordedDepot> recorded{{101, 11, 1100}, {101, 99, 9900}};
    const auto rows = SelectRecordedRows(100, {}, {}, recorded);
    CHECK(rows.size() == 1u);
    CHECK_EQ(rows[0].gid, 11u);
}

void PromotesAPinnedRowSteamCarriedAsInstalledOnly() {
    // Steam hands a depot that is already on disk over as an installed-only
    // row, and its update job compares target rows only: a pin that names
    // another gid has to become the target, or it is mounted and recorded as
    // installed without a byte downloaded.
    CHECK(PromotePinnedTarget(22, 11, true));
    CHECK(!PromotePinnedTarget(11, 11, true));
    CHECK(!PromotePinnedTarget(22, 11, false));
    CHECK(!PromotePinnedTarget(0, 11, true));
    CHECK(!PromotePinnedTarget(22, 0, true));
}

void RowSizePrefersThePinThenAppInfo() {
    // The row's own size is the pin's or the ACF's; AppInfo answers only when
    // neither has one. Zero stays zero rather than becoming a guess.
    const std::vector<std::uint64_t> sizes{RowSize(PinnedDepot{101, 11, 1100}, 0),
                                           RowSize(PinnedDepot{101, 11, 0}, 1200), RowSize(PinnedDepot{101, 11, 0}, 0)};
    CHECK_EQ(sizes[0], 1100u);
    CHECK_EQ(sizes[1], 1200u);
    CHECK_EQ(sizes[2], 0u);
}

// --- Platform --------------------------------------------------------------
//
// A `.lua` lists every depot the store has, including the ones only another
// platform runs, and two platforms can declare the same file path. AppInfo
// answers `depots/<id>/config/oslist` for each depot; the plan keeps only the
// rows this client can run. These cases pin the list parsing, including the
// absent key, which must never remove content.

using ac::hooks::steamclient::policy::CheckDepotEligibility;
using ac::hooks::steamclient::policy::DepotHostConfig;
using ac::hooks::steamclient::policy::DepotRejectReason;
using ac::hooks::steamclient::policy::DepotRejectReasonText;
using ac::hooks::steamclient::policy::ExtractUserAppConfigFromLocalConfig;
using ac::hooks::steamclient::policy::HostFilterContext;
using ac::hooks::steamclient::policy::Is32BitArch;
using ac::hooks::steamclient::policy::Is64BitArch;
using ac::hooks::steamclient::policy::IsDlcLicensedBySteam;
using ac::hooks::steamclient::policy::OsListAllowsHost;
using ac::hooks::steamclient::policy::ParseAppId;
using ac::hooks::steamclient::policy::ParseUserAppConfigHex;
using ac::hooks::steamclient::policy::UserAppConfig;

void KeepsADepotThatRunsHere() { CHECK(OsListAllowsHost("windows", "windows")); }

void DropsADepotOnlyAnotherPlatformRuns() {
    CHECK(!OsListAllowsHost("linux", "windows"));
    CHECK(!OsListAllowsHost("macos", "windows"));
}

void ReadsTheWholeListWhateverItsOrder() {
    CHECK(OsListAllowsHost("windows,linux", "windows"));
    CHECK(OsListAllowsHost("linux,windows", "windows"));
    CHECK(OsListAllowsHost(" linux , windows ", "windows"));
    CHECK(OsListAllowsHost("windows,", "windows"));
}

void IgnoresCase() { CHECK(OsListAllowsHost("Windows", "windows")); }

void TreatsAnAbsentListAsUnrestricted() { CHECK(OsListAllowsHost("", "windows")); }

void MatchesWholeTokensOnly() {
    CHECK(!OsListAllowsHost("windowsx", "windows"));
    CHECK(!OsListAllowsHost("notwindows", "windows"));
}

void Drops32BitDepotWhen64BitSiblingExists() {
    HostFilterContext ctx;
    ctx.hostIs64Bit = true;
    ctx.has64BitDepot = true;
    CHECK(Is64BitArch(" 64 "));
    CHECK(Is32BitArch("32"));
    CHECK(CheckDepotEligibility(DepotHostConfig{.osList = "windows", .osArch = "64"}, ctx) == DepotRejectReason::Keep);
    CHECK(CheckDepotEligibility(DepotHostConfig{.osList = "windows", .osArch = "32"}, ctx) ==
          DepotRejectReason::WrongArch);
    CHECK(std::string_view(DepotRejectReasonText(DepotRejectReason::WrongArch)) == "wrong_arch");
}

void Keeps32BitDepotWhenNo64BitSiblingExists() {
    HostFilterContext ctx;
    ctx.hostIs64Bit = true;
    ctx.has64BitDepot = false;
    CHECK(CheckDepotEligibility(DepotHostConfig{.osList = "windows", .osArch = "32"}, ctx) == DepotRejectReason::Keep);
}

void Drops64BitDepotOn32BitHost() {
    HostFilterContext ctx;
    ctx.hostIs64Bit = false;
    ctx.has64BitDepot = true;
    CHECK(CheckDepotEligibility(DepotHostConfig{.osList = "windows", .osArch = "64"}, ctx) ==
          DepotRejectReason::WrongArch);
    CHECK(CheckDepotEligibility(DepotHostConfig{.osList = "windows", .osArch = "32"}, ctx) == DepotRejectReason::Keep);
}

void DropsSteamDeckOnlyDepotOnDesktop() {
    HostFilterContext ctx;
    ctx.hostIsSteamDeck = false;
    CHECK(CheckDepotEligibility(DepotHostConfig{.osList = "windows", .osArch = "64", .steamDeck = "1"}, ctx) ==
          DepotRejectReason::SteamDeckOnly);
    CHECK(CheckDepotEligibility(DepotHostConfig{.steamDeck = "true"}, ctx) == DepotRejectReason::SteamDeckOnly);
    CHECK(CheckDepotEligibility(DepotHostConfig{.osList = "windows", .osArch = "64", .steamDeck = "0"}, ctx) ==
          DepotRejectReason::Keep);

    ctx.hostIsSteamDeck = true;
    CHECK(CheckDepotEligibility(DepotHostConfig{.osList = "windows", .osArch = "64", .steamDeck = "1"}, ctx) ==
          DepotRejectReason::Keep);
}

void DropsUnplannedLanguageDepotOnlyWhenRequested() {
    HostFilterContext ctx;
    ctx.dropUnplannedLanguageDepots = true;
    CHECK(CheckDepotEligibility(DepotHostConfig{.osList = "windows", .osArch = "64", .language = "french"}, ctx) ==
          DepotRejectReason::UnplannedLanguage);
    CHECK(CheckDepotEligibility(DepotHostConfig{.osList = "windows", .osArch = "64", .language = "   "}, ctx) ==
          DepotRejectReason::Keep);

    ctx.dropUnplannedLanguageDepots = false;
    CHECK(CheckDepotEligibility(DepotHostConfig{.osList = "windows", .osArch = "64", .language = "french"}, ctx) ==
          DepotRejectReason::Keep);
}

void MissingAppInfoFieldsStayFailOpen() {
    HostFilterContext ctx;
    ctx.hostIs64Bit = true;
    ctx.has64BitDepot = true;
    ctx.dropUnplannedLanguageDepots = true;
    CHECK(CheckDepotEligibility(DepotHostConfig{}, ctx) == DepotRejectReason::Keep);
}

void DropsSteamChinaAndOtherNonMatchingRealmDepots() {
    HostFilterContext ctx;
    ctx.hostRealm = "steamglobal";

    DepotHostConfig chinaDepot;
    chinaDepot.osList = "windows";
    chinaDepot.realm = "steamchina";
    CHECK(CheckDepotEligibility(chinaDepot, ctx) == DepotRejectReason::WrongRealm);
    CHECK(std::string_view(DepotRejectReasonText(DepotRejectReason::WrongRealm)) == "wrong_realm");

    DepotHostConfig globalDepot;
    globalDepot.realm = "SteamGlobal";
    CHECK(CheckDepotEligibility(globalDepot, ctx) == DepotRejectReason::Keep);

    // Comma-separated realm lists match whole tokens case-insensitively.
    DepotHostConfig sharedDepot;
    sharedDepot.realm = "steamchina, steamglobal";
    CHECK(CheckDepotEligibility(sharedDepot, ctx) == DepotRejectReason::Keep);

    // Steam China host accepts steamchina and drops steamglobal-only.
    ctx.hostRealm = "steamchina";
    CHECK(CheckDepotEligibility(chinaDepot, ctx) == DepotRejectReason::Keep);
    CHECK(CheckDepotEligibility(globalDepot, ctx) == DepotRejectReason::WrongRealm);
}

void DropsLowViolenceDepotsUnlessHostRequestsThem() {
    HostFilterContext ctx;
    ctx.hostAllowLowViolence = false;

    DepotHostConfig lvDepot;
    lvDepot.osList = "windows";
    lvDepot.lowViolence = "1";
    CHECK(CheckDepotEligibility(lvDepot, ctx) == DepotRejectReason::LowViolence);
    CHECK(std::string_view(DepotRejectReasonText(DepotRejectReason::LowViolence)) == "low_violence");

    DepotHostConfig nonLvDepot;
    nonLvDepot.lowViolence = "0";
    CHECK(CheckDepotEligibility(nonLvDepot, ctx) == DepotRejectReason::Keep);

    ctx.hostAllowLowViolence = true;
    CHECK(CheckDepotEligibility(lvDepot, ctx) == DepotRejectReason::Keep);
}

void DropsArmCpuDepotsOnX64AndKeepsCompatibleOnes() {
    HostFilterContext ctx;
    ctx.hostIs64Bit = true;
    ctx.hostIsArm = false;

    DepotHostConfig armDepot;
    armDepot.osArch = "64";
    armDepot.osCpu = "arm64";
    CHECK(CheckDepotEligibility(armDepot, ctx) == DepotRejectReason::WrongCpu);
    CHECK(std::string_view(DepotRejectReasonText(DepotRejectReason::WrongCpu)) == "wrong_cpu");

    DepotHostConfig arm32Depot;
    arm32Depot.osCpu = "aarch64";
    CHECK(CheckDepotEligibility(arm32Depot, ctx) == DepotRejectReason::WrongCpu);

    DepotHostConfig x64Depot;
    x64Depot.osArch = "64";
    x64Depot.osCpu = "amd64";
    CHECK(CheckDepotEligibility(x64Depot, ctx) == DepotRejectReason::Keep);

    DepotHostConfig x86_64Depot;
    x86_64Depot.osCpu = "x86_64";
    CHECK(CheckDepotEligibility(x86_64Depot, ctx) == DepotRejectReason::Keep);

    // ARM64 host rejects x64-only CPU restriction and allows arm64.
    ctx.hostIsArm = true;
    CHECK(CheckDepotEligibility(armDepot, ctx) == DepotRejectReason::Keep);
    CHECK(CheckDepotEligibility(x64Depot, ctx) == DepotRejectReason::WrongCpu);
}

using ac::hooks::steamclient::policy::HasPreferredLanguageDepot;
using ac::hooks::steamclient::policy::MapWindowsLocaleToSteamLanguage;

void MapsWindowsLocalesToSteamLanguages() {
    CHECK_EQ(MapWindowsLocaleToSteamLanguage("it-IT"), std::string_view("italian"));
    CHECK_EQ(MapWindowsLocaleToSteamLanguage("en-US"), std::string_view("english"));
    CHECK_EQ(MapWindowsLocaleToSteamLanguage("pt-BR"), std::string_view("brazilian"));
    CHECK_EQ(MapWindowsLocaleToSteamLanguage("pt-PT"), std::string_view("portuguese"));
    CHECK_EQ(MapWindowsLocaleToSteamLanguage("zh-CN"), std::string_view("schinese"));
    CHECK_EQ(MapWindowsLocaleToSteamLanguage("zh-Hans-CN"), std::string_view("schinese"));
    CHECK_EQ(MapWindowsLocaleToSteamLanguage("zh-TW"), std::string_view("tchinese"));
    CHECK_EQ(MapWindowsLocaleToSteamLanguage("zh-HK"), std::string_view("tchinese"));
    CHECK_EQ(MapWindowsLocaleToSteamLanguage("zh-Hant"), std::string_view("tchinese"));
    CHECK_EQ(MapWindowsLocaleToSteamLanguage("es-419"), std::string_view("latam"));
    CHECK_EQ(MapWindowsLocaleToSteamLanguage("es-MX"), std::string_view("latam"));
    CHECK_EQ(MapWindowsLocaleToSteamLanguage("es-ES"), std::string_view("spanish"));
    CHECK_EQ(MapWindowsLocaleToSteamLanguage("ko-KR"), std::string_view("koreana"));
    CHECK_EQ(MapWindowsLocaleToSteamLanguage("ja_JP"), std::string_view("japanese"));
    CHECK_EQ(MapWindowsLocaleToSteamLanguage("unknown-XX"), std::string_view(""));
    CHECK_EQ(MapWindowsLocaleToSteamLanguage(""), std::string_view(""));
}

void MatchesLanguageDepotsToSteamAndWindowsOrFallsBackToEnglish() {
    const DepotHostConfig baseDepot{.osList = "windows", .language = ""};
    const DepotHostConfig itDepot{.osList = "windows", .language = "italian"};
    const DepotHostConfig enDepot{.osList = "windows", .language = "english"};
    const DepotHostConfig frDepot{.osList = "windows", .language = "french"};
    const DepotHostConfig linuxItDepot{.osList = "linux", .language = "italian"};

    // Case 1: Both Steam and Windows are Italian -> keep base + italian, drop english/french.
    {
        HostFilterContext ctx;
        ctx.steamLanguage = "italian";
        ctx.windowsLanguage = "italian";
        ctx.filterLanguageByHost = true;
        const std::vector<DepotHostConfig> all{baseDepot, itDepot, enDepot, frDepot};
        ctx.useEnglishLanguageFallback = !HasPreferredLanguageDepot(all, ctx);
        CHECK(!ctx.useEnglishLanguageFallback);
        CHECK(CheckDepotEligibility(baseDepot, ctx) == DepotRejectReason::Keep);
        CHECK(CheckDepotEligibility(itDepot, ctx) == DepotRejectReason::Keep);
        CHECK(CheckDepotEligibility(enDepot, ctx) == DepotRejectReason::WrongLanguage);
        CHECK(CheckDepotEligibility(frDepot, ctx) == DepotRejectReason::WrongLanguage);
        CHECK(std::string_view(DepotRejectReasonText(DepotRejectReason::WrongLanguage)) == "wrong_language");
    }

    // Case 2: Steam in English, Windows in Italian -> keep both italian and english.
    {
        HostFilterContext ctx;
        ctx.steamLanguage = "english";
        ctx.windowsLanguage = "italian";
        ctx.filterLanguageByHost = true;
        const std::vector<DepotHostConfig> all{baseDepot, itDepot, enDepot, frDepot};
        ctx.useEnglishLanguageFallback = !HasPreferredLanguageDepot(all, ctx);
        CHECK(!ctx.useEnglishLanguageFallback);
        CHECK(CheckDepotEligibility(itDepot, ctx) == DepotRejectReason::Keep);
        CHECK(CheckDepotEligibility(enDepot, ctx) == DepotRejectReason::Keep);
        CHECK(CheckDepotEligibility(frDepot, ctx) == DepotRejectReason::WrongLanguage);
    }

    // Case 3: Neither matches -> fall back to English (host-incompatible Linux Italian ignored).
    {
        HostFilterContext ctx;
        ctx.steamLanguage = "polish";
        ctx.windowsLanguage = "italian";
        ctx.filterLanguageByHost = true;
        const std::vector<DepotHostConfig> all{baseDepot, enDepot, frDepot, linuxItDepot};
        ctx.useEnglishLanguageFallback = !HasPreferredLanguageDepot(all, ctx);
        CHECK(ctx.useEnglishLanguageFallback);
        CHECK(CheckDepotEligibility(baseDepot, ctx) == DepotRejectReason::Keep);
        CHECK(CheckDepotEligibility(enDepot, ctx) == DepotRejectReason::Keep);
        CHECK(CheckDepotEligibility(frDepot, ctx) == DepotRejectReason::WrongLanguage);
    }

    // Case 4: filterLanguageByHost = false (e.g. ACF-recorded install) preserves all languages.
    {
        HostFilterContext ctx;
        ctx.steamLanguage = "italian";
        ctx.windowsLanguage = "italian";
        ctx.filterLanguageByHost = false;
        CHECK(CheckDepotEligibility(frDepot, ctx) == DepotRejectReason::Keep);
    }
}

// --- Public target for an unpinned depot -----------------------------------
//
// Steam carries an unowned depot on disk over as an installed-only row
// (`notNewTarget`) at the ACF's recorded gid instead of reading AppInfo: an
// app whose `.lua` pins are released would otherwise compare the installed gid
// with itself and never offer the update. An unpinned installed-only row whose
// recorded gid differs from AppInfo's public gid must target `publicGid`, while
// pinned depots, Steam-resolved branch targets (`!notNewTarget`), missing
// AppInfo, and up-to-date installs stay untouched.

void PlansAnUnpinnedInstalledOnlyRowAtThePublicBuild() { CHECK_EQ(PublicTargetFor(11, 11, 22, true, false), 22u); }

void LeavesAPinnedRowAlone() { CHECK_EQ(PublicTargetFor(11, 11, 22, true, true), 0u); }

void LeavesASteamResolvedBranchTargetAlone() {
    // `!notNewTarget` means Steam already planned a branch target from AppInfo;
    // rewriting it to `public` would take a branch install off its branch.
    CHECK_EQ(PublicTargetFor(11, 11, 22, false, false), 0u);
}

void LeavesTheRowWhenPublicMatchesInstalled() { CHECK_EQ(PublicTargetFor(11, 11, 11, true, false), 0u); }

void LeavesTheRowWithoutAPublicGid() {
    // AppInfo is missing or mid-swap: the ACF gid remains the safe fallback.
    CHECK_EQ(PublicTargetFor(11, 11, 0, true, false), 0u);
}

void LeavesARowThatIsNotTheInstalledGid() { CHECK_EQ(PublicTargetFor(33, 11, 22, true, false), 0u); }

void LeavesARowWithoutARecordedGid() { CHECK_EQ(PublicTargetFor(11, 0, 22, true, false), 0u); }

void UsesPublicGidInRecordedFallbackWhenUnpinned() {
    // When Steam drops an installed app's own rows and AppInfo carries the
    // public gid, filling `pinned` with public lets `SelectRecordedRows` plan
    // the update directly while keeping `recorded` when public is 0.
    const std::vector<RecordedDepot> recorded{{101, 11, 1100}, {102, 12, 1200}};
    const std::vector<PinnedDepot> unpinnedPublic{{101, 22, 2200}, {102, 0, 0}};
    const auto rows = SelectRecordedRows(100, {}, unpinnedPublic, recorded);
    CHECK_EQ(rows.size(), 2u);
    CHECK_EQ(rows[0].depotId, 101u);
    CHECK_EQ(rows[0].gid, 22u);
    CHECK_EQ(rows[0].size, 2200u);
    CHECK_EQ(rows[1].depotId, 102u);
    CHECK_EQ(rows[1].gid, 12u);
    CHECK_EQ(rows[1].size, 1200u);
}

void DefersInstalledManagedPlanWhileLicenseRebuildIsPending() {
    // Installed managed apps wait until Steam applies the pending Package 0
    // license rebuild so truncated shared dependencies never trigger a sticky
    // Update Required.
    CHECK(ShouldDeferPlanForLicenseRebuild(true, true, true, true));
    // Once the license rebuild has landed, the plan is accepted normally.
    CHECK(!ShouldDeferPlanForLicenseRebuild(true, true, true, false));
    // Uninstalled apps have no stored config to preserve.
    CHECK(!ShouldDeferPlanForLicenseRebuild(true, true, false, true));
    // Unmanaged apps and failed Steam calls are never deferred.
    CHECK(!ShouldDeferPlanForLicenseRebuild(true, false, true, true));
    CHECK(!ShouldDeferPlanForLicenseRebuild(false, true, true, true));
}

// --- Disabled DLC depots ---------------------------------------------------
//
// Steam omits a DLC's depots from BuildDepotDependency when the user disables
// that DLC in Properties -> DLC. When Steam already planned own rows and holds
// an active license for `dlcappid`, refilling that depot from `.lua` pins or
// from the ACF would force-download or block uninstalling the disabled DLC.

void ParsesAppInfoAppIdsStrictly() {
    CHECK_EQ(ParseAppId("540810"), 540810u);
    CHECK_EQ(ParseAppId("  540810 \r\n"), 540810u);
    CHECK_EQ(ParseAppId("4294967295"), 4294967295u);
    CHECK_EQ(ParseAppId("0"), 0u);
    CHECK_EQ(ParseAppId(""), 0u);
    CHECK_EQ(ParseAppId("   "), 0u);
    CHECK_EQ(ParseAppId("-1"), 0u);
    CHECK_EQ(ParseAppId("540810abc"), 0u);
    CHECK_EQ(ParseAppId("4294967296"), 0u); // uint32 overflow
}

void EvaluatesDlcSteamLicensingAcrossRaceStates() {
    // Non-DLC depots (0) and self-referential parent app ids are never DLC toggles.
    CHECK(!IsDlcLicensedBySteam(377160, 0, true, false, true, true));
    CHECK(!IsDlcLicensedBySteam(377160, 377160, true, false, true, true));

    // Genuine ownership and real Steam Family shares are licensed natively by
    // Valve regardless of whether Package 0 has settled yet.
    CHECK(IsDlcLicensedBySteam(377160, 540810, true, false, false, false));
    CHECK(IsDlcLicensedBySteam(377160, 540810, false, true, false, false));

    // A configured DLC is licensed by Steam only after Package 0 is published
    // with no queued hot-reload work, deferred refresh, or pending rebuild.
    CHECK(IsDlcLicensedBySteam(377160, 540810, false, false, true, true));
    CHECK(!IsDlcLicensedBySteam(377160, 540810, false, false, true, false));

    // A minimal `.lua` that lists only a content depot without configuring its
    // `dlcappid` leaves Steam unlicensed for that DLC, so it stays fail-open.
    CHECK(!IsDlcLicensedBySteam(377160, 540810, false, false, false, true));
}

void DropsUnplannedLicensedDlcDepotWhenSteamAlreadyPlanned() {
    HostFilterContext ctx;
    ctx.dropUnplannedDlcDepots = true;
    ctx.dropUnplannedLanguageDepots = false; // also applies to installed (ACF) plans

    // Fallout 4 High Resolution Texture Pack (540810) omitted by Steam.
    DepotHostConfig disabledDlc;
    disabledDlc.osList = "windows";
    disabledDlc.dlcAppId = 540810;
    disabledDlc.dlcLicensedBySteam = true;
    CHECK(CheckDepotEligibility(disabledDlc, ctx) == DepotRejectReason::UnplannedDlc);
    CHECK(std::string_view(DepotRejectReasonText(DepotRejectReason::UnplannedDlc)) == "unplanned_dlc");

    // A language-tagged depot of a disabled DLC is dropped even when
    // dropUnplannedLanguageDepots is false (uninstalling a DLC from an installed app).
    DepotHostConfig disabledDlcLang;
    disabledDlcLang.osList = "windows";
    disabledDlcLang.language = "english";
    disabledDlcLang.dlcAppId = 540810;
    disabledDlcLang.dlcLicensedBySteam = true;
    CHECK(CheckDepotEligibility(disabledDlcLang, ctx) == DepotRejectReason::UnplannedDlc);

    // Host-incompatible depots still report their platform reason first.
    DepotHostConfig linuxDlc;
    linuxDlc.osList = "linux";
    linuxDlc.dlcAppId = 540810;
    linuxDlc.dlcLicensedBySteam = true;
    CHECK(CheckDepotEligibility(linuxDlc, ctx) == DepotRejectReason::WrongOs);

    // Unlicensed DLC (Package 0 unsettled or unconfigured dlcappid) stays fail-open.
    DepotHostConfig unlicensedDlc;
    unlicensedDlc.osList = "windows";
    unlicensedDlc.dlcAppId = 540810;
    unlicensedDlc.dlcLicensedBySteam = false;
    CHECK(CheckDepotEligibility(unlicensedDlc, ctx) == DepotRejectReason::Keep);

    // Base game depot (dlcAppId == 0) is never dropped by the DLC filter.
    DepotHostConfig baseDepot;
    baseDepot.osList = "windows";
    CHECK(CheckDepotEligibility(baseDepot, ctx) == DepotRejectReason::Keep);

    // When Steam returned 0 own rows (dropUnplannedDlcDepots == false), keep all DLCs.
    ctx.dropUnplannedDlcDepots = false;
    CHECK(CheckDepotEligibility(disabledDlc, ctx) == DepotRejectReason::Keep);
}

void DropsExplicitlyDisabledDlcEvenWhenSteamOwnIsZeroAndPkg0Unsettled() {
    HostFilterContext ctx;
    ctx.dropUnplannedDlcDepots = false; // steam_own == 0

    DepotHostConfig userDisabledDlc;
    userDisabledDlc.osList = "windows";
    userDisabledDlc.dlcAppId = 540810;
    userDisabledDlc.dlcLicensedBySteam = false; // pkg0_settled == 0
    userDisabledDlc.dlcDisabledByUser = true;
    CHECK(CheckDepotEligibility(userDisabledDlc, ctx) == DepotRejectReason::DisabledDlc);
    CHECK(std::string_view(DepotRejectReasonText(DepotRejectReason::DisabledDlc)) == "disabled_dlc");

    // DisabledDlc also applies when the DLC depot carries a language tag.
    userDisabledDlc.language = "english";
    CHECK(CheckDepotEligibility(userDisabledDlc, ctx) == DepotRejectReason::DisabledDlc);

    // Non-DLC depot (dlcAppId == 0) is never dropped even if the flag were set.
    DepotHostConfig baseDepot;
    baseDepot.osList = "windows";
    baseDepot.dlcDisabledByUser = true;
    CHECK(CheckDepotEligibility(baseDepot, ctx) == DepotRejectReason::Keep);
}

void ParsesRealSteamUserAppConfigHexFromLocalConfig() {
    // Real hex blob from Steam's localconfig.vdf UserAppConfig for Fallout 4:
    // internal { DisabledDLC = "540810", language = "english" }
    const std::string_view realHex =
        "00696e7465726e616c000144697361626c6564444c430035343038313000016c616e677561676500656e676c697368000808";
    const UserAppConfig cfg = ParseUserAppConfigHex(realHex);
    CHECK(cfg.IsDlcDisabled(540810));
    CHECK(!cfg.IsDlcDisabled(435870));
    CHECK_EQ(cfg.disabledDlcs.size(), 1u);
    CHECK_EQ(cfg.language, std::string("english"));

    // Extract directly from a localconfig.vdf document with sibling sections.
    const std::string vdf = "\"UserLocalConfigStore\"\n"
                            "{\n"
                            "\t\"Apps\"\n"
                            "\t{\n"
                            "\t\t\"377160\"\n"
                            "\t\t{\n"
                            "\t\t\t\"377160_eula_0\"\t\t\"0\"\n"
                            "\t\t}\n"
                            "\t}\n"
                            "\t\"UserAppConfig\"\n"
                            "\t{\n"
                            "\t\t\"431960\"\t\t\"00696e7465726e616c00016c616e6775616765006974616c69616e000808\"\n"
                            "\t\t\"377160\"\t\t\"00696e7465726e616c000144697361626c6564444c430035343038313000016c616e67"
                            "7561676500656e676c697368000808\"\n"
                            "\t}\n"
                            "}\n";
    const UserAppConfig extracted = ExtractUserAppConfigFromLocalConfig(vdf, 377160);
    CHECK(extracted.IsDlcDisabled(540810));
    CHECK_EQ(extracted.language, std::string("english"));

    const UserAppConfig other = ExtractUserAppConfigFromLocalConfig(vdf, 431960);
    CHECK(other.disabledDlcs.empty());
    CHECK_EQ(other.language, std::string("italian"));

    const UserAppConfig missing = ExtractUserAppConfigFromLocalConfig(vdf, 999999);
    CHECK(missing.disabledDlcs.empty());
    CHECK(missing.language.empty());
}

void ParsesMultipleDisabledDlcsAndSkipsTypedBinaryFields() {
    // Construct binary VDF:
    // internal {
    //   int32  "flag" = 1           (02 "flag\0" 01000000)
    //   uint64 "ts"   = 0           (07 "ts\0"   0000000000000000)
    //   string "DisabledDLC" = "435870, 540810"
    // }
    const std::string_view hex = "00696e7465726e616c00"
                                 "02666c61670001000000"
                                 "077473000000000000000000"
                                 "0144697361626c6564444c43003433353837302c2035343038313000"
                                 "0808";
    const UserAppConfig cfg = ParseUserAppConfigHex(hex);
    CHECK_EQ(cfg.disabledDlcs.size(), 2u);
    CHECK(cfg.IsDlcDisabled(435870));
    CHECK(cfg.IsDlcDisabled(540810));
    CHECK(!cfg.IsDlcDisabled(480630));

    // Corrupt / odd-length / truncated hex fails open without crashing.
    CHECK(ParseUserAppConfigHex("").disabledDlcs.empty());
    CHECK(ParseUserAppConfigHex("001").disabledDlcs.empty());
    CHECK(ParseUserAppConfigHex("zzzz").disabledDlcs.empty());
    CHECK(ParseUserAppConfigHex("00696e74").disabledDlcs.empty());
}

void ExtractsAllUserAppConfigsFromLocalConfig() {
    const std::string vdf = "\"UserLocalConfigStore\"\n"
                            "{\n"
                            "\t\"UserAppConfig\"\n"
                            "\t{\n"
                            "\t\t\"431960\"\t\t\"00696e7465726e616c00016c616e6775616765006974616c69616e000808\"\n"
                            "\t\t\"377160\"\t\t\"00696e7465726e616c000144697361626c6564444c430035343038313000016c616e67"
                            "7561676500656e676c697368000808\"\n"
                            "\t}\n"
                            "}\n";
    const auto all = ExtractAllUserAppConfigsFromLocalConfig(vdf);
    CHECK_EQ(all.size(), 2u);
    CHECK(all.at(377160).IsDlcDisabled(540810));
    CHECK_EQ(all.at(377160).language, std::string("english"));
    CHECK(all.at(431960).disabledDlcs.empty());
    CHECK_EQ(all.at(431960).language, std::string("italian"));
    CHECK(!all.contains(999999));

    CHECK(ExtractAllUserAppConfigsFromLocalConfig("").empty());
    CHECK(ExtractAllUserAppConfigsFromLocalConfig("\"UserLocalConfigStore\"\n{\n}\n").empty());
}

} // namespace

void DepotPlanTest() {
    RefusesAnEmptyPlanForAManagedApp();
    KeepsAPlanWithRows();
    KeepsAnEmptyPlanForAnUnmanagedApp();
    KeepsSteamsOwnFailure();
    RefillsAnEmptyPlanFromThePins();
    NeverAddsARowSteamAlreadyPlanned();
    NeverAddsTheAppItself();
    SkipsDepotsWithoutAPin();
    CollapsesRepeatedPinsKeepingTheFirst();
    OrdersRowsByDepotIdWhateverTheInputOrder();
    RefillingTwiceAsksForNothingNew();
    GrowRequestCoversTheRowsItMustHold();
    CapacityIsMeasuredInBytesNotRows();
    ReadsTheSizeAppInfoAnswersWith();
    RestoresTheDepotsAnInstalledAppRecords();
    SelectsOnlyTheDepotsTheAcfRecords();
    UsesThePinForARecordedDepot();
    FallsBackToTheRecordedGidWithoutAPin();
    KeepsTheRecordedSizeWhenThePinHasNone();
    NeverAddsARecordedDepotSteamAlreadyPlanned();
    SkipsRecordedDepotsWithoutAGid();
    OrdersRecordedRowsByDepotId();
    NeverAddsTheRecordedAppItself();
    CollapsesRepeatedRecordedDepotsKeepingTheFirst();
    PromotesAPinnedRowSteamCarriedAsInstalledOnly();
    RowSizePrefersThePinThenAppInfo();
    KeepsADepotThatRunsHere();
    DropsADepotOnlyAnotherPlatformRuns();
    ReadsTheWholeListWhateverItsOrder();
    IgnoresCase();
    TreatsAnAbsentListAsUnrestricted();
    MatchesWholeTokensOnly();
    Drops32BitDepotWhen64BitSiblingExists();
    Keeps32BitDepotWhenNo64BitSiblingExists();
    Drops64BitDepotOn32BitHost();
    DropsSteamDeckOnlyDepotOnDesktop();
    DropsUnplannedLanguageDepotOnlyWhenRequested();
    MissingAppInfoFieldsStayFailOpen();
    DropsSteamChinaAndOtherNonMatchingRealmDepots();
    DropsLowViolenceDepotsUnlessHostRequestsThem();
    DropsArmCpuDepotsOnX64AndKeepsCompatibleOnes();
    MapsWindowsLocalesToSteamLanguages();
    MatchesLanguageDepotsToSteamAndWindowsOrFallsBackToEnglish();
    LeavesARealFamilyShareToSteam();
    PlansAnUnpinnedInstalledOnlyRowAtThePublicBuild();
    LeavesAPinnedRowAlone();
    LeavesASteamResolvedBranchTargetAlone();
    LeavesTheRowWhenPublicMatchesInstalled();
    LeavesTheRowWithoutAPublicGid();
    LeavesARowThatIsNotTheInstalledGid();
    LeavesARowWithoutARecordedGid();
    UsesPublicGidInRecordedFallbackWhenUnpinned();
    DefersInstalledManagedPlanWhileLicenseRebuildIsPending();
    ParsesAppInfoAppIdsStrictly();
    EvaluatesDlcSteamLicensingAcrossRaceStates();
    DropsUnplannedLicensedDlcDepotWhenSteamAlreadyPlanned();
    DropsExplicitlyDisabledDlcEvenWhenSteamOwnIsZeroAndPkg0Unsettled();
    ParsesRealSteamUserAppConfigHexFromLocalConfig();
    ParsesMultipleDisabledDlcsAndSkipsTypedBinaryFields();
    ExtractsAllUserAppConfigsFromLocalConfig();
}
