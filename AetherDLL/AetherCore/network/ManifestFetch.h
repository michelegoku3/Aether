#pragma once

#include <chrono>
#include <cstdint>
#include <filesystem>
#include <string>

// Manifest acquisition.
//
// The ONLY production paths are:
//   * local:   FindLocalManifest/HasLocalManifest — Steam depotcache or the
//              per-game AetherData backup (indexed, negative entries cached);
//   * Hubcap:  authenticated generation serialized on a worker, triggered by
//              EnsureManifestAvailable from the dependency-build hook.
namespace ac::manifestfetch {

// Returns true when the exact depot/GID manifest is already available in
// Steam's depotcache or the per-game AetherData backup.
bool HasLocalManifest(std::uint64_t manifestGid, std::uint32_t depotId);

// Proactive acquisition: make sure the exact depot/GID manifest Steam just
// selected exists in Steam's depotcache. Local sources first (a backup copy
// is published into depotcache); anything really missing is generated through
// the authenticated Hubcap pipeline on a serialized worker thread (shared
// quota file, atomic install). Never blocks the caller: Steam's own retry
// picks the file up once it has landed in depotcache. Failed fetches are
// retried in the background with a bounded backoff schedule (max 6 attempts
// per depot/GID per session).
void EnsureManifestAvailable(std::uint32_t appId, std::uint32_t depotId, std::uint64_t manifestGid);

// Bounded wait for an already-queued/in-flight proactive Hubcap fetch for
// (depotId, manifestGid). Returns true if the manifest is locally available
// by the time the wait finishes; returns immediately if no fetch is active.
bool WaitForProactiveManifest(std::uint32_t appId, std::uint32_t depotId, std::uint64_t manifestGid,
                              std::chrono::milliseconds maxWait);

// Index upkeep for the inverted backup lookup (PRF-003): call after a backup
// write lands on disk so the next lookup hits without waiting out a stale
// negative memo. No-op when the index was never built. Never throws.
void NoteLocalManifestAdded(const std::string& filename, const std::filesystem::path& backupLuaDir);

} // namespace ac::manifestfetch
