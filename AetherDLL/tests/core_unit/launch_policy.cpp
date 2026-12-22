#include "cases.h"
#include "core/Settings.h"
#include "hooks/aetheronline/LaunchPolicy.h"
#include "utils/SteamLibraryPaths.h"

void LaunchPolicyTest() {
    using ac::presence::IsAppExcluded;
    using ac::presence::LaunchMode;
    using ac::presence::ResolveLaunchDecision;

    constexpr ac::steam::AppId kApp = 2868840u;

    // Hard opt-out: exclude_apps beats every array, custom_game_name, argv
    // tokens, default_mode, and on-disk UCO2/OFME spoof markers.
    {
        ac::Settings s;
        s.presenceExcludeApps = {kApp};
        s.presenceAetherOnlineApps = {kApp};
        s.presenceShowOnlineApps = {kApp};
        s.presenceCustomGameName = "Custom Name";
        s.presenceDefaultShowOnline = true;

        CHECK(IsAppExcluded(s, kApp));
        CHECK(!IsAppExcluded(s, 3164500u));

        const auto d = ResolveLaunchDecision(s, kApp, /*hasAetherOnlineToken=*/true, /*hasShowOnlineToken=*/true,
                                             /*spoofOnDisk=*/true);
        CHECK(d.excluded);
        CHECK(d.mode == LaunchMode::None);
        CHECK(!d.spacewarMask);
    }

    // Non-excluded app with UCO2/OFME on disk and default_mode=showonline:
    // skip ShowOnline and apply the Spacewar mask.
    {
        ac::Settings s;
        s.presenceDefaultShowOnline = true;

        const auto d = ResolveLaunchDecision(s, kApp, false, false, /*spoofOnDisk=*/true);
        CHECK(!d.excluded);
        CHECK(d.mode == LaunchMode::None);
        CHECK(d.spacewarMask);
    }

    // Non-excluded app with UCO2/OFME on disk and explicit AetherOnline:
    // AetherOnline takes precedence over the foreign spacewarMask branch.
    {
        ac::Settings s;
        s.presenceAetherOnlineApps = {kApp};

        const auto d = ResolveLaunchDecision(s, kApp, false, false, /*spoofOnDisk=*/true);
        CHECK(!d.excluded);
        CHECK(d.mode == LaunchMode::AetherOnline);
        CHECK(!d.spacewarMask);
    }

    // Non-excluded app without spoof on disk and default_mode=showonline:
    // ShowOnline session without process mask.
    {
        ac::Settings s;
        s.presenceDefaultShowOnline = true;

        const auto d = ResolveLaunchDecision(s, kApp, false, false, /*spoofOnDisk=*/false);
        CHECK(!d.excluded);
        CHECK(d.mode == LaunchMode::ShowOnline);
        CHECK(!d.spacewarMask);
    }

    // IsPathUnderSteamLibrary: case-insensitive, slash-normalized, boundary-safe.
    {
        const std::vector<std::string> libs = {
            R"(C:\Program Files (x86)\Steam\steamapps)",
            R"(D:/SteamLibrary/steamapps/)",
        };
        CHECK(ac::steamlibrary::IsPathUnderSteamLibrary(
            R"(D:\SteamLibrary\steamapps\common\Slay the Spire 2\SlayTheSpire2.exe)", libs));
        CHECK(ac::steamlibrary::IsPathUnderSteamLibrary(
            R"(d:/steamlibrary/steamapps/common/Slay the Spire 2/SlayTheSpire2.exe)", libs));
        CHECK(ac::steamlibrary::IsPathUnderSteamLibrary(
            R"(C:\Program Files (x86)\Steam\steamapps\common\Game\game.exe)", libs));
        CHECK(!ac::steamlibrary::IsPathUnderSteamLibrary(R"(D:\Repacks\Slay the Spire 2\SlayTheSpire2.exe)", libs));
        CHECK(!ac::steamlibrary::IsPathUnderSteamLibrary(R"(D:\SteamLibrary\steamapps2\common\game.exe)", libs));
        CHECK(!ac::steamlibrary::IsPathUnderSteamLibrary("", libs));
        CHECK(!ac::steamlibrary::IsPathUnderSteamLibrary(R"(D:\SteamLibrary\steamapps\common\game.exe)", {}));
    }
}
