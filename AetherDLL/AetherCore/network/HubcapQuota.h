#pragma once

// ============================================================================
// HubcapQuota — the AetherDLL side of the shared daily generation budget.
//
// AetherDesk and AetherDLL both consume Hubcap's generation endpoints (the
// Desk for downloads and version switches, the DLL for on-demand runtime
// lookups). The local daily budget therefore lives in ONE file —
// <AetherData>\state\hubcap_generation_quota.json — and every
// read-modify-write cycle from either process runs while holding the sibling
// .lock file (exclusive create; the holder's handle deletes the file on
// close, so a crash can never leak the lock; an abandoned lock is broken
// after 5 s). The Rust twin of this protocol is
// AetherDesk/src-tauri/src/providers/hubcap_generation.rs.
// ============================================================================

#include <string>

namespace ac::hubcapquota {

// Attempts to reserve one game-manifest generation from the shared daily
// budget (1500/day, reset at fixed midnight EST). When `outReservedDay` is
// non-null, writes the EST calendar day (`YYYY-MM-DD`) on which the unit was
// reserved so a subsequent release can skip decrementing after midnight
// rollover. Returns false when the budget is exhausted or the shared state is
// unavailable in a way that must block generation.
bool TryReserveGameGeneration(std::string* outReservedDay = nullptr);

// Returns one reserved unit after a failed generation (best effort). When
// `reservedDay` is non-empty and the quota file has already rolled over to a
// newer EST day, the release is skipped so yesterday's failure never
// under-counts today's budget.
void ReleaseGameGeneration(const std::string& reservedDay = {});

} // namespace ac::hubcapquota
