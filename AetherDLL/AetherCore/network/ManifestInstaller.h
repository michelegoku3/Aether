#pragma once

#include <cstdint>
#include <string_view>

// Internal manifest verification, atomic installation, and backup archiving.
namespace ac::manifestfetch::detail {

bool ValidateAndInstallManifestBytes(std::string_view body, std::uint64_t gid, std::uint32_t depotId,
                                     const char* sourceLabel);

} // namespace ac::manifestfetch::detail
