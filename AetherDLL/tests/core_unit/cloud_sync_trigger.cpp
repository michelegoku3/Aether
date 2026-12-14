#include "cases.h"

#include "core/Settings.h"
#include "hooks/wire/CloudSyncTrigger.h"

void CloudSyncTriggerTest() {
    using ac::hooks::CloudSyncTrigger::PlanCloudSyncLaunch;

    // Disabled by config
    {
        const auto plan = PlanCloudSyncLaunch(false, true, 620, "C:\\Aether\\AetherData");
        CHECK(!plan.shouldLaunch);
    }

    // Unmanaged app
    {
        const auto plan = PlanCloudSyncLaunch(true, false, 620, "C:\\Aether\\AetherData");
        CHECK(!plan.shouldLaunch);
    }

    // Invalid app id or empty desk_path
    {
        CHECK(!PlanCloudSyncLaunch(true, true, 0, "C:\\Aether\\AetherData").shouldLaunch);
        CHECK(!PlanCloudSyncLaunch(true, true, 620, "").shouldLaunch);
        CHECK(!PlanCloudSyncLaunch(true, true, 620, "AetherData").shouldLaunch);
    }

    // Valid managed app + trailing slash normalization
    {
        const auto plan = PlanCloudSyncLaunch(true, true, 620, "C:\\Apps\\AetherDesk\\AetherData\\");
        CHECK(plan.shouldLaunch);
        CHECK_EQ(plan.exePath, std::string("C:\\Apps\\AetherDesk\\AetherDesk.exe"));
        CHECK_EQ(plan.commandLine, std::string("\"C:\\Apps\\AetherDesk\\AetherDesk.exe\" --cloud-sync-app 620"));
    }

    // Settings parsing for [cloud] auto_sync_on_exit
    {
        Fixture f;
        bool valid = false;
        const auto pDefault = f.Write("default.toml", "[log]\nlevel = \"info\"\n");
        const auto sDefault = ac::Settings::Load(pDefault.string(), &valid);
        CHECK(valid);
        CHECK(!sDefault.cloudAutoSyncOnExit);

        const auto pEnabled = f.Write("enabled.toml", "[cloud]\nauto_sync_on_exit = true\n");
        const auto sEnabled = ac::Settings::Load(pEnabled.string(), &valid);
        CHECK(valid);
        CHECK(sEnabled.cloudAutoSyncOnExit);
    }
}
