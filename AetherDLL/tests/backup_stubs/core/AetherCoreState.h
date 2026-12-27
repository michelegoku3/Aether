#pragma once
#include <string>

#include "hooks/wire/AchievementBackupState.h"

namespace ac {
struct BackupTestState {
    std::string steamInstallPath;
    struct Achievements {
        hooks::AchievementBackup::BackupState backup;
    };
    Achievements achievements;
};
inline BackupTestState g_state;
} // namespace ac
