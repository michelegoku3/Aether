#pragma once

#include <atomic>
#include <cstdint>
#include <functional>
#include <string>

namespace ac::steamui::store {

struct SidecarRunResult {
    bool ok = false;
    std::string source;
    std::string message;
};

using SidecarProgressFn = std::function<void(const std::string& source, const std::string& message)>;

// Runs `AetherDesk.exe --sidecar-add <appId>` headless with redirected stdout,
// streaming NDJSON progress events through `onProgress`. Respects `stopFlag`
// and enforces a bounded timeout so a stuck child never leaks threads.
SidecarRunResult RunSidecarAdd(std::uint32_t appId, const std::string& deskDataDir, const std::atomic<bool>& stopFlag,
                               const SidecarProgressFn& onProgress);

} // namespace ac::steamui::store
