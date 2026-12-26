#pragma once

#include <cstdint>
#include <string>

// ---------------------------------------------------------------------------
// CrackAchievementIngest — unified backend for crack/emulator achievements.
//
// Both Level 1 (in-process ISteamUserStats hook in AetherPayload via named
// pipe) and Level 2 (emulator save-file watcher) funnel into this single
// serialized pipeline:
//   * Resolves API names via UserGameStatsSchema_<appid>.bin
//   * Buffers events cleanly when the schema or accountId is not ready yet
//     and drains automatically when AchievementUi publishes the schema
//   * Deduplicates idempotently (earliest non-zero unlock time wins)
//   * Atomically updates Steam's UserGameStats_<account>_<appid>.bin,
//     mirrors into AchievementBackup, and invalidates AchievementUi's cache
// ---------------------------------------------------------------------------
namespace ac::hooks::CrackAchievementIngest {

// Starts the overlapped named-pipe server (\\.\pipe\AetherAchievementBridge)
// on a dedicated worker thread. Safe to call once at boot.
void StartBridgeServer();

// Stops the named-pipe server cleanly (<1 ms wake via stop event).
void Shutdown();

// Async ingestion entry points (never block caller threads).
void IngestUnlock(std::uint32_t appId, std::string apiName, std::uint32_t unlockTime, const char* source);
void IngestStat(std::uint32_t appId, std::string statName, float value, bool isFloat, const char* source);

// Called by AchievementUi when UserGameStatsSchema_<appid>.bin becomes
// available on disk; drains any unlocks/stats buffered for `appId`.
void OnSchemaReady(std::uint32_t appId);

} // namespace ac::hooks::CrackAchievementIngest
