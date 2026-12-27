#pragma once

#include <cstdint>

// Internal authenticated Hubcap manifest generation client.
namespace ac::manifestfetch::detail {

bool InstallHubcapManifest(std::uint64_t gid, std::uint32_t depotId);

} // namespace ac::manifestfetch::detail
