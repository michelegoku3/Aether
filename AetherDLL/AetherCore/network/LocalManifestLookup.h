#pragma once

#include <cstdint>
#include <filesystem>
#include <optional>
#include <string>

// Internal local-manifest lookup and memoization shared across the
// ManifestFetch translation units.
namespace ac::manifestfetch::detail {

std::optional<std::filesystem::path> FindLocalManifest(std::uint64_t gid, std::uint32_t depotId);
void InvalidateLocalManifestCache(const std::string& filename);
void ClearLocalManifestCache();

} // namespace ac::manifestfetch::detail
