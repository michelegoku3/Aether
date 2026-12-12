#include "pch.h"
#include "network/DepotCachePublisher.h"

#include <cstdint>
#include <fstream>

#include "core/Logger.h"

namespace ac::manifestfetch::publisher {
namespace {

constexpr const char* kModule = "ManifestFetch";
constexpr std::uint32_t kSteamManifestMagic = 0x71F617D0u;

} // namespace

bool IsUsableManifestFile(const std::filesystem::path& path) {
    namespace fs = std::filesystem;
    std::error_code ec;
    if (!fs::is_regular_file(path, ec) || ec)
        return false;
    const auto size = fs::file_size(path, ec);
    if (ec || size < 8)
        return false;

    std::ifstream in(path, std::ios::binary);
    if (!in)
        return false;
    unsigned char header[4] = {};
    if (!in.read(reinterpret_cast<char*>(header), sizeof(header)))
        return false;
    const std::uint32_t magic = static_cast<std::uint32_t>(header[0]) | (static_cast<std::uint32_t>(header[1]) << 8) |
                                (static_cast<std::uint32_t>(header[2]) << 16) |
                                (static_cast<std::uint32_t>(header[3]) << 24);
    return magic == kSteamManifestMagic;
}

std::optional<std::filesystem::path> Publish(const std::filesystem::path& source,
                                             const std::filesystem::path& steamRoot, const std::string& filename) {
    namespace fs = std::filesystem;
    std::error_code ec;
    fs::path destination = steamRoot / "depotcache" / filename;
    fs::create_directories(destination.parent_path(), ec);
    if (ec)
        return std::nullopt;
    fs::copy_file(source, destination, fs::copy_options::overwrite_existing, ec);
    if (ec || !IsUsableManifestFile(destination)) {
        AC_LOG_WARN(kModule, "Local backup manifest found but could not be published to %s (%s).",
                    destination.string().c_str(), ec.message().c_str());
        return std::nullopt;
    }
    return destination;
}

} // namespace ac::manifestfetch::publisher
