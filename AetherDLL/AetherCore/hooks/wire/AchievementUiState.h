#pragma once

#include <cstdint>
#include <string>

#include "hooks/wire/AchievementUi.h"

// Internal cache, pending-call, and disk-state helpers shared by the
// AchievementUi translation units.
namespace ac::achieve::detail {

State& UiState();

std::uint32_t AccountIdFromSteamId(std::uint64_t steamId);
std::string StatsDir();
std::string StatsSchemaPath(std::uint32_t appId);
std::uint64_t StateKey(std::uint32_t appId, std::uint32_t accountId);
void SetReason(const char* reason);

void RememberPending(std::uint64_t jobId, const Pending& pending);
bool TakePending(std::uint64_t jobId, Pending& out);
void ForgetPending(std::uint64_t jobId);

void StoreSchema(std::uint32_t appId, CapturedSchema schema);
bool CopySchema(std::uint32_t appId, CapturedSchema& out);
bool CopyState(std::uint64_t key, CachedState& out);

void PublishSchemaFile(std::uint32_t appId, CapturedSchema schema);
void RequestStateRead(std::uint32_t appId, std::uint32_t accountId);

// Implemented in AchievementUi.cpp so ReadStateNow can release held replies
// without a header dependency back to the wire module.
void FlushHeld(std::uint32_t appId);

} // namespace ac::achieve::detail
