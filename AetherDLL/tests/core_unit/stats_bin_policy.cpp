#include "cases.h"

#include "hooks/wire/StatsBinPolicy.h"

void StatsBinPolicyTest() {
    using namespace ac::backup::statscache::policy;

    // Valid source, no backup yet -> copy.
    CHECK(DecideStatsBinAction(0, false, -1) == StatsBinAction::CopyToBackup);
    CHECK(DecideStatsBinAction(5, false, -1) == StatsBinAction::CopyToBackup);

    // Valid source, valid backup: monotone guard restores when source regressed.
    CHECK(DecideStatsBinAction(2, true, 5) == StatsBinAction::RestoreFromBackup);
    CHECK(DecideStatsBinAction(5, true, 5) == StatsBinAction::CopyToBackup);
    CHECK(DecideStatsBinAction(7, true, 5) == StatsBinAction::CopyToBackup);

    // Valid source, corrupt backup -> overwrite corrupt backup with valid source.
    CHECK(DecideStatsBinAction(0, true, -1) == StatsBinAction::CopyToBackup);
    CHECK(DecideStatsBinAction(3, true, -1) == StatsBinAction::CopyToBackup);

    // Corrupt source, valid backup -> heal Steam's cache from backup (even when
    // the valid backup has 0 unlocked achievements).
    CHECK(DecideStatsBinAction(-1, true, 0) == StatsBinAction::RestoreFromBackup);
    CHECK(DecideStatsBinAction(-1, true, 8) == StatsBinAction::RestoreFromBackup);

    // Corrupt source, no backup -> never copy corrupt bytes into backup.
    CHECK(DecideStatsBinAction(-1, false, -1) == StatsBinAction::SkipCorruptSource);

    // Corrupt source and corrupt backup -> touch neither.
    CHECK(DecideStatsBinAction(-1, true, -1) == StatsBinAction::SkipBothCorrupt);

    // Schema bin decisions.
    CHECK(DecideSchemaBinAction(true, false, false) == SchemaBinAction::CopyToBackup);
    CHECK(DecideSchemaBinAction(true, true, false) == SchemaBinAction::CopyToBackup);
    CHECK(DecideSchemaBinAction(true, true, true) == SchemaBinAction::CopyToBackup);
    CHECK(DecideSchemaBinAction(false, true, true) == SchemaBinAction::RestoreFromBackup);
    CHECK(DecideSchemaBinAction(false, false, false) == SchemaBinAction::SkipCorruptSource);
    CHECK(DecideSchemaBinAction(false, true, false) == SchemaBinAction::SkipBothCorrupt);
}
