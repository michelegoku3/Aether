#pragma once

#include <cstdint>
#include <string>

#include "framework.h"
#include "hooks/ipc/PipeWatch.h"

namespace ac::hooks::onlinepayload {

bool TryInjectProcess(HANDLE hProcess, DWORD pid, const char* logModule, bool releaseOnFailure,
                      std::string* outSha = nullptr);
void MaybeInject(const pipewatch::ProcessSnapshot& snapshot);
std::size_t InjectedPidCount();

} // namespace ac::hooks::onlinepayload
