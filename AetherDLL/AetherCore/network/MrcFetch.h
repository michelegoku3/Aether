#pragma once

#include <chrono>
#include <cstdint>
#include <optional>

// ---------------------------------------------------------------------------
// Asynchronous Manifest Request Code (MRC) fetcher backed by ManifestDeX.
//
// Keeps Steam's network thread (ManifestBridge) strictly non-blocking:
//   * RequestOrEscalate() consults MrcCache and starts a single-flight HTTP
//     lookup (`GET https://manifest.manifestdex.com/{gid}`) on a dedicated
//     worker thread, separate from the serialized Hubcap manifest worker.
//   * On lookup failure (404, network error, invalid body) or when Steam
//     retries the same GID after an MRC was already served, it escalates to
//     manifestfetch::EnsureManifestAvailable() so the manifest-staging path
//     takes over.
//   * TryServe() returns a cached valid MRC without blocking.
// ---------------------------------------------------------------------------
namespace ac::mrcfetch {

enum class MrcProbeResult {
    Valid,
    Rejected,
    Indeterminate,
};

using FetchFn = std::optional<std::uint64_t> (*)(std::uint64_t gid);
using ValidateFn = MrcProbeResult (*)(std::uint32_t depotId, std::uint64_t gid, std::uint64_t mrc);
using EscalateFn = void (*)(std::uint32_t appId, std::uint32_t depotId, std::uint64_t gid);

// Called from ManifestBridge::HandleSend when no local manifest exists yet.
// Never blocks on network I/O.
void RequestOrEscalate(std::uint32_t appId, std::uint32_t depotId, std::uint64_t gid);

// Called from ManifestBridge::HandleRecv. Non-blocking cache lookup.
std::optional<std::uint64_t> TryServe(std::uint64_t gid);

// Bounded wait variant for ManifestBridge::HandleRecv: if an async ManifestDeX
// lookup is currently in flight for `gid`, waits up to `maxWait` for it to
// complete (waking immediately on success or failure) so Steam succeeds on its
// first attempt instead of surfacing a transient "No internet connection" error.
std::optional<std::uint64_t> TryServeWithWait(std::uint64_t gid, std::chrono::milliseconds maxWait);

// Clears any cached MRC for `gid` (e.g. once the manifest is found locally).
void Invalidate(std::uint64_t gid);

// Test hooks: override the HTTP transport / CDN validator / escalation callback /
// fallback availability and reset state between unit tests.
void SetFetcherForTest(FetchFn fn);
void SetValidatorForTest(ValidateFn fn);
void SetEscalatorForTest(EscalateFn fn);
void SetFallbackAvailableForTest(std::optional<bool> available);
void ResetForTest();

} // namespace ac::mrcfetch
