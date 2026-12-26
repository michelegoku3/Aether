#pragma once

#include <cstdint>
#include <string>

#include "hooks/ipc/PipeWatch.h"

namespace ac::hooks::onlinepayload {

void MaybeInject(const pipewatch::ProcessSnapshot& snapshot);
std::size_t InjectedPidCount();

// Publishes per-PID feature flags into Local\AetherPayloadCfg_<pid> before
// RemoteLoadDll runs. Reaps dead PID handles automatically.
void PublishConfigForPid(std::uint32_t pid, std::uint32_t appId, std::uint32_t features);

} // namespace ac::hooks::onlinepayload
