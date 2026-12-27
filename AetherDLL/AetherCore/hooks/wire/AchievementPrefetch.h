#pragma once

#include <cstdint>

#include "hooks/wire/AchievementUi.h"

// Internal prefetch bookkeeping shared between AchievementUi.cpp and
// AchievementPrefetch.cpp.
namespace ac::achieve::detail {

void NoteEmptyAnswer(std::uint32_t appId);

} // namespace ac::achieve::detail
