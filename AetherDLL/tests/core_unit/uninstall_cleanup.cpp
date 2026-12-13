#include "cases.h"
#include "core/UninstallCleanupPolicy.h"

#include <filesystem>
#include <fstream>
#include <string>
#include <vector>

namespace policy = ac::cleanup::policy;

namespace {

void WriteText(const fs::path& path, const std::string& text) {
    fs::create_directories(path.parent_path());
    std::ofstream f(path, std::ios::binary);
    f << text;
}

std::string MakeAcf(std::uint32_t appId, const std::string& installDir) {
    return "\"AppState\"\n{\n\t\"appid\"\t\t\"" + std::to_string(appId) +
           "\"\n\t\"name\"\t\t\"Test\"\n\t\"installdir\"\t\t\"" + installDir + "\"\n}\n";
}

} // namespace

void UninstallCleanupPolicyTest() {
    // ACF filename parsing.
    CHECK(policy::AppIdFromAcfFileName("appmanifest_4001890.acf") == 4001890u);
    CHECK(policy::AppIdFromAcfFileName("AppManifest_480.ACF") == 480u);
    CHECK(!policy::AppIdFromAcfFileName("appmanifest_0.acf").has_value());
    CHECK(!policy::AppIdFromAcfFileName("appmanifest_abc.acf").has_value());
    CHECK(!policy::AppIdFromAcfFileName("libraryfolders.vdf").has_value());

    // installdir extraction and traversal rejection.
    CHECK_EQ(policy::ExtractInstallDir(MakeAcf(4001890, "How to Fish")), std::string("How to Fish"));
    CHECK(policy::ExtractInstallDir(MakeAcf(4001890, "..")).empty());
    CHECK(policy::ExtractInstallDir(MakeAcf(4001890, "../Windows")).empty());
    CHECK(policy::ExtractInstallDir(MakeAcf(4001890, "C:\\Steam")).empty());
    CHECK(policy::ExtractInstallDir(MakeAcf(4001890, "sub/dir")).empty());

    // Multi-library indexing + active-ACF protection + safe target verification.
    Fixture fx;
    const fs::path lib1 = fx.dir / "Steam" / "steamapps";
    const fs::path lib2 = fx.dir / "D_Lib" / "steamapps";
    const fs::path gameDir = lib2 / "common" / "How to Fish";
    const fs::path sharedDir = lib1 / "common" / "SharedGame";
    WriteText(gameDir / "How to Fish" / "OnlineFix.ini", "[Main]\nRealAppId=4001890\n");
    WriteText(sharedDir / "game.exe", "bin");
    WriteText(lib2 / "appmanifest_4001890.acf", MakeAcf(4001890, "How to Fish"));
    WriteText(lib1 / "appmanifest_999.acf", MakeAcf(999, "SharedGame"));

    const std::vector<std::string> libs = {ac::strings::Narrow(lib1.wstring()), ac::strings::Narrow(lib2.wstring())};
    const auto indexed = policy::ScanInstalledApps(libs);
    CHECK(indexed.count(4001890u) == 1);
    CHECK_EQ(indexed.at(4001890u).size(), static_cast<std::size_t>(1));
    CHECK_EQ(indexed.at(4001890u)[0].installDir, std::string("How to Fish"));

    // While ACF is still present, CollectActiveGameDirs reports outTargetAcfPresent=true.
    bool present = false;
    auto active = policy::CollectActiveGameDirs(libs, 4001890u, present);
    CHECK(present);

    // After ACF removal, target is verified safe while sharedDir is blocked by app 999.
    fs::remove(lib2 / "appmanifest_4001890.acf");
    active = policy::CollectActiveGameDirs(libs, 4001890u, present);
    CHECK(!present);

    fs::path resolved;
    CHECK(policy::VerifySafeLeftoverTarget(lib2, "How to Fish", active, resolved));
    CHECK_EQ(resolved, fs::canonical(gameDir));

    // Another active ACF owns SharedGame -> refused.
    fs::path sharedResolved;
    CHECK(!policy::VerifySafeLeftoverTarget(lib1, "SharedGame", active, sharedResolved));
}
