#include "pch.h"
#include "scripting/LuaData.h"

#include <algorithm>
#include <mutex>
#include <shared_mutex>
#include <string>
#include <unordered_set>
#include <vector>

#include "core/FamilyClassification.h"
#include "core/Logger.h"

namespace ac::luadata {
namespace {

constexpr const char* kModule = "LuaData";

using F = AetherCoreState::LuaStore::FileContributions;

// ---- Generic rebuild helpers -----------------------------------------------
// On file unload, each scalar field (non-ref-counted) must be rebuilt from the
// remaining files. The "last file wins" rule applies.
// Caller holds lua.mutex uniquely.

void RebuildScalars() {
    auto& lua = g_state.lua;
    lua.accessTokens.clear();
    lua.manifestOverrides.clear();
    lua.eticketUrl.clear();

    for (const auto& [_, c] : lua.fileContributions) {
        for (const auto& [appId, tok] : c.accessTokens)
            lua.accessTokens[appId] = tok;
        for (const auto& [depotId, ov] : c.manifestOverrides)
            lua.manifestOverrides[depotId] = ov;
        if (!c.eticketUrl.empty())
            lua.eticketUrl = c.eticketUrl;
    }
}

// ---- Ref-count helpers ------------------------------------------------------
// Dec-refs an id and, if it reaches zero, removes it from the global set and
// appends it to the pending-removals list.
// Caller holds lua.mutex uniquely.

template <typename IdSet, typename Id, typename RefCountMap>
void DecRefAndCleanup(IdSet& globalSet, RefCountMap& refCounts, const Id& id,
                      std::vector<steam::AppId>& pendingRemovals) {
    auto it = refCounts.find(id);
    if (it != refCounts.end() && --it->second == 0) {
        refCounts.erase(it);
        globalSet.erase(id);
        pendingRemovals.push_back(id);
    }
}

// Counts ids present in `ids` that are currently backed by at least one .lua file.
// Caller holds lua.mutex (shared or unique).
template <typename IdSet> std::size_t CountConfigured(const IdSet& ids) {
    const auto& lua = g_state.lua;
    std::size_t count = 0;
    for (const steam::AppId appId : ids) {
        if (lua.depotKeys.count(appId) > 0)
            ++count;
    }
    return count;
}

// Clears only per-lua spoof/cosmetic-banner flags for `id`. Genuine Steam
// ownership and real Steam Family shares belong to the account, not the .lua
// file, and must survive a reload or removal so AppOverview never mistakes a
// real licence for a retired spoof. Caller holds lua.mutex uniquely.
void ClearPerLuaFlags(steam::AppId id) {
    auto& lua = g_state.lua;
    lua.spoofedAppIds.erase(id);
    lua.unmaskPendingAppIds.erase(id);
    lua.unmaskProbedAppIds.erase(id);
    if (lua.bannerFamilyAppIds.erase(id) > 0) {
        lua.familySharedAppIds.erase(id);
        lua.mapDerivedFamilyAppIds.erase(id);
        lua.familyLenderAppIds.erase(id);
    }
}

// Appends appId and every depot from the .lua file(s) that advertise it.
// Caller holds lua.mutex (shared or unique).
void AppendIdsForApp(steam::AppId appId, std::unordered_set<steam::AppId>& out) {
    auto& lua = g_state.lua;
    if (lua.depotKeys.count(appId))
        out.insert(appId);
    for (const auto& [_, contributions] : lua.fileContributions) {
        if (!contributions.libraryApps.count(appId))
            continue;
        out.insert(appId);
        for (steam::AppId id : contributions.depots)
            out.insert(id);
    }
}

} // namespace

// ============================ Reads =========================================

bool HasDepot(steam::AppId appId) {
    std::shared_lock lock(g_state.lua.mutex);
    const auto& lua = g_state.lua;
    const familyclass::FamilyKind kind =
        familyclass::ClassifyFamily(lua.familySharedAppIds.count(appId) > 0, lua.bannerFamilyAppIds.count(appId) > 0);
    return familyclass::ProvidesApp(lua.depotKeys.count(appId) > 0, lua.ownedAppIds.count(appId) > 0, kind);
}

bool IsConfigured(steam::AppId appId) {
    std::shared_lock lock(g_state.lua.mutex);
    return g_state.lua.depotKeys.count(appId) > 0;
}

bool IsLibraryApp(steam::AppId appId) {
    std::shared_lock lock(g_state.lua.mutex);
    return g_state.lua.libraryAppIds.count(appId) > 0;
}

bool IsOwned(steam::AppId appId) {
    std::shared_lock lock(g_state.lua.mutex);
    return g_state.lua.ownedAppIds.count(appId) > 0;
}

bool IsFamilyShared(steam::AppId appId) {
    std::shared_lock lock(g_state.lua.mutex);
    return g_state.lua.familySharedAppIds.count(appId) > 0;
}

bool IsRealFamilyShare(steam::AppId appId) {
    std::shared_lock lock(g_state.lua.mutex);
    return familyclass::ClassifyFamily(g_state.lua.familySharedAppIds.count(appId) > 0,
                                       g_state.lua.bannerFamilyAppIds.count(appId) > 0) ==
           familyclass::FamilyKind::RealShare;
}

bool IsSpoofed(steam::AppId appId) {
    std::shared_lock lock(g_state.lua.mutex);
    return g_state.lua.spoofedAppIds.count(appId) > 0;
}

bool IsUnmaskPending(steam::AppId appId) {
    std::shared_lock lock(g_state.lua.mutex);
    return g_state.lua.unmaskPendingAppIds.count(appId) > 0;
}

bool IsUnmaskProbed(steam::AppId appId) {
    std::shared_lock lock(g_state.lua.mutex);
    return g_state.lua.unmaskProbedAppIds.count(appId) > 0;
}

std::uint32_t FamilyLender(steam::AppId appId) {
    std::shared_lock lock(g_state.lua.mutex);
    auto it = g_state.lua.familyLenderAppIds.find(appId);
    return it != g_state.lua.familyLenderAppIds.end() ? it->second : 0;
}

bool IsMapDerivedFamilyShare(steam::AppId appId) {
    std::shared_lock lock(g_state.lua.mutex);
    return g_state.lua.mapDerivedFamilyAppIds.count(appId) > 0;
}

std::vector<steam::AppId> MapDerivedFamilyAppIds() {
    std::shared_lock lock(g_state.lua.mutex);
    return std::vector<steam::AppId>(g_state.lua.mapDerivedFamilyAppIds.begin(),
                                     g_state.lua.mapDerivedFamilyAppIds.end());
}

std::optional<std::string> DepotKeyHex(steam::AppId depotId) {
    std::shared_lock lock(g_state.lua.mutex);
    auto it = g_state.lua.depotKeys.find(depotId);
    if (it == g_state.lua.depotKeys.end() || it->second.empty())
        return std::nullopt;
    return it->second;
}

std::optional<std::string> RetiredDepotKeyHex(steam::AppId depotId) {
    std::shared_lock lock(g_state.lua.mutex);
    auto it = g_state.lua.retiredDepotKeys.find(depotId);
    if (it == g_state.lua.retiredDepotKeys.end() || it->second.empty())
        return std::nullopt;
    return it->second;
}

std::unordered_map<steam::AppId, std::string> RetiredDepotKeysSnapshot() {
    std::shared_lock lock(g_state.lua.mutex);
    return g_state.lua.retiredDepotKeys;
}

std::uint64_t AccessToken(steam::AppId appId) {
    std::shared_lock lock(g_state.lua.mutex);
    auto it = g_state.lua.accessTokens.find(appId);
    return it != g_state.lua.accessTokens.end() ? it->second : 0;
}

std::optional<ManifestOverride> ManifestOverrideFor(std::uint64_t depotId) {
    std::shared_lock lock(g_state.lua.mutex);
    auto it = g_state.lua.manifestOverrides.find(depotId);
    if (it == g_state.lua.manifestOverrides.end())
        return std::nullopt;
    return it->second;
}

bool HasManifestOverrides() {
    std::shared_lock lock(g_state.lua.mutex);
    return !g_state.lua.manifestOverrides.empty();
}

std::vector<steam::AppId> AllDepotIds() {
    std::shared_lock lock(g_state.lua.mutex);
    std::vector<steam::AppId> ids;
    ids.reserve(g_state.lua.depotKeys.size());
    for (const auto& [id, _] : g_state.lua.depotKeys)
        ids.push_back(id);
    return ids;
}

std::vector<steam::AppId> IdsForApp(steam::AppId appId) {
    std::shared_lock lock(g_state.lua.mutex);
    std::unordered_set<steam::AppId> ids;
    AppendIdsForApp(appId, ids);
    return std::vector<steam::AppId>(ids.begin(), ids.end());
}

std::vector<steam::AppId> SeedPackage0Ids() {
    // Same set as AllDepotIds today; the named seam is what pins the policy the
    // license path depends on, so callers never reach for a raw depot snapshot.
    return AllDepotIds();
}

std::vector<steam::AppId> LibraryAppIds() {
    std::shared_lock lock(g_state.lua.mutex);
    std::vector<steam::AppId> ids;
    ids.reserve(g_state.lua.libraryAppIds.size());
    for (steam::AppId id : g_state.lua.libraryAppIds)
        ids.push_back(id);
    return ids;
}

std::unordered_map<std::string, std::vector<steam::AppId>> ConfiguredIdsByFile() {
    std::shared_lock lock(g_state.lua.mutex);
    std::unordered_map<std::string, std::vector<steam::AppId>> out;
    out.reserve(g_state.lua.fileContributions.size());
    for (const auto& [path, c] : g_state.lua.fileContributions) {
        std::vector<steam::AppId> ids;
        ids.reserve(c.depots.size() + c.libraryApps.size());
        std::unordered_set<steam::AppId> seen;
        for (steam::AppId id : c.depots) {
            if (seen.insert(id).second)
                ids.push_back(id);
        }
        for (steam::AppId id : c.libraryApps) {
            if (seen.insert(id).second)
                ids.push_back(id);
        }
        out.emplace(path, std::move(ids));
    }
    return out;
}

std::map<steam::AppId, std::vector<PinnedDepot>> PinsByLibraryAppForFile(const std::string& path) {
    std::shared_lock lock(g_state.lua.mutex);
    std::map<steam::AppId, std::vector<PinnedDepot>> out;
    const auto it = g_state.lua.fileContributions.find(path);
    if (it == g_state.lua.fileContributions.end())
        return out;
    const F& contributions = it->second;
    if (contributions.libraryApps.empty())
        return out;

    std::vector<PinnedDepot> pins;
    pins.reserve(contributions.manifestOverrides.size());
    for (const auto& [depot, override] : contributions.manifestOverrides)
        pins.push_back({static_cast<steam::AppId>(depot), override.gid});
    // The module's own ordering, not the hash map's: the caller diffs two
    // snapshots and a reload that only reordered `setmanifestid` lines must
    // hand back identical rows.
    std::sort(pins.begin(), pins.end(),
              [](const PinnedDepot& left, const PinnedDepot& right) { return left.depot < right.depot; });

    for (steam::AppId app : contributions.libraryApps)
        out.emplace(app, pins);
    return out;
}

std::size_t LoadedFileCount() {
    std::shared_lock lock(g_state.lua.mutex);
    return g_state.lua.fileContributions.size();
}

std::size_t ConfiguredDepotCount() {
    std::shared_lock lock(g_state.lua.mutex);
    return g_state.lua.depotKeys.size();
}

std::size_t OwnedCount() {
    std::shared_lock lock(g_state.lua.mutex);
    return CountConfigured(g_state.lua.ownedAppIds);
}

std::size_t SpoofedCount() {
    std::shared_lock lock(g_state.lua.mutex);
    return CountConfigured(g_state.lua.spoofedAppIds);
}

std::size_t FamilySharedCount() {
    std::shared_lock lock(g_state.lua.mutex);
    const auto& lua = g_state.lua;
    std::size_t count = 0;
    for (const steam::AppId appId : lua.familySharedAppIds) {
        if (lua.depotKeys.count(appId) > 0 && !lua.bannerFamilyAppIds.count(appId))
            ++count;
    }
    return count;
}

std::size_t BannerFamilyCount() {
    std::shared_lock lock(g_state.lua.mutex);
    return CountConfigured(g_state.lua.bannerFamilyAppIds);
}

std::size_t LibraryAppCount() {
    std::shared_lock lock(g_state.lua.mutex);
    return g_state.lua.libraryAppIds.size();
}

std::size_t AccessTokenCount() {
    std::shared_lock lock(g_state.lua.mutex);
    return g_state.lua.accessTokens.size();
}

std::size_t ManifestOverrideCount() {
    std::shared_lock lock(g_state.lua.mutex);
    return g_state.lua.manifestOverrides.size();
}

std::string EticketUrl() {
    std::shared_lock lock(g_state.lua.mutex);
    return g_state.lua.eticketUrl;
}

// ============================ Mutations =====================================

void MarkOwned(steam::AppId appId) {
    std::unique_lock lock(g_state.lua.mutex);
    auto& lua = g_state.lua;
    lua.familySharedAppIds.erase(appId);
    lua.bannerFamilyAppIds.erase(appId);
    lua.mapDerivedFamilyAppIds.erase(appId);
    lua.spoofedAppIds.erase(appId);
    lua.unmaskPendingAppIds.erase(appId);
    lua.unmaskProbedAppIds.erase(appId);
    lua.familyLenderAppIds.erase(appId);
    lua.ownedAppIds.insert(appId);
}

void MarkFamilyShared(steam::AppId appId, std::uint32_t lenderAccountId, bool ownBanner, bool fromSteam) {
    std::unique_lock lock(g_state.lua.mutex);
    auto& lua = g_state.lua;
    // Check prior non-banner Steam-confirmed status before inserting appId below:
    // once Steam confirms a real share, a later call masked by Package 0
    // (fromSteam=false) must not downgrade it back to map-derived.
    const bool wasSteamShare = !ownBanner && lua.familySharedAppIds.contains(appId) &&
                               !lua.bannerFamilyAppIds.contains(appId) && !lua.mapDerivedFamilyAppIds.contains(appId);
    lua.ownedAppIds.erase(appId);
    lua.spoofedAppIds.erase(appId);
    lua.unmaskPendingAppIds.erase(appId);
    lua.unmaskProbedAppIds.erase(appId);
    lua.familySharedAppIds.insert(appId);
    if (ownBanner)
        lua.bannerFamilyAppIds.insert(appId);
    else
        lua.bannerFamilyAppIds.erase(appId);
    if (fromSteam || wasSteamShare)
        lua.mapDerivedFamilyAppIds.erase(appId);
    else
        lua.mapDerivedFamilyAppIds.insert(appId);
    if (lenderAccountId != 0)
        lua.familyLenderAppIds[appId] = lenderAccountId;
    else
        lua.familyLenderAppIds.erase(appId);
}

bool ClearMapFamilyShare(steam::AppId appId) {
    std::unique_lock lock(g_state.lua.mutex);
    auto& lua = g_state.lua;
    if (lua.mapDerivedFamilyAppIds.erase(appId) == 0)
        return false;
    lua.familySharedAppIds.erase(appId);
    lua.bannerFamilyAppIds.erase(appId);
    lua.familyLenderAppIds.erase(appId);
    return true;
}

void MarkSpoofed(steam::AppId appId) {
    std::unique_lock lock(g_state.lua.mutex);
    auto& lua = g_state.lua;
    lua.ownedAppIds.erase(appId);
    lua.familySharedAppIds.erase(appId);
    lua.bannerFamilyAppIds.erase(appId);
    lua.mapDerivedFamilyAppIds.erase(appId);
    lua.familyLenderAppIds.erase(appId);
    if (lua.unmaskPendingAppIds.erase(appId) > 0)
        lua.unmaskProbedAppIds.insert(appId);
    lua.spoofedAppIds.insert(appId);
}

bool MarkUnmaskPending(steam::AppId appId) {
    std::unique_lock lock(g_state.lua.mutex);
    auto& lua = g_state.lua;
    lua.spoofedAppIds.erase(appId);
    return lua.unmaskPendingAppIds.insert(appId).second;
}

void BeginFile(const std::string& path) {
    std::unique_lock lock(g_state.lua.mutex);
    g_state.lua.currentFile = path;
}

void EndFile() {
    std::unique_lock lock(g_state.lua.mutex);
    g_state.lua.currentFile.clear();
}

void RecordDepot(steam::AppId depotId, const std::string& hexKey) {
    std::unique_lock lock(g_state.lua.mutex);
    auto& lua = g_state.lua;

    auto it = lua.depotKeys.find(depotId);
    if (it == lua.depotKeys.end()) {
        lua.depotKeys.emplace(depotId, hexKey);
    } else if (!hexKey.empty()) {
        it->second = hexKey;
    }
    if (!hexKey.empty())
        lua.retiredDepotKeys.erase(depotId);

    ClearPerLuaFlags(depotId);

    if (!lua.currentFile.empty()) {
        F& c = lua.fileContributions[lua.currentFile];
        if (c.depots.insert(depotId).second) {
            if (++lua.depotRefCount[depotId] == 1) {
                lua.pendingAdditions.push_back(depotId);
            }
        }
    }
}

void RecordLibraryApp(steam::AppId appId) {
    std::unique_lock lock(g_state.lua.mutex);
    auto& lua = g_state.lua;
    if (lua.currentFile.empty())
        return;
    F& c = lua.fileContributions[lua.currentFile];
    if (c.libraryApps.insert(appId).second) {
        if (++lua.libraryRefCount[appId] == 1) {
            lua.libraryAppIds.insert(appId);
        }
    }
}

void SetAccessToken(steam::AppId appId, std::uint64_t token) {
    std::unique_lock lock(g_state.lua.mutex);
    auto& lua = g_state.lua;
    lua.accessTokens[appId] = token;
    if (!lua.currentFile.empty()) {
        lua.fileContributions[lua.currentFile].accessTokens[appId] = token;
    }
}

void SetManifestOverride(std::uint64_t depotId, ManifestOverride ov) {
    std::unique_lock lock(g_state.lua.mutex);
    auto& lua = g_state.lua;
    lua.manifestOverrides[depotId] = ov;
    if (!lua.currentFile.empty()) {
        lua.fileContributions[lua.currentFile].manifestOverrides[depotId] = ov;
    }
}

void SetEticketUrl(const std::string& url) {
    std::unique_lock lock(g_state.lua.mutex);
    auto& lua = g_state.lua;
    lua.eticketUrl = url;
    if (!lua.currentFile.empty()) {
        lua.fileContributions[lua.currentFile].eticketUrl = url;
    }
}

void UnloadFile(const std::string& path) {
    std::unique_lock lock(g_state.lua.mutex);
    auto& lua = g_state.lua;

    auto it = lua.fileContributions.find(path);
    if (it == lua.fileContributions.end())
        return;

    F& c = it->second;

    // Ref-counted fields: remove depots and library apps whose count drops to 0.
    // Retain non-empty decryption keys in retiredDepotKeys under the same lock
    // so there is no window between license removal and Steam's Reconfiguring
    // teardown where LoadDepotDecryptionKey could miss the key.
    std::size_t retiredKeyCount = 0;
    for (steam::AppId id : c.depots) {
        const auto refIt = lua.depotRefCount.find(id);
        if (refIt != lua.depotRefCount.end() && refIt->second == 1) {
            const auto keyIt = lua.depotKeys.find(id);
            if (keyIt != lua.depotKeys.end() && !keyIt->second.empty()) {
                lua.retiredDepotKeys[id] = keyIt->second;
                ++retiredKeyCount;
            }
        }
        DecRefAndCleanup(lua.depotKeys, lua.depotRefCount, id, lua.pendingRemovals);
    }
    for (steam::AppId id : c.libraryApps)
        DecRefAndCleanup(lua.libraryAppIds, lua.libraryRefCount, id, lua.pendingRemovals);

    // Clear per-lua spoof/cosmetic-banner flags only for depots whose
    // ref-count dropped to zero.
    for (steam::AppId id : c.depots) {
        if (lua.depotKeys.count(id) == 0)
            ClearPerLuaFlags(id);
    }

    std::size_t depotCount = c.depots.size();
    std::size_t libCount = c.libraryApps.size();
    std::size_t tokenCount = c.accessTokens.size();
    std::size_t manifestCount = c.manifestOverrides.size();
    bool eticketUrlChanged = !c.eticketUrl.empty();

    lua.fileContributions.erase(it);

    // Rebuild scalar fields from remaining files.
    RebuildScalars();

    if (depotCount || libCount || tokenCount || manifestCount || eticketUrlChanged) {
        AC_LOG_INFO(kModule,
                    "Unloaded %zu depot(s) (retired_keys=%zu), %zu library app(s), %zu token(s), "
                    "%zu manifest override(s), eticketUrlChanged=%d from %s.",
                    depotCount, retiredKeyCount, libCount, tokenCount, manifestCount, eticketUrlChanged ? 1 : 0,
                    path.c_str());
    }
}

void SeedRetiredDepotKeys(const std::unordered_map<steam::AppId, std::string>& keys) {
    std::unique_lock lock(g_state.lua.mutex);
    auto& lua = g_state.lua;
    for (const auto& [depotId, hexKey] : keys) {
        if (depotId == 0 || hexKey.empty())
            continue;
        const auto active = lua.depotKeys.find(depotId);
        if (active != lua.depotKeys.end() && !active->second.empty())
            continue;
        lua.retiredDepotKeys[depotId] = hexKey;
    }
}

std::size_t PruneRetiredDepotKeys(const std::unordered_set<steam::AppId>& keepDepots) {
    std::unique_lock lock(g_state.lua.mutex);
    auto& retired = g_state.lua.retiredDepotKeys;
    std::size_t removed = 0;
    for (auto it = retired.begin(); it != retired.end();) {
        if (keepDepots.count(it->first) == 0) {
            it = retired.erase(it);
            ++removed;
        } else {
            ++it;
        }
    }
    return removed;
}

std::vector<steam::AppId> TakePendingAdditions() {
    std::unique_lock lock(g_state.lua.mutex);
    std::vector<steam::AppId> out;
    out.swap(g_state.lua.pendingAdditions);
    return out;
}

std::vector<steam::AppId> TakePendingRemovals() {
    std::unique_lock lock(g_state.lua.mutex);
    std::vector<steam::AppId> out;
    out.swap(g_state.lua.pendingRemovals);
    return out;
}

void ClearPendingChanges() {
    std::unique_lock lock(g_state.lua.mutex);
    g_state.lua.pendingAdditions.clear();
    g_state.lua.pendingRemovals.clear();
}

} // namespace ac::luadata
