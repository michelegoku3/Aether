#include "pch.h"
#include "network/ManifestInstaller.h"

#include <filesystem>
#include <fstream>
#include <string>
#include <system_error>

#include "core/AetherCoreState.h"
#include "core/Logger.h"
#include "hooks/wire/BackupIo.h"
#include "hooks/wire/ManifestRestore.h"
#include "network/LocalManifestLookup.h"
#include "network/ManifestIdentity.h"
#include "utils/WinFile.h"

namespace ac::manifestfetch::detail {
namespace {

constexpr const char* kModule = "ManifestFetch";

} // namespace

bool ValidateAndInstallManifestBytes(std::string_view body, std::uint64_t gid, std::uint32_t depotId,
                                     const char* sourceLabel) {
    if (body.empty())
        return false;
    if (!manifestidentity::ManifestIdentityMatches(body, depotId, gid)) {
        AC_LOG_WARN(kModule, "Manifest identity mismatch from %s for depot=%u gid=%llu.", sourceLabel, depotId,
                    static_cast<unsigned long long>(gid));
        return false;
    }

    // Native paths throughout (UTF-8 in, *W at the boundary); the commit reuses
    // the shared atomic replace helper with a process-unique staging name
    // (never a fixed ".aether-tmp").
    namespace fs = std::filesystem;
    const std::string filename = std::to_string(depotId) + "_" + std::to_string(gid) + ".manifest";
    const fs::path destination = winfile::ToPath(g_state.steamInstallPath) / "depotcache" / filename;
    const std::string temporary = backup::io::UniqueStagingPath(destination.string());
    std::error_code dirEc;
    if (!fs::create_directories(destination.parent_path(), dirEc) && dirEc) {
        AC_LOG_WARN(kModule, "Could not create Steam depotcache for %s manifest.", sourceLabel);
        return false;
    }
    std::ofstream output(winfile::ToPath(temporary), std::ios::binary | std::ios::trunc);
    output.write(body.data(), static_cast<std::streamsize>(body.size()));
    output.close();
    if (!output || !backup::io::AtomicReplace(temporary, destination.string())) {
        winfile::Delete(temporary);
        AC_LOG_WARN(kModule, "Could not atomically install %s manifest depot=%u gid=%llu.", sourceLabel, depotId,
                    static_cast<unsigned long long>(gid));
        return false;
    }
    std::error_code sizeEc;
    const auto installedSize = fs::file_size(destination, sizeEc);
    if (sizeEc || installedSize != body.size()) {
        winfile::Delete(destination.string());
        AC_LOG_WARN(kModule, "Manifest post-install verification failed for %s.", sourceLabel);
        return false;
    }
    InvalidateLocalManifestCache(filename);
    AC_LOG_INFO(kModule, "Manifest installed via %s: depot=%u gid=%llu bytes=%llu.", sourceLabel, depotId,
                static_cast<unsigned long long>(gid), static_cast<unsigned long long>(body.size()));
    // Immediately archive the acquired manifest into the AetherData backups of
    // referencing apps: deterministically, even with AetherDesk closed (the
    // startup backup would only run at the next Steam launch). Best-effort.
    ac::hooks::ManifestRestore::BackupManifestAfterGeneration(depotId, gid);
    return true;
}

} // namespace ac::manifestfetch::detail
