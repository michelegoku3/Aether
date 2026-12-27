#pragma once

#include <algorithm>
#include <cstddef>
#include <cstdint>
#include <string>
#include <string_view>
#include <unordered_map>
#include <unordered_set>
#include <vector>

#include "core/SteamTypes.h"
#include "utils/VdfText.h"

// ---------------------------------------------------------------------------
// Depot plan policy: what Aether does with the depot rows Steam built for an
// app, and which rows it puts back.
//
// Steam derives an app's plan from its AppInfo *and its license answer*. Two
// different failures leave a managed app with no rows of its own:
//
//  - a PICS refresh drops the old depot set before the new one lands, so the
//    call answers with zero depots for a moment;
//  - the client does not license the content of an app that only package 0
//    owns, so the plan keeps just the shared redistributable rows another app
//    contributes.
//
// The caller of BuildDepotDependency stores whatever comes back, and a stored
// plan without the app's own depots is an install with nothing to download: it
// reports 0 B (or only the redistributable rows), "completes" without writing a
// file, and still stamps the app Fully Installed - so the library shows no size
// and PLAY looks for an executable nobody downloaded. The `.lua` names the app's
// depots, so the second case is repaired before the answer is stored; if nothing
// can be put back, the answer is refused and the caller keeps the depot config
// Steam already stored.
//
// The repair has two sources because the two states need different rows. A
// not-installed app has no record of its content: the `.lua` names its depots,
// and AppInfo separates them from depots of other apps. An installed app has
// one - its appmanifest's `InstalledDepots` - and that record is what keeps the
// content on disk: Steam removes a depot its stored plan leaves out and deletes
// the files only that depot carried. Steam writes the ACF at the start of an
// update, so a package-0 app can look installed while its plan is still empty;
// restoring the recorded depots then is the difference between a game that
// launches and a missing content file.
//
// The decisions and the arithmetic behind the repair are pure reads with no
// logger and no shared state, so the unit suite exercises the real thing. Only
// the app's own vector is an input: the shared/dependency vector holds rows
// belonging to other apps (redistributables, launcher redirects), so one of those
// rows cannot make an empty own list look planned.
// ---------------------------------------------------------------------------
namespace ac::hooks::steamclient::policy {

// What Steam's BuildDepotDependency handed back for one app.
struct PlanAnswer {
    // Rows in the app's own depot vector.
    std::uint32_t ownRows = 0;
    // True when a `.lua` names the app, i.e. Aether is why Steam plans it at all.
    bool managed = false;
    // What the original call returned.
    bool steamOk = true;
};

enum class PlanVerdict {
    // Store the answer.
    Keep,
    // Refuse the answer so Steam keeps the depot config it already stored.
    Refuse,
};

constexpr PlanVerdict DecidePlan(PlanAnswer answer) {
    // Steam already failed the call: its caller keeps the previous config on
    // that path, so there is nothing to refuse and nothing to log.
    if (!answer.steamOk)
        return PlanVerdict::Keep;
    // No `.lua` names the app, so an empty plan is Steam's own answer for it.
    // Refusing would leave a config the user cannot clear from Aether.
    if (!answer.managed)
        return PlanVerdict::Keep;
    // A managed app whose plan still has no own rows after the refill: the
    // AppInfo is mid-swap, the ACF is unreadable, or every recorded depot is
    // already planned. Refusing makes the caller keep the depot config it
    // already stored.
    return answer.ownRows == 0 ? PlanVerdict::Refuse : PlanVerdict::Keep;
}

// True when an installed managed app's depot plan must be refused while Steam
// has not yet applied Aether's Package 0 license rebuild.
//
// Before the rebuild lands, Steam can still plan an app's own depots while
// omitting shared dependencies owned by sibling apps in Package 0 (e.g.
// Half-Life 2's shared depots from apps 340, 380 and 420). Accepting that
// truncated dependency set makes Steam remove those dependencies and stamp
// Update Required, which stays stuck even after the rebuild completes and
// re-adds them milliseconds later. Refusing for installed apps keeps the
// stored depot and dependency config intact until the post-rebuild pass runs.
constexpr bool ShouldDeferPlanForLicenseRebuild(bool steamOk, bool managed, bool installed,
                                                bool licensePending) noexcept {
    return steamOk && managed && installed && licensePending;
}

// A depot the app's `.lua` names: what the app is made of, independent of
// Steam's licensing answer.
struct PinnedDepot {
    steam::AppId depotId = 0;
    std::uint64_t gid = 0;
    std::uint64_t size = 0;
};

// The size a refilled row carries: the pin's or ACF's own size, and AppInfo's
// public size only when neither has one. A zero stays zero rather than a guess.
constexpr std::uint64_t RowSize(const PinnedDepot& row, std::uint64_t appInfoSize) {
    return row.size != 0 ? row.size : appInfoSize;
}

// True when a depot's AppInfo `config/oslist` lets it run on `host`.
//
// The key is a comma-separated platform list ("windows", "windows,linux"). A
// `.lua` lists every depot the store has, including the ones only another
// platform runs, and two platforms can declare the same file path: planning
// both puts two builds in one install folder and the shared path ends up as
// whichever depot committed last. An absent or empty list places no
// restriction, so the depot applies.
constexpr char FoldAscii(char c) { return (c >= 'A' && c <= 'Z') ? static_cast<char>(c - 'A' + 'a') : c; }

constexpr bool EqualsAsciiIgnoreCase(std::string_view a, std::string_view b) noexcept {
    if (a.size() != b.size())
        return false;
    for (std::size_t i = 0; i < a.size(); ++i) {
        if (FoldAscii(a[i]) != FoldAscii(b[i]))
            return false;
    }
    return true;
}

constexpr std::string_view TrimAsciiView(std::string_view text) noexcept {
    std::size_t begin = 0;
    std::size_t end = text.size();
    while (begin < end && (text[begin] == ' ' || text[begin] == '\t' || text[begin] == '\r' || text[begin] == '\n')) {
        ++begin;
    }
    while (end > begin &&
           (text[end - 1] == ' ' || text[end - 1] == '\t' || text[end - 1] == '\r' || text[end - 1] == '\n')) {
        --end;
    }
    return text.substr(begin, end - begin);
}

// True when a comma-separated AppInfo value matches `expected` as a whole token
// (case-insensitive), or when either side is empty (absent = unrestricted).
constexpr bool ListAllowsValue(std::string_view list, std::string_view expected) noexcept {
    const std::string_view trimmedList = TrimAsciiView(list);
    const std::string_view trimmedExpected = TrimAsciiView(expected);
    if (trimmedList.empty() || trimmedExpected.empty())
        return true;
    std::size_t begin = 0;
    while (begin < trimmedList.size()) {
        std::size_t end = trimmedList.find(',', begin);
        if (end == std::string_view::npos)
            end = trimmedList.size();
        const std::string_view token = TrimAsciiView(trimmedList.substr(begin, end - begin));
        if (!token.empty() && EqualsAsciiIgnoreCase(token, trimmedExpected))
            return true;
        begin = end + 1;
    }
    return false;
}

constexpr bool OsListAllowsHost(std::string_view osList, std::string_view host) noexcept {
    return ListAllowsValue(osList, host);
}

// True when a depot's AppInfo `config/realm` (e.g. "steamchina", "steamglobal")
// matches the client's active realm. Absent or empty realm is unrestricted.
constexpr bool RealmAllowsHost(std::string_view realm, std::string_view hostRealm) noexcept {
    return ListAllowsValue(realm, hostRealm);
}

constexpr bool IsTruthyConfigFlag(std::string_view value) noexcept {
    const std::string_view trimmed = TrimAsciiView(value);
    return trimmed == "1" || EqualsAsciiIgnoreCase(trimmed, "true") || EqualsAsciiIgnoreCase(trimmed, "yes");
}

constexpr bool Is64BitArch(std::string_view osArch) noexcept { return TrimAsciiView(osArch) == "64"; }

constexpr bool Is32BitArch(std::string_view osArch) noexcept { return TrimAsciiView(osArch) == "32"; }

constexpr bool IsArmCpuToken(std::string_view token) noexcept {
    return EqualsAsciiIgnoreCase(token, "arm") || EqualsAsciiIgnoreCase(token, "arm64") ||
           EqualsAsciiIgnoreCase(token, "aarch64") || EqualsAsciiIgnoreCase(token, "arm64ec");
}

constexpr bool IsX86OrX64CpuToken(std::string_view token) noexcept {
    return EqualsAsciiIgnoreCase(token, "x86") || EqualsAsciiIgnoreCase(token, "i386") ||
           EqualsAsciiIgnoreCase(token, "i686") || EqualsAsciiIgnoreCase(token, "x64") ||
           EqualsAsciiIgnoreCase(token, "x86_64") || EqualsAsciiIgnoreCase(token, "amd64");
}

// Evaluates `config/oscpu` (e.g. "arm64", "amd64", "x86_64") against the host
// CPU ISA. Empty values or unrecognized tokens stay fail-open so future Steam
// keys never drop playable depots.
constexpr bool OsCpuAllowsHost(std::string_view osCpu, bool hostIsArm, bool hostIs64Bit) noexcept {
    const std::string_view trimmed = TrimAsciiView(osCpu);
    if (trimmed.empty())
        return true;
    bool sawKnownToken = false;
    std::size_t begin = 0;
    while (begin < trimmed.size()) {
        std::size_t end = trimmed.find(',', begin);
        if (end == std::string_view::npos)
            end = trimmed.size();
        const std::string_view token = TrimAsciiView(trimmed.substr(begin, end - begin));
        if (!token.empty()) {
            if (IsArmCpuToken(token)) {
                sawKnownToken = true;
                if (hostIsArm)
                    return true;
            } else if (IsX86OrX64CpuToken(token)) {
                sawKnownToken = true;
                const bool requires64 = EqualsAsciiIgnoreCase(token, "x64") || EqualsAsciiIgnoreCase(token, "x86_64") ||
                                        EqualsAsciiIgnoreCase(token, "amd64");
                if (!hostIsArm && (!requires64 || hostIs64Bit))
                    return true;
            }
        }
        begin = end + 1;
    }
    return !sawKnownToken;
}

// AppInfo config attributes for one depot (`depots/<id>/config/*` plus
// `depots/<id>/dlcappid`). Absent or unreadable keys stay empty/zero and never
// restrict a depot on missing evidence.
struct DepotHostConfig {
    std::string_view osList;
    std::string_view osArch;
    std::string_view osCpu;
    std::string_view steamDeck;
    std::string_view realm;
    std::string_view lowViolence;
    std::string_view language;
    steam::AppId dlcAppId = 0;
    // True when Steam already holds an active license for `dlcAppId`, so its
    // omission from a non-empty Steam plan reflects a disabled DLC toggle.
    bool dlcLicensedBySteam = false;
    // True when `localconfig.vdf` `UserAppConfig/<app>` explicitly lists
    // `dlcAppId` under `DisabledDLC`. Applies even when Steam returned 0 own
    // rows or Package 0 has not settled yet.
    bool dlcDisabledByUser = false;
};

// Host and plan-pass context used to decide whether a candidate depot belongs
// in the plan on this machine.
struct HostFilterContext {
    std::string_view hostOs = "windows";
    std::string_view hostRealm = "steamglobal";
    std::string_view steamLanguage;
    std::string_view windowsLanguage;
    bool hostIs64Bit = true;
    bool hostIsArm = false;
    bool hostIsSteamDeck = false;
    bool hostAllowLowViolence = false;
    // True when at least one depot in Steam's already-planned rows or in the
    // candidate refill rows declares `osarch="64"`. A 32-bit-only legacy app
    // has no 64-bit sibling, so its "32" depot stays valid on x64 Windows.
    bool has64BitDepot = false;
    // True when Steam already returned >= 1 own row for an app: Steam already
    // evaluated DLC toggles for every DLC it licenses, so licensed DLC depots
    // omitted from Steam's plan must not be forced back in (neither during a
    // fresh install nor when uninstalling a disabled DLC from an installed app).
    bool dropUnplannedDlcDepots = false;
    // True when Steam already returned >= 1 own row for a not-installed app:
    // Steam already selected the client's configured language depot, so extra
    // `config/language` depots in the `.lua` must not be forced in.
    bool dropUnplannedLanguageDepots = false;
    // True when Steam returned 0 own rows for a not-installed app: keep only
    // depots matching Steam/Windows language (or English fallback if neither
    // matches any host-compatible candidate depot). Never set for ACF installs.
    bool filterLanguageByHost = false;
    // Set when `filterLanguageByHost` is active and no host-compatible depot
    // matched `steamLanguage` or `windowsLanguage`.
    bool useEnglishLanguageFallback = false;
};

enum class DepotRejectReason {
    Keep,
    WrongOs,
    WrongArch,
    WrongCpu,
    SteamDeckOnly,
    WrongRealm,
    LowViolence,
    DisabledDlc,
    UnplannedDlc,
    UnplannedLanguage,
    WrongLanguage,
};

constexpr const char* DepotRejectReasonText(DepotRejectReason reason) noexcept {
    switch (reason) {
    case DepotRejectReason::Keep:
        return "keep";
    case DepotRejectReason::WrongOs:
        return "wrong_os";
    case DepotRejectReason::WrongArch:
        return "wrong_arch";
    case DepotRejectReason::WrongCpu:
        return "wrong_cpu";
    case DepotRejectReason::SteamDeckOnly:
        return "steamdeck_only";
    case DepotRejectReason::WrongRealm:
        return "wrong_realm";
    case DepotRejectReason::LowViolence:
        return "low_violence";
    case DepotRejectReason::DisabledDlc:
        return "disabled_dlc";
    case DepotRejectReason::UnplannedDlc:
        return "unplanned_dlc";
    case DepotRejectReason::UnplannedLanguage:
        return "unplanned_language";
    case DepotRejectReason::WrongLanguage:
        return "wrong_language";
    }
    return "unknown";
}

// Maps a Windows BCP-47 UI locale (e.g. "it-IT", "pt-BR", "zh-Hans-CN",
// "es-419") to Steam's `config/language` token, or "" when unrecognized.
constexpr std::string_view MapWindowsLocaleToSteamLanguage(std::string_view locale) noexcept {
    const std::string_view trimmed = TrimAsciiView(locale);
    if (trimmed.empty())
        return {};

    // Normalize separators locally so "ja_JP" and "ja-JP" match identically.
    auto splitNext = [&](std::size_t& pos) -> std::string_view {
        while (pos < trimmed.size() && (trimmed[pos] == '-' || trimmed[pos] == '_'))
            ++pos;
        const std::size_t start = pos;
        while (pos < trimmed.size() && trimmed[pos] != '-' && trimmed[pos] != '_')
            ++pos;
        return trimmed.substr(start, pos - start);
    };

    std::size_t cursor = 0;
    const std::string_view primary = splitNext(cursor);
    const std::string_view sub1 = splitNext(cursor);
    const std::string_view sub2 = splitNext(cursor);

    if (EqualsAsciiIgnoreCase(primary, "zh")) {
        if (EqualsAsciiIgnoreCase(sub1, "hant") || EqualsAsciiIgnoreCase(sub1, "tw") ||
            EqualsAsciiIgnoreCase(sub1, "hk") || EqualsAsciiIgnoreCase(sub1, "mo") ||
            EqualsAsciiIgnoreCase(sub2, "tw") || EqualsAsciiIgnoreCase(sub2, "hk") ||
            EqualsAsciiIgnoreCase(sub2, "mo")) {
            return "tchinese";
        }
        return "schinese";
    }
    if (EqualsAsciiIgnoreCase(primary, "pt")) {
        return (EqualsAsciiIgnoreCase(sub1, "br") || EqualsAsciiIgnoreCase(sub2, "br")) ? "brazilian" : "portuguese";
    }
    if (EqualsAsciiIgnoreCase(primary, "es")) {
        constexpr std::string_view kLatamRegions[] = {"419", "mx", "ar", "cl", "co", "pe", "ve", "uy", "ec", "gt"};
        for (const auto region : kLatamRegions) {
            if (EqualsAsciiIgnoreCase(sub1, region) || EqualsAsciiIgnoreCase(sub2, region))
                return "latam";
        }
        return "spanish";
    }
    if (EqualsAsciiIgnoreCase(primary, "nb") || EqualsAsciiIgnoreCase(primary, "nn"))
        return "norwegian";

    struct PrimaryMap {
        std::string_view bcp;
        std::string_view steam;
    };
    constexpr PrimaryMap kTable[] = {
        {"ar", "arabic"},     {"bg", "bulgarian"}, {"cs", "czech"},     {"da", "danish"},     {"de", "german"},
        {"el", "greek"},      {"en", "english"},   {"fi", "finnish"},   {"fr", "french"},     {"hu", "hungarian"},
        {"id", "indonesian"}, {"it", "italian"},   {"ja", "japanese"},  {"ko", "koreana"},    {"nl", "dutch"},
        {"no", "norwegian"},  {"pl", "polish"},    {"ro", "romanian"},  {"ru", "russian"},    {"sv", "swedish"},
        {"th", "thai"},       {"tr", "turkish"},   {"uk", "ukrainian"}, {"vi", "vietnamese"},
    };
    for (const auto& entry : kTable) {
        if (EqualsAsciiIgnoreCase(primary, entry.bcp))
            return entry.steam;
    }
    return {};
}

constexpr DepotRejectReason CheckNonLanguageEligibility(const DepotHostConfig& depot,
                                                        const HostFilterContext& host) noexcept {
    if (!OsListAllowsHost(depot.osList, host.hostOs))
        return DepotRejectReason::WrongOs;
    if (!RealmAllowsHost(depot.realm, host.hostRealm))
        return DepotRejectReason::WrongRealm;
    if (!host.hostAllowLowViolence && IsTruthyConfigFlag(depot.lowViolence))
        return DepotRejectReason::LowViolence;
    if (!host.hostIsSteamDeck && IsTruthyConfigFlag(depot.steamDeck))
        return DepotRejectReason::SteamDeckOnly;
    if (!OsCpuAllowsHost(depot.osCpu, host.hostIsArm, host.hostIs64Bit))
        return DepotRejectReason::WrongCpu;
    if (host.hostIs64Bit) {
        if (host.has64BitDepot && Is32BitArch(depot.osArch))
            return DepotRejectReason::WrongArch;
    } else if (Is64BitArch(depot.osArch)) {
        return DepotRejectReason::WrongArch;
    }
    return DepotRejectReason::Keep;
}

constexpr bool LanguageMatchesConfigured(std::string_view depotLang, std::string_view configuredLang) noexcept {
    const std::string_view cfg = TrimAsciiView(configuredLang);
    return !cfg.empty() && ListAllowsValue(depotLang, cfg);
}

// True when at least one host-compatible candidate depot matches either the
// Steam client language or the Windows UI language.
inline bool HasPreferredLanguageDepot(const std::vector<DepotHostConfig>& candidates,
                                      const HostFilterContext& host) noexcept {
    const bool hasSteam = !TrimAsciiView(host.steamLanguage).empty();
    const bool hasWindows = !TrimAsciiView(host.windowsLanguage).empty();
    if (!hasSteam && !hasWindows)
        return false;
    for (const DepotHostConfig& depot : candidates) {
        if (CheckNonLanguageEligibility(depot, host) != DepotRejectReason::Keep)
            continue;
        if (TrimAsciiView(depot.language).empty())
            continue;
        if (LanguageMatchesConfigured(depot.language, host.steamLanguage) ||
            LanguageMatchesConfigured(depot.language, host.windowsLanguage)) {
            return true;
        }
    }
    return false;
}

// True when Steam already has an active license for `dlcAppId`: genuine Valve
// ownership, a real Steam Family share, or a configured Package-0 entry once
// Package 0 has been published with no queued hot-reload work, deferred
// refresh, or pending license rebuild. Missing or self-referential ids stay
// fail-open (false) so unlicensed or non-DLC depots are never dropped.
constexpr bool IsDlcLicensedBySteam(steam::AppId parentApp, steam::AppId dlcAppId, bool dlcOwned,
                                    bool dlcRealFamilyShare, bool dlcConfigured, bool package0Settled) noexcept {
    if (dlcAppId == 0 || dlcAppId == parentApp)
        return false;
    if (dlcOwned || dlcRealFamilyShare)
        return true;
    return dlcConfigured && package0Settled;
}

// Evaluates whether a candidate depot applies to this host given its AppInfo
// config and the surrounding plan context.
constexpr DepotRejectReason CheckDepotEligibility(const DepotHostConfig& depot,
                                                  const HostFilterContext& host) noexcept {
    const DepotRejectReason baseReason = CheckNonLanguageEligibility(depot, host);
    if (baseReason != DepotRejectReason::Keep)
        return baseReason;

    if (depot.dlcAppId != 0 && depot.dlcDisabledByUser)
        return DepotRejectReason::DisabledDlc;

    if (host.dropUnplannedDlcDepots && depot.dlcAppId != 0 && depot.dlcLicensedBySteam)
        return DepotRejectReason::UnplannedDlc;

    const std::string_view lang = TrimAsciiView(depot.language);
    if (lang.empty())
        return DepotRejectReason::Keep;

    if (host.dropUnplannedLanguageDepots)
        return DepotRejectReason::UnplannedLanguage;

    if (host.filterLanguageByHost) {
        const bool matchSteam = LanguageMatchesConfigured(lang, host.steamLanguage);
        const bool matchWindows = LanguageMatchesConfigured(lang, host.windowsLanguage);
        const bool matchFallback = host.useEnglishLanguageFallback && ListAllowsValue(lang, "english");
        if (!matchSteam && !matchWindows && !matchFallback)
            return DepotRejectReason::WrongLanguage;
    }
    return DepotRejectReason::Keep;
}

// Whether a pinned depot Steam answered with as an installed-only row has to
// become a target row.
//
// Steam carries a depot that is already on disk over as a row flagged
// `notNewTarget`, and its update job compares target rows only: a plan whose own
// depots are all installed-only makes every pin change a zero-file update that
// still mounts and records the pinned gid as installed. A pin that names a gid
// the appmanifest does not is that target, so the flag is cleared. A pin that is
// already installed, and a depot the appmanifest does not record, leave the row
// the way Steam shaped it.
constexpr bool PromotePinnedTarget(std::uint64_t pinnedGid, std::uint64_t recordedGid, bool notNewTarget) {
    return notNewTarget && pinnedGid != 0 && recordedGid != 0 && pinnedGid != recordedGid;
}

// The rows to append to a plan Steam answered with, given the depots the `.lua`
// names for the app and the depot ids Steam already planned.
//
// Current builds answer with few or no own rows for a managed app whose content
// the client does not license; the plan is what the install dialog sizes and what
// the downloader walks, so an app that is planned empty reports 0 B and
// "installs" nothing. The `.lua` names the app's depots, so they fill it.
//
// Skipped: the app itself (not content), depots without a gid (no manifest to
// install), and depots Steam already planned (its row carries the branch gid,
// and a second row would download the depot twice). Repeats keep the first pin,
// and the result is ordered by depot id so a plan built twice is identical.
inline std::vector<PinnedDepot> SelectRefillRows(steam::AppId app, const std::vector<steam::AppId>& planned,
                                                 const std::vector<PinnedDepot>& pinned) {
    std::unordered_set<steam::AppId> plannedIds(planned.begin(), planned.end());
    plannedIds.insert(app);

    std::unordered_set<steam::AppId> seen;
    std::vector<PinnedDepot> rows;
    rows.reserve(pinned.size());
    for (const PinnedDepot& depot : pinned) {
        if (depot.depotId == 0 || depot.gid == 0)
            continue;
        if (plannedIds.count(depot.depotId) || !seen.insert(depot.depotId).second)
            continue;
        rows.push_back(depot);
    }
    std::sort(rows.begin(), rows.end(),
              [](const PinnedDepot& a, const PinnedDepot& b) { return a.depotId < b.depotId; });
    return rows;
}

// A depot the app's own appmanifest records as installed: the content Steam
// accounts for on disk.
struct RecordedDepot {
    steam::AppId depotId = 0;
    std::uint64_t gid = 0;
    std::uint64_t size = 0;
};

// The rows an installed app's plan is missing: every depot its ACF records and
// Steam's answer left out, at the build the `.lua` selects.
//
// The ACF lists what the client installed, so a depot it names has content on
// disk and leaving it out of the plan makes Steam remove the depot and delete
// its files. A managed package-0 app answers with no own rows even straight
// after its own commit wrote that file, which is exactly when this runs.
//
// A pin's gid and size win over the recorded ones: the `.lua` selects the build
// the user picked, and the recorded values are the fallback for an unpinned
// depot or an AppInfo that is mid-swap. Skipped: the app itself (not content),
// rows Steam already planned (its row carries the branch gid, and a second row
// would download the depot twice), repeats, and entries without a gid (nothing
// to install). Ordered by depot id so a plan built twice is identical.
inline std::vector<PinnedDepot> SelectRecordedRows(steam::AppId app, const std::vector<steam::AppId>& planned,
                                                   const std::vector<PinnedDepot>& pinned,
                                                   const std::vector<RecordedDepot>& recorded) {
    std::unordered_set<steam::AppId> plannedIds(planned.begin(), planned.end());
    plannedIds.insert(app);

    std::unordered_map<steam::AppId, const PinnedDepot*> byDepot;
    for (const PinnedDepot& pin : pinned) {
        if (pin.depotId != 0)
            byDepot.emplace(pin.depotId, &pin); // a repeated pin keeps the first
    }

    std::unordered_set<steam::AppId> seen;
    std::vector<PinnedDepot> rows;
    rows.reserve(recorded.size());
    for (const RecordedDepot& entry : recorded) {
        if (entry.depotId == 0 || plannedIds.count(entry.depotId) || !seen.insert(entry.depotId).second)
            continue;
        PinnedDepot row{entry.depotId, entry.gid, entry.size};
        if (const auto found = byDepot.find(entry.depotId); found != byDepot.end()) {
            const PinnedDepot& pin = *found->second;
            if (pin.gid != 0)
                row.gid = pin.gid;
            if (pin.size > 0)
                row.size = pin.size;
        }
        if (row.gid == 0)
            continue;
        rows.push_back(row);
    }
    std::sort(rows.begin(), rows.end(),
              [](const PinnedDepot& a, const PinnedDepot& b) { return a.depotId < b.depotId; });
    return rows;
}

// The gid an installed row has to be planned at when the `.lua` leaves its
// depot unpinned, or 0 when the row stays as it is.
//
// Steam carries an unowned depot on disk over as an installed-only row
// (`notNewTarget`) at the ACF's recorded gid instead of resolving AppInfo: an
// app whose `.lua` pins are released would otherwise compare the installed gid
// with itself and never offer the update. An unpinned installed-only row whose
// recorded gid differs from AppInfo's public gid moves to `publicGid`; a
// non-installed-only row (`!notNewTarget`, e.g. a branch build Steam resolved
// itself), a row whose gid differs from `recordedGid`, a locked depot
// (`pinned`), or a missing/unchanged public gid stay untouched.
constexpr std::uint64_t PublicTargetFor(std::uint64_t rowGid, std::uint64_t recordedGid, std::uint64_t publicGid,
                                        bool notNewTarget, bool pinned) noexcept {
    if (pinned || rowGid != recordedGid)
        return 0;
    return PromotePinnedTarget(publicGid, recordedGid, notNewTarget) ? publicGid : 0;
}

// ---------------------------------------------------------------------------
// Room for those rows.
//
// A plan is a CUtlVector of 32-byte DepotEntry rows, but the grow helper the
// pattern table names is the uint32 instantiation: its copy loop shifts by two
// (`shl rdx, 2`) and it hands the allocator `mov r9d, 4`, so it reserves four
// bytes per requested element whatever the vector holds. Asking it for N rows
// reserves N bytes per row and the append writes 32 - past the block, which
// surfaces later, somewhere else. A request is therefore expressed in the
// helper's unit and checked in bytes.
// ---------------------------------------------------------------------------
constexpr std::uint32_t kGrowElementBytes = 4;
constexpr std::uint32_t kPlanRowBytes = 0x20;

constexpr std::uint32_t GrowSlotsFor(std::uint32_t rows) { return rows * (kPlanRowBytes / kGrowElementBytes); }

// True when `slots` uint32 elements hold `rows` plan rows.
constexpr bool GrowCoversRows(std::uint32_t slots, std::uint32_t rows) {
    return slots * kGrowElementBytes >= rows * kPlanRowBytes;
}

// Where the rows a lost plan is refilled from come from.
enum class RefillSource {
    // Nothing to put back: no `.lua` depot to plan, no ACF record to restore,
    // or a real family share whose plan is Steam's own answer.
    None,
    // A not-installed app: the `.lua` pins describe its content.
    Pins,
    // An installed app: the depots its appmanifest records are what is on disk.
    Recorded,
};

// Whether the plan needs rows, and from where.
//
// A not-installed app has no record of its content, and the plan is the only
// thing that can size the install dialog, so its depots come from the `.lua`
// pins. An installed app is restored from its own appmanifest instead: the file
// records every depot whose content is on disk, each language pack included,
// while the `.lua` lists every depot the store has. Filling an installed app's
// plan from the `.lua` would mark each language pack as content that must exist
// and the client would download the difference; filling it from the ACF keeps
// exactly what is there.
constexpr RefillSource DecideRefill(bool installed, std::uint32_t pinnedRows, bool realFamilyShare) {
    // A real family share is licensed by Steam: its answer already plans what
    // the account may use, and a row added here would claim content it does not.
    if (realFamilyShare)
        return RefillSource::None;
    if (installed)
        return RefillSource::Recorded;
    return pinnedRows > 0 ? RefillSource::Pins : RefillSource::None;
}

// AppInfo answers a manifest's gid and size as a decimal string. A result that
// does not parse is no value at all, never a truncated number that would size the
// install wrong.
inline std::uint64_t ParseSize(const char* text, std::size_t len) {
    std::uint64_t value = 0;
    for (std::size_t i = 0; i < len; ++i) {
        const char c = text[i];
        if (c < '0' || c > '9')
            break;
        value = value * 10 + static_cast<std::uint64_t>(c - '0');
    }
    return value;
}

// Parses a strict decimal Steam AppId from an AppInfo string (such as
// `depots/<id>/dlcappid`), returning 0 on empty, non-numeric, or overflowing
// input so malformed metadata never drops content.
constexpr steam::AppId ParseAppId(std::string_view text) noexcept {
    const std::string_view trimmed = TrimAsciiView(text);
    if (trimmed.empty())
        return 0;
    std::uint64_t value = 0;
    for (const char c : trimmed) {
        if (c < '0' || c > '9')
            return 0;
        value = value * 10 + static_cast<std::uint64_t>(c - '0');
        if (value > 0xFFFFFFFFull)
            return 0;
    }
    return static_cast<steam::AppId>(value);
}

// Per-app user configuration persisted by Steam in
// `userdata/<accountId>/config/localconfig.vdf` under `UserAppConfig/<appId>`
// as a hex-encoded binary KeyValues blob (`internal/DisabledDLC`,
// `internal/language`).
struct UserAppConfig {
    std::unordered_set<steam::AppId> disabledDlcs;
    std::string language;

    bool IsDlcDisabled(steam::AppId dlcAppId) const noexcept {
        return dlcAppId != 0 && disabledDlcs.find(dlcAppId) != disabledDlcs.end();
    }
};

namespace detail {

constexpr int HexNibble(char c) noexcept {
    if (c >= '0' && c <= '9')
        return c - '0';
    if (c >= 'a' && c <= 'f')
        return 10 + (c - 'a');
    if (c >= 'A' && c <= 'F')
        return 10 + (c - 'A');
    return -1;
}

inline void ParseDisabledDlcList(std::string_view text, std::unordered_set<steam::AppId>& out) {
    std::size_t pos = 0;
    while (pos < text.size()) {
        while (pos < text.size() && (text[pos] == ',' || text[pos] == ';' || text[pos] == ' ' || text[pos] == '\t' ||
                                     text[pos] == '\r' || text[pos] == '\n')) {
            ++pos;
        }
        const std::size_t start = pos;
        while (pos < text.size() && text[pos] != ',' && text[pos] != ';' && text[pos] != ' ' && text[pos] != '\t' &&
               text[pos] != '\r' && text[pos] != '\n') {
            ++pos;
        }
        if (pos > start) {
            if (const steam::AppId id = ParseAppId(text.substr(start, pos - start)); id != 0)
                out.insert(id);
        }
    }
}

inline bool ReadCString(const std::vector<std::uint8_t>& bytes, std::size_t& pos, std::string_view& out) noexcept {
    const std::size_t start = pos;
    while (pos < bytes.size() && bytes[pos] != 0)
        ++pos;
    if (pos >= bytes.size())
        return false;
    out = std::string_view(reinterpret_cast<const char*>(bytes.data() + start), pos - start);
    ++pos; // consume NUL
    return true;
}

inline bool WalkBinaryVdfSection(const std::vector<std::uint8_t>& bytes, std::size_t& pos, int depth,
                                 bool inDisabledDlcSection, UserAppConfig& out) {
    constexpr int kMaxDepth = 16;
    if (depth > kMaxDepth)
        return false;

    while (pos < bytes.size()) {
        const std::uint8_t type = bytes[pos++];
        if (type == 0x08) // TYPE_END
            return true;

        std::string_view key;
        if (!ReadCString(bytes, pos, key))
            return false;

        switch (type) {
        case 0x00: { // TYPE_NONE (subsection)
            const bool childDisabled = inDisabledDlcSection || EqualsAsciiIgnoreCase(key, "DisabledDLC");
            if (!WalkBinaryVdfSection(bytes, pos, depth + 1, childDisabled, out))
                return false;
            break;
        }
        case 0x01: { // TYPE_STRING
            std::string_view val;
            if (!ReadCString(bytes, pos, val))
                return false;
            if (inDisabledDlcSection) {
                if (IsTruthyConfigFlag(val)) {
                    if (const steam::AppId id = ParseAppId(key); id != 0)
                        out.disabledDlcs.insert(id);
                }
            } else if (EqualsAsciiIgnoreCase(key, "DisabledDLC")) {
                ParseDisabledDlcList(val, out.disabledDlcs);
            } else if (EqualsAsciiIgnoreCase(key, "language")) {
                const std::string_view trimmed = TrimAsciiView(val);
                out.language.clear();
                out.language.reserve(trimmed.size());
                for (const char c : trimmed)
                    out.language.push_back(FoldAscii(c));
            }
            break;
        }
        case 0x02: { // TYPE_INT
            if (bytes.size() - pos < 4)
                return false;
            const std::uint32_t v =
                static_cast<std::uint32_t>(bytes[pos]) | (static_cast<std::uint32_t>(bytes[pos + 1]) << 8) |
                (static_cast<std::uint32_t>(bytes[pos + 2]) << 16) | (static_cast<std::uint32_t>(bytes[pos + 3]) << 24);
            pos += 4;
            if (inDisabledDlcSection && v != 0) {
                if (const steam::AppId id = ParseAppId(key); id != 0)
                    out.disabledDlcs.insert(id);
            }
            break;
        }
        case 0x03: // TYPE_FLOAT
        case 0x04: // TYPE_PTR
        case 0x06: // TYPE_COLOR
            if (bytes.size() - pos < 4)
                return false;
            pos += 4;
            break;
        case 0x05: { // TYPE_WSTRING (UTF-16LE NUL-terminated)
            bool foundEnd = false;
            while (bytes.size() - pos >= 2) {
                const std::uint16_t ch =
                    static_cast<std::uint16_t>(bytes[pos]) | (static_cast<std::uint16_t>(bytes[pos + 1]) << 8);
                pos += 2;
                if (ch == 0) {
                    foundEnd = true;
                    break;
                }
            }
            if (!foundEnd)
                return false;
            break;
        }
        case 0x07: // TYPE_UINT64
        case 0x0A: // TYPE_INT64
            if (bytes.size() - pos < 8)
                return false;
            pos += 8;
            break;
        default:
            return false;
        }
    }
    return false;
}

} // namespace detail

// Decodes a hex-encoded binary KeyValues blob from `localconfig.vdf`'s
// `UserAppConfig/<appId>` entry. Malformed or truncated input returns an empty
// config (fail-open).
inline UserAppConfig ParseUserAppConfigHex(std::string_view hex) {
    const std::string_view trimmed = TrimAsciiView(hex);
    if (trimmed.empty() || (trimmed.size() & 1u) != 0)
        return {};
    std::vector<std::uint8_t> bytes;
    bytes.reserve(trimmed.size() / 2);
    for (std::size_t i = 0; i < trimmed.size(); i += 2) {
        const int hi = detail::HexNibble(trimmed[i]);
        const int lo = detail::HexNibble(trimmed[i + 1]);
        if (hi < 0 || lo < 0)
            return {};
        bytes.push_back(static_cast<std::uint8_t>((hi << 4) | lo));
    }

    UserAppConfig cfg;
    std::size_t pos = 0;
    if (!detail::WalkBinaryVdfSection(bytes, pos, 0, false, cfg))
        return {};
    return cfg;
}

// Scans `UserAppConfig` in a `localconfig.vdf` text document and decodes its
// binary KeyValues payloads. When `targetAppId != 0`, stops as soon as that
// entry is found and returns only that app's config.
inline std::unordered_map<steam::AppId, UserAppConfig>
ScanUserAppConfigsFromLocalConfig(std::string_view localConfigText, steam::AppId targetAppId) {
    std::unordered_map<steam::AppId, UserAppConfig> configs;
    if (localConfigText.empty())
        return configs;

    int depth = 0;
    bool pendingUserAppConfig = false;
    int userAppConfigDepth = -1;
    std::size_t lineStart = 0;
    while (lineStart <= localConfigText.size()) {
        std::size_t lineEnd = localConfigText.find('\n', lineStart);
        if (lineEnd == std::string_view::npos)
            lineEnd = localConfigText.size();
        std::string line(localConfigText.substr(lineStart, lineEnd - lineStart));
        if (!line.empty() && line.back() == '\r')
            line.pop_back();

        std::string key;
        std::string value;
        const vdf::LineKind kind = vdf::ParseLine(line, key, value);
        if (kind == vdf::LineKind::SectionKey) {
            pendingUserAppConfig = (userAppConfigDepth < 0 && EqualsAsciiIgnoreCase(key, "UserAppConfig"));
        } else if (kind == vdf::LineKind::KeyValue) {
            pendingUserAppConfig = false;
            if (userAppConfigDepth >= 0 && depth == userAppConfigDepth) {
                const steam::AppId id = ParseAppId(key);
                if (id != 0 && (targetAppId == 0 || id == targetAppId)) {
                    configs.insert_or_assign(id, ParseUserAppConfigHex(value));
                    if (targetAppId != 0)
                        return configs;
                }
            }
        } else {
            std::size_t bracePos = 0;
            char brace = '\0';
            if (vdf::FindUnquotedBrace(line, bracePos, brace)) {
                if (brace == '{') {
                    ++depth;
                    if (pendingUserAppConfig) {
                        userAppConfigDepth = depth;
                        pendingUserAppConfig = false;
                    }
                } else if (brace == '}') {
                    if (depth == userAppConfigDepth)
                        return configs; // left UserAppConfig section
                    if (depth > 0)
                        --depth;
                    pendingUserAppConfig = false;
                }
            }
        }

        if (lineEnd == localConfigText.size())
            break;
        lineStart = lineEnd + 1;
    }
    return configs;
}

// Extracts every `UserAppConfig/<appId>` entry from a `localconfig.vdf` text
// document. Missing sections or malformed entries are skipped.
inline std::unordered_map<steam::AppId, UserAppConfig>
ExtractAllUserAppConfigsFromLocalConfig(std::string_view localConfigText) {
    return ScanUserAppConfigsFromLocalConfig(localConfigText, 0);
}

// Extracts `UserAppConfig/<appId>` from a `localconfig.vdf` text document and
// decodes its binary KeyValues payload. Missing sections or malformed entries
// return an empty config.
inline UserAppConfig ExtractUserAppConfigFromLocalConfig(std::string_view localConfigText, steam::AppId appId) {
    if (localConfigText.empty() || appId == 0)
        return {};
    auto configs = ScanUserAppConfigsFromLocalConfig(localConfigText, appId);
    const auto it = configs.find(appId);
    return it != configs.end() ? std::move(it->second) : UserAppConfig{};
}

} // namespace ac::hooks::steamclient::policy
