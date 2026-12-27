#pragma once

#include <cstdint>

#include "network/ManifestFetch.h"

// Internal LuaTools public manifest mirror client and circuit breaker.
namespace ac::manifestfetch::detail {

bool InstallLuaToolsPublicManifest(std::uint64_t gid, std::uint32_t depotId);
bool IsPublicMirrorReady();
void SetPublicMirrorFetcher(PublicMirrorFetchFn fn);
void ResetPublicMirrorState();

} // namespace ac::manifestfetch::detail
