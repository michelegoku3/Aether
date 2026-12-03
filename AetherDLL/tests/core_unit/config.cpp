#include "cases.h"

#include "core/Logger.h"
#include "core/Settings.h"

#include "utils/DeskPaths.h"

void Paths() {

    Fixture f;

    CHECK(ac::deskpaths::ReadDataDir(f.dir).empty());

    f.Write("desk_path.cfg", "\xEF\xBB\xBF  C:\\Desk with spaces\\AetherData \r\nignored");

    CHECK(ac::deskpaths::ReadDataDir(f.dir) == "C:\\Desk with spaces\\AetherData");

    f.Write("desk_path.cfg", "\r\n");

    CHECK(ac::deskpaths::ReadDataDir(f.dir).empty());

    f.Write("desk_path.cfg", std::string("bad\0path", 8));

    CHECK(ac::deskpaths::ReadDataDir(f.dir).empty());

    CHECK(ac::deskpaths::ConfigPath("data") == fs::path("data") / "config" / "aethercore.toml");

    // Bridge validation: the pointer is a hint. Only an existing folder is Ok;
    // a folder that is gone is Stale and hands no path to any writer, so the
    // abandoned location is never recreated.
    CHECK(ac::deskpaths::ResolveBridge(f.dir).status == ac::deskpaths::BridgeStatus::Absent);

    const auto live = f.dir / "Live";
    fs::create_directories(live / "config");
    f.Write("desk_path.cfg", live.string());
    auto bridge = ac::deskpaths::ResolveBridge(f.dir);
    CHECK(bridge.status == ac::deskpaths::BridgeStatus::Ok);
    CHECK(bridge.dataDir == live.string());
    CHECK(std::string(ac::deskpaths::BridgeStatusName(bridge.status)) == "ok");

    const auto moved = f.dir / "Moved" / "AetherData";
    f.Write("desk_path.cfg", moved.string());
    bridge = ac::deskpaths::ResolveBridge(f.dir);
    CHECK(bridge.status == ac::deskpaths::BridgeStatus::Stale);
    CHECK(bridge.dataDir.empty());
    CHECK(bridge.rawPath == moved.string());
    CHECK(std::string(ac::deskpaths::BridgeStatusName(bridge.status)) == "stale");
    CHECK(!fs::exists(moved));

    CHECK(std::string(ac::deskpaths::BridgeStatusName(ac::deskpaths::BridgeStatus::Absent)) == "absent");
}

void Settings() {

    Fixture f;

    auto path = f.Write("settings.toml", "[presence]\ncustom_game_name='old'\nshowonline_apps=[1,2]\n");

    ac::Settings::Initialize(path.string());

    const auto old = ac::Settings::Snapshot();

    CHECK(old->presenceCustomGameName == "old");

    f.Write("settings.toml", "[presence]\ncustom_game_name='new'\nshowonline_apps=[3]\n");

    ac::Settings::ReloadIfModified(path.string());

    auto current = ac::Settings::Snapshot();

    CHECK(current->presenceCustomGameName == "new");

    CHECK(current->presenceShowOnlineApps == std::vector<std::uint32_t>{3});

    // Presence lists keep only positive integers (ParseAppList semantics).

    // NOTE: keep a custom_game_name here: the coherency spin below asserts a

    // non-empty name on every snapshot, so the pre-loop snapshot must have one.

    f.Write("settings.toml", "[presence]\ncustom_game_name='mixed'\nshowonline_apps=[0,-5,480,'abc']\n");

    ac::Settings::ReloadIfModified(path.string());

    CHECK(ac::Settings::Snapshot()->presenceShowOnlineApps == std::vector<std::uint32_t>{480});

    current = ac::Settings::Snapshot();

    CHECK(old->presenceCustomGameName == "old" && old->presenceShowOnlineApps.size() == 2);

    ac::Settings::ReloadIfModified(path.string());

    CHECK(ac::Settings::Snapshot() == current);

    f.Write("settings.toml", "[presence\ninvalid");

    ac::Settings::ReloadIfModified(path.string());

    CHECK(ac::Settings::Snapshot() == current);

    fs::remove(path);

    ac::Settings::ReloadIfModified(path.string());

    CHECK(ac::Settings::Snapshot() == current);

    std::atomic<bool> stop{false}, coherent{true};

    std::thread reader([&] {
        while (!stop) {

            const auto snap = ac::Settings::Snapshot();

            if (snap->presenceShowOnlineApps.empty())

                coherent = false;

            // Exercise references while the publisher replaces large allocations.

            const auto& name = snap->presenceCustomGameName;

            std::this_thread::yield();

            if (name.empty())

                coherent = false;
        }
    });

    for (int i = 0; i < 100; ++i) {

        f.Write("settings.toml",

                "[presence]\ncustom_game_name='revision" + std::to_string(i) + "'\nshowonline_apps=[4,5,6]\n");

        ac::Settings::ReloadIfModified(path.string());
    }

    stop = true;

    reader.join();

    CHECK(coherent);

    CHECK(ac::Settings::Snapshot()->presenceCustomGameName == "revision99");

    // [library]: the cosmetic owner banner is opt-in, ids are positive and
    // deduplicated, and the SteamID is a decimal uint64 (overflow disables it).
    f.Write("settings.toml", "[library]\nowner_banner = true\n"
                             "owner_banner_apps = [4656000, 0, -1, 4108000, 4656000]\n"
                             "owner_banner_steamid = \"76561199523209859\"\n");
    ac::Settings::ReloadIfModified(path.string());
    {
        const auto library = ac::Settings::Snapshot();
        const std::vector<std::uint32_t> expected{4108000, 4656000};
        CHECK(library->libraryOwnerBanner);
        CHECK(library->libraryOwnerBannerApps == expected);
        CHECK(library->libraryOwnerBannerSteamId == 76561199523209859ull);
    }

    f.Write("settings.toml", "[library]\nowner_banner = true\nowner_banner_apps = [1]\n"
                             "owner_banner_steamid = \"18446744073709551616\"\n");
    ac::Settings::ReloadIfModified(path.string());
    {
        // 2^64 does not fit a SteamID64: the value is dropped, not wrapped.
        const auto library = ac::Settings::Snapshot();
        const std::vector<std::uint32_t> expected{1};
        CHECK(library->libraryOwnerBannerSteamId == 0);
        CHECK(library->libraryOwnerBannerApps == expected);
    }

    // The removed [injection] hook-target selector is ignored, never fatal: an
    // old config still loads and its other keys survive.
    bool valid = false;

    ac::Settings::Load("nonexistent.toml", &valid);
    CHECK(!valid);

    auto modePath =
        f.Write("injection.toml", "[injection]\ndiversion_mode = 'copy'\n[presence]\ncustom_game_name='kept'\n");

    const auto legacy = ac::Settings::Load(modePath.string(), &valid);
    CHECK(valid);
    CHECK(legacy.presenceCustomGameName == "kept");

    // F3: deprecated [manifest_fetch] is loud (ERROR + status record) but not
    // fatal: the table is ignored, everything else still parses.
    auto depPath = f.Write("deprecated.toml", "[manifest_fetch]\nurls = []\n[presence]\ncustom_game_name='kept'\n");
    const auto dep = ac::Settings::Load(depPath.string(), &valid);
    CHECK(valid);
    CHECK(dep.presenceCustomGameName == "kept");
    bool deprecatedSeen = false;
    for (const auto& e : ac::diag::Snapshot()) {
        if (e.category == "config_deprecated_manifest_fetch")
            deprecatedSeen = true;
    }
    CHECK(deprecatedSeen);
}
