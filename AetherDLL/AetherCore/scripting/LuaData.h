#pragma once

#include <cstdint>
#include <map>
#include <optional>
#include <string>
#include <unordered_map>
#include <unordered_set>
#include <vector>

#include "core/AetherCoreState.h"
#include "core/SteamTypes.h"

// ---------------------------------------------------------------------------
// Thread-safe access layer over the Lua-provided data in AetherCoreState.
//
// Steam worker threads READ this data from hooks while the hot-reload watcher
// thread WRITES it. Every accessor here takes the appropriate lock on
// g_state.lua.mutex, so callers never touch the raw maps and the locking
// discipline lives in one place.
//
// Read accessors take a shared lock; mutators take a unique lock. Reads return
// copies (ids, tokens, short hex strings, and the pin snapshots, which are
// nested maps consumed as a whole) so no reference can outlive the lock.
// ---------------------------------------------------------------------------
namespace ac::luadata {

// One manifest pin as a .lua file states it: the depot and the manifest id the
// script asks Steam to install for it. Declared in this layer's own terms so
// LuaData never includes the SteamUI headers that consume the same rows.
struct PinnedDepot {
    steam::AppId depot;
    std::uint64_t gid;
};

// ---- Reads (shared lock) ---------------------------------------------------

// True when appId is configured by a script, not genuinely owned, and not a
// real Steam Family share. This is the gate for every spoofing decision
// (licence, depot keys, ownership, the achievement page). A real share is
// Valve's to answer; the cosmetic owner banner is not a share, so it stays here.
bool HasDepot(steam::AppId appId);

// True when appId is configured at all (ignores the owned flag).
bool IsConfigured(steam::AppId appId);

// True when appId is a numeric .lua filename root (not a companion DLC/depot).
bool IsLibraryApp(steam::AppId appId);

// True when CheckAppOwnership has observed a genuine non-family-shared license for appId.
bool IsOwned(steam::AppId appId);

// True when appId is drawn as a family app: a real Steam Family licence or
// Aether's own cosmetic owner banner. Display only - see IsRealFamilyShare.
bool IsFamilyShared(steam::AppId appId);

// True when appId carries a real Steam Family licence (Valve answers for it),
// false for the cosmetic banner. This is the behavioural read: HasDepot, the
// cloud gate and the achievement page all key on it.
bool IsRealFamilyShare(steam::AppId appId);

// True when Steam did not provide appId and Aether already answered as owned.
bool IsSpoofed(steam::AppId appId);

// True while a library root is stripped from Package 0 awaiting Steam's
// unmasked ownership answer.
bool IsUnmaskPending(steam::AppId appId);

// True when a library root already completed one Package-0 unmask probe and
// turned out unowned (re-classified as spoofed).
bool IsUnmaskProbed(steam::AppId appId);

// Real family lender captured on the first family answer, or 0.
std::uint32_t FamilyLender(steam::AppId appId);

// True when appId's family share came solely from FamilyLenders rather than
// Steam's CheckAppOwnership flags, and is therefore eligible for reconciliation.
bool IsMapDerivedFamilyShare(steam::AppId appId);

// Snapshot of every appId currently marked as a map-derived family share.
std::vector<steam::AppId> MapDerivedFamilyAppIds();

// Hex depot key for a depot, or nullopt if none/empty.
std::optional<std::string> DepotKeyHex(steam::AppId depotId);

// Retired hex depot key kept for Steam's Reconfiguring teardown after a .lua
// drops a depot. Only consulted as a fallback when Steam's own lookup fails.
std::optional<std::string> RetiredDepotKeyHex(steam::AppId depotId);

// Snapshot of all currently retired depot keys (for persistence and diagnostics).
std::unordered_map<steam::AppId, std::string> RetiredDepotKeysSnapshot();

// Access token for an app, or 0 if none.
std::uint64_t AccessToken(steam::AppId appId);

// Manifest override for a depot, or nullopt.
std::optional<ManifestOverride> ManifestOverrideFor(std::uint64_t depotId);

bool HasManifestOverrides();

// Snapshot of every configured depot id.
std::vector<steam::AppId> AllDepotIds();

// App id plus every depot contributed by the .lua file(s) that advertise it.
// Used to add one app to package 0 on demand, after Steam classified it.
std::vector<steam::AppId> IdsForApp(steam::AppId appId);

// Every id package 0 must carry for Steam to see a .lua app at all: the
// configured set, classified or not. Steam lists an app only when a license
// mentions it and asks for ownership only for apps it lists, so seeding after
// classification can never reach a freshly published .lua. Classification
// keys on existInPackageNums > 1 (OwnershipDecision), which the synthetic row
// alone cannot satisfy, and the family lender is resolved before that
// decision, so a pre-seeded shared app still keeps its banner.
std::vector<steam::AppId> SeedPackage0Ids();

// Snapshot of numeric .lua filename roots: the population for per-app PICS
// requests and name lookups. Membership does not come from here (it comes from
// the package-0 license).
std::vector<steam::AppId> LibraryAppIds();

// Map of lua file path -> the app ids that file contributes (depots from
// addappid lines plus the numeric filename root, deduped). Used by the
// ownership unlock summary to report per-file "Unlocked all / Not unlocked".
std::unordered_map<std::string, std::vector<steam::AppId>> ConfiguredIdsByFile();

// Manifest pins one .lua file contributes, keyed by every library root that
// file advertises: a pin names a depot, not an app, so the same rows belong to
// each root of the file. A root with no pin still answers, with an empty row
// list: the reload diff needs the app itself, because a `.lua` whose
// `setManifestid` lines are commented out has no pin to compare and the client
// still has to build its card. A path the store no longer holds (removed,
// rejected or not yet parsed) answers empty, which is how a diff around a
// reload observes the file going away.
//
// Ordered map on purpose: the caller compares two snapshots taken at different
// times and the row order must come from the depot, never from a hash table.
std::map<steam::AppId, std::vector<PinnedDepot>> PinsByLibraryAppForFile(const std::string& path);

std::size_t LoadedFileCount();
std::size_t ConfiguredDepotCount();
// Population sizes for the status snapshot. A configured id is not a managed
// one: it only becomes managed once CheckAppOwnership classified it.
// `owned`, `spoofed` and `family_shared` (real shares) are mutually exclusive;
// a listed banner app is in none of them and is counted by BannerFamilyCount
// alone, so the four counters partition the classified ids. An id in none of
// them is configured but not classified yet (Steam never asked).
std::size_t OwnedCount();
std::size_t SpoofedCount();
std::size_t FamilySharedCount();
// Listed in [library] owner_banner_apps: the family bit is Aether's stamp, so
// HasDepot still provides the app. Counted apart from FamilySharedCount.
std::size_t BannerFamilyCount();
// Number of numeric-filename roots, i.e. the apps that belong in the library.
// Depots recorded by addappid are not library entries.
std::size_t LibraryAppCount();
std::size_t AccessTokenCount();
std::size_t ManifestOverrideCount();
std::string EticketUrl();

// ---- Mutations (unique lock) ----------------------------------------------

// Flags appId as genuinely owned so HasDepot stops spoofing it.
void MarkOwned(steam::AppId appId);

// Flags appId as family-shared. A real licence also stops HasDepot spoofing it
// and lets cloud stay enabled; the cosmetic banner (`ownBanner`) only changes
// what the client draws, so HasDepot keeps providing the app.
// `lenderAccountId` is the real owner from AppOwnership.steamId32; 0 means the
// answer did not name one. `ownBanner` marks the family bit as Aether's own
// cosmetic stamp instead of a licence. `fromSteam` records whether Steam's own
// CheckAppOwnership flags observed the share (sticky) vs FamilyLenders fallback
// (reconcilable if a stale manifest stamp clears).
void MarkFamilyShared(steam::AppId appId, std::uint32_t lenderAccountId, bool ownBanner, bool fromSteam = true);

// Clears a map-derived family share so the app returns to normal classification.
bool ClearMapFamilyShare(steam::AppId appId);

// Flags appId as spoofed: Steam did not provide it and Aether owns the answer.
void MarkSpoofed(steam::AppId appId);

// Transitions a library root into unmask-pending state and clears any premature
// spoof flag so Package-0 pruning can proceed. Returns true on the first
// transition into unmask-pending.
bool MarkUnmaskPending(steam::AppId appId);

// Parse-session bracket. Depots recorded between Begin/End are attributed to
// 'path' for ref-counting. Parsing is single-threaded (init thread, then the
// watcher thread one file at a time), so a single current-file is sufficient.
void BeginFile(const std::string& path);
void EndFile();

// Records a depot under the current file (ref-counted). An empty key never
// overwrites an existing non-empty one. Clears any stale "owned" flag so a
// re-added app re-patches correctly.
void RecordDepot(steam::AppId depotId, const std::string& hexKey);
void RecordLibraryApp(steam::AppId appId);

void SetAccessToken(steam::AppId appId, std::uint64_t token);
void SetManifestOverride(std::uint64_t depotId, ManifestOverride ov);
void SetEticketUrl(const std::string& url);

// Drops a file's depot/token/manifest contributions. Depots whose ref-count
// reaches zero are removed, queued for license removal, and their non-empty
// decryption keys are retained in retiredDepotKeys for Steam teardown.
void UnloadFile(const std::string& path);

// Loads persisted retired depot keys into memory, skipping empty values and
// depots that are already active in depotKeys.
void SeedRetiredDepotKeys(const std::unordered_map<steam::AppId, std::string>& keys);

// Drops every retired depot key whose depotId is absent from `keepDepots`.
// Returns the number of keys pruned.
std::size_t PruneRetiredDepotKeys(const std::unordered_set<steam::AppId>& keepDepots);

// Hot-reload hand-off to the license manager.
std::vector<steam::AppId> TakePendingAdditions();
std::vector<steam::AppId> TakePendingRemovals();

// Clears staged add/remove queues. Used after the initial boot scan so startup
// files do not look like hot-reload additions later.
void ClearPendingChanges();

} // namespace ac::luadata
