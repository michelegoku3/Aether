#include "cases.h"

#include <string>
#include <vector>

#include "hooks/wire/CrackEmuParsers.h"

void CrackEmuParsersTest() {
    using namespace ac::achieve::emu;

    // 1. Goldberg / gbe_fork achievements.json (object format)
    {
        const char* json = R"({
            "ACH_FIRST": { "earned": true, "earned_time": 1700000100 },
            "ACH_LOCKED": { "earned": false, "earned_time": 0 },
            "ACH_ESCAPED\"NAME": { "earned": true, "earned_time": 1700000200 },
            "ACH_ALT": { "achieved": true, "unlock_time": 1700000300 }
        })";
        const ParsedSave save = ParseGoldbergAchievementsJson(json);
        CHECK_EQ(save.unlocks.size(), 3u);
        CHECK_EQ(save.unlocks[0].apiName, std::string("ACH_FIRST"));
        CHECK_EQ(save.unlocks[0].unlockTime, 1700000100u);
        CHECK_EQ(save.unlocks[1].apiName, std::string("ACH_ESCAPED\"NAME"));
        CHECK_EQ(save.unlocks[1].unlockTime, 1700000200u);
        CHECK_EQ(save.unlocks[2].apiName, std::string("ACH_ALT"));
        CHECK_EQ(save.unlocks[2].unlockTime, 1700000300u);
    }

    // 2. Truncated / malformed JSON never crashes and keeps valid entries.
    {
        const ParsedSave empty = ParseGoldbergAchievementsJson("");
        CHECK(empty.unlocks.empty());
        const ParsedSave partial =
            ParseGoldbergAchievementsJson(R"({"ACH_OK":{"earned":true,"earned_time":42},"ACH_CUT":{"earned":tr)");
        CHECK_EQ(partial.unlocks.size(), 1u);
        CHECK_EQ(partial.unlocks[0].apiName, std::string("ACH_OK"));
        CHECK_EQ(partial.unlocks[0].unlockTime, 42u);
    }

    // 3. Goldberg stats.json (int and float)
    {
        const char* statsJson = R"({
            "STAT_KILLS": 17,
            "STAT_DISTANCE": 12.5,
            "STAT_NESTED": { "value": 99 }
        })";
        const ParsedSave save = ParseGoldbergStatsJson(statsJson);
        CHECK_EQ(save.stats.size(), 3u);
        CHECK_EQ(save.stats[0].apiName, std::string("STAT_KILLS"));
        CHECK(!save.stats[0].isFloat);
        CHECK(save.stats[0].value == 17.0f);
        CHECK_EQ(save.stats[1].apiName, std::string("STAT_DISTANCE"));
        CHECK(save.stats[1].isFloat);
        CHECK(save.stats[1].value == 12.5f);
        CHECK_EQ(save.stats[2].apiName, std::string("STAT_NESTED"));
        CHECK(save.stats[2].value == 99.0f);
    }

    // 4. RUNE / CODEX / EMPRESS achievements.ini (section-per-achievement)
    {
        const char* ini = "; comment\n"
                          "[ACH_STORY_1]\n"
                          "Achieved=1\n"
                          "UnlockTime=1700000500\n"
                          "\n"
                          "[ACH_LOCKED]\n"
                          "Achieved=0\n"
                          "UnlockTime=0\n"
                          "\n"
                          "[ACH_STORY_2]\n"
                          "Achieved=true\n"
                          "Time=1700000600\n";
        const ParsedSave save = ParseIniAchievements(ini);
        CHECK_EQ(save.unlocks.size(), 2u);
        CHECK_EQ(save.unlocks[0].apiName, std::string("ACH_STORY_1"));
        CHECK_EQ(save.unlocks[0].unlockTime, 1700000500u);
        CHECK_EQ(save.unlocks[1].apiName, std::string("ACH_STORY_2"));
        CHECK_EQ(save.unlocks[1].unlockTime, 1700000600u);
    }

    // 5. Flat [SteamAchievements] / [Achievements] INI format
    {
        const char* ini = "[SteamAchievements]\n"
                          "Count=2\n"
                          "ACH_FLAT_A=1\n"
                          "ACH_FLAT_B=0\n"
                          "ACH_FLAT_C=1,1700000777\n";
        const ParsedSave save = ParseIniAchievements(ini);
        CHECK_EQ(save.unlocks.size(), 2u);
        CHECK_EQ(save.unlocks[0].apiName, std::string("ACH_FLAT_A"));
        CHECK_EQ(save.unlocks[0].unlockTime, 0u);
        CHECK_EQ(save.unlocks[1].apiName, std::string("ACH_FLAT_C"));
        CHECK_EQ(save.unlocks[1].unlockTime, 1700000777u);
    }

    // 6. Goldberg steam_settings/achievements.json export from Steam schema
    {
        ac::achieve::SchemaFileInput schema;
        schema.appId = 1091500u;
        schema.version = 3;
        ac::achieve::SchemaEntry e1;
        e1.key = 256u;
        e1.internalName = "ACH_01";
        e1.name = "First \"Step\"";
        e1.description = "Finish tutorial";
        e1.hidden = false;
        e1.icon = "abc.jpg";
        e1.iconGray = "abc_gray.jpg";
        ac::achieve::SchemaEntry e2;
        e2.key = 257u;
        e2.internalName = "ACH_02";
        e2.name = "Secret";
        e2.description = "Hidden desc";
        e2.hidden = true;
        schema.entries = {e1, e2};

        const std::string out = ExportGoldbergAchievementsJson(schema);
        CHECK(out.find("\"name\": \"ACH_01\"") != std::string::npos);
        CHECK(out.find("\"displayName\": \"First \\\"Step\\\"\"") != std::string::npos);
        CHECK(out.find("\"hidden\": 0") != std::string::npos);
        CHECK(out.find("\"hidden\": 1") != std::string::npos);
        CHECK(out.find("\"icon\": \"achievement_images/abc.jpg\"") != std::string::npos);
    }

    // 7. Crack marker classifier
    {
        CHECK(ClassifyCrackMarkers({}, true) == CrackKind::None);
        CHECK(ClassifyCrackMarkers({}, false) == CrackKind::UnknownEmu);
        CHECK(ClassifyCrackMarkers({"steam_settings"}, false) == CrackKind::Goldberg);
        CHECK(ClassifyCrackMarkers({"RUNE.ini"}, false) == CrackKind::Rune);
        CHECK(ClassifyCrackMarkers({"OnlineFix.ini", "steam_settings"}, false) == CrackKind::OnlineFix);
        CHECK(ClassifyCrackMarkers({"tenoke.ini"}, false) == CrackKind::Tenoke);
        CHECK(ClassifyCrackMarkers({"codex.ini"}, false) == CrackKind::Codex);
        CHECK(ClassifyCrackMarkers({"SmartSteamEmu.ini"}, false) == CrackKind::SmartSteamEmu);
        CHECK_EQ(std::string(CrackKindName(CrackKind::Goldberg)), std::string("goldberg"));
    }
}
