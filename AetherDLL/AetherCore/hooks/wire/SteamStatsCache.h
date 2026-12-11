#pragma once

#include <cstdint>
#include <string>
#include <unordered_set>

#include "core/SteamTypes.h"

// ============================================================================
// SteamStatsCache — access to Steam's stats cache files (appcache\stats):
// .bin copies with a MONOTONE GUARD (never overwrite a richer backup with a
// just-wiped cache, and put the richer copy back into Steam's cache when the
// client's own was emptied) and rate-limit; achievement counting of binary
// .bins; schema interpretation (achievement buckets) to translate bitfield
// stats into achievements.
//
// Internal state (per-app schema cache, per-(app,account) rate-limit): owned
// by the facade's worker thread — no internal concurrency needed.
// ============================================================================
namespace ac::backup::statscache {

// Copies UserGameStats_<account>_<appid>.bin + UserGameStatsSchema_<appid>.bin
// into the backup. `force` skips the rate-limit (unlocks and final copies).
void BackupStatsBins(steam::AppId appId, std::uint32_t accountId, bool force = false);

// Achievements present in a UserGameStats .bin; -1 when unreadable.
// When `schemaBuckets` is non-empty, only buckets declared as achievement
// bitfields in the schema are counted (preventing numeric counter stats like
// kills 7->8 from tripping the monotone guard).
int CountAchievementsInBinFile(const std::string& path, const std::unordered_set<std::uint32_t>& schemaBuckets = {});

// The game's achievement bucket set read from the schema
// (UserGameStatsSchema_<appid>.bin; per-process cache). Buckets with an empty
// "bits" are NOT achievement buckets.
//
// Returns a copy, not a reference: the cache is shared by Steam's network thread
// (the 5466 path) and the backup worker, and a missing schema is retried once
// the library page transcribes one, so a reference into the map would not stay
// valid across threads. The set holds a handful of ids: the copy costs nothing.
std::unordered_set<std::uint32_t> SchemaBucketsFor(steam::AppId appId);

} // namespace ac::backup::statscache
