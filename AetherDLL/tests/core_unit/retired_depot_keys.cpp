#include "cases.h"

#include <string>
#include <unordered_map>
#include <unordered_set>

#include "core/AetherCoreState.h"
#include "scripting/LuaData.h"
#include "scripting/RetiredDepotKeysCodec.h"

namespace {

constexpr const char* kKeyA = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
constexpr const char* kKeyB = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

void ResetLuaState() {
    std::unique_lock lock(ac::g_state.lua.mutex);
    ac::g_state.lua.depotKeys.clear();
    ac::g_state.lua.retiredDepotKeys.clear();
    ac::g_state.lua.accessTokens.clear();
    ac::g_state.lua.manifestOverrides.clear();
    ac::g_state.lua.ownedAppIds.clear();
    ac::g_state.lua.familySharedAppIds.clear();
    ac::g_state.lua.bannerFamilyAppIds.clear();
    ac::g_state.lua.spoofedAppIds.clear();
    ac::g_state.lua.familyLenderAppIds.clear();
    ac::g_state.lua.mapDerivedFamilyAppIds.clear();
    ac::g_state.lua.libraryAppIds.clear();
    ac::g_state.lua.fileContributions.clear();
    ac::g_state.lua.depotRefCount.clear();
    ac::g_state.lua.libraryRefCount.clear();
    ac::g_state.lua.eticketUrl.clear();
    ac::g_state.lua.pendingAdditions.clear();
    ac::g_state.lua.pendingRemovals.clear();
    ac::g_state.lua.currentFile.clear();
}

} // namespace

void RetiredDepotKeysTest() {
    namespace ld = ac::luadata;

    // 1. Unloading a Lua moves non-empty depot keys into retiredDepotKeys
    //    while removing active ownership/config. Empty-key app entries are not retired.
    {
        ResetLuaState();
        ld::BeginFile("250900.lua");
        ld::RecordDepot(250900, "");
        ld::RecordDepot(250905, kKeyA);
        ld::RecordDepot(250908, kKeyB);
        ld::EndFile();

        CHECK(ld::IsConfigured(250905));
        CHECK(!ld::RetiredDepotKeyHex(250905).has_value());

        ld::UnloadFile("250900.lua");

        CHECK(!ld::IsConfigured(250900));
        CHECK(!ld::IsConfigured(250905));
        CHECK(!ld::DepotKeyHex(250905).has_value());
        CHECK(!ld::RetiredDepotKeyHex(250900).has_value());
        CHECK(ld::RetiredDepotKeyHex(250905).has_value());
        CHECK_EQ(*ld::RetiredDepotKeyHex(250905), std::string(kKeyA));
        CHECK(ld::RetiredDepotKeyHex(250908).has_value());
        CHECK_EQ(*ld::RetiredDepotKeyHex(250908), std::string(kKeyB));
    }

    // 2. Shared depot across two Lua files: unloading one keeps the depot active
    //    and does not retire it until the last reference drops to zero.
    {
        ResetLuaState();
        ld::BeginFile("a.lua");
        ld::RecordDepot(250905, kKeyA);
        ld::EndFile();
        ld::BeginFile("b.lua");
        ld::RecordDepot(250905, kKeyA);
        ld::EndFile();

        ld::UnloadFile("a.lua");
        CHECK(ld::DepotKeyHex(250905).has_value());
        CHECK(!ld::RetiredDepotKeyHex(250905).has_value());

        ld::UnloadFile("b.lua");
        CHECK(!ld::DepotKeyHex(250905).has_value());
        CHECK(ld::RetiredDepotKeyHex(250905).has_value());
        CHECK_EQ(*ld::RetiredDepotKeyHex(250905), std::string(kKeyA));
    }

    // 3. Re-adding a Lua (or partial DLC edit: UnloadFile + re-parse keeping one depot)
    //    clears the tombstone for re-added depots and leaves only removed ones retired.
    {
        ResetLuaState();
        ld::BeginFile("250900.lua");
        ld::RecordDepot(250905, kKeyA);
        ld::RecordDepot(250908, kKeyB);
        ld::EndFile();

        ld::UnloadFile("250900.lua");
        ld::BeginFile("250900.lua");
        ld::RecordDepot(250905, kKeyA);
        ld::EndFile();

        CHECK(ld::DepotKeyHex(250905).has_value());
        CHECK(!ld::RetiredDepotKeyHex(250905).has_value());
        CHECK(!ld::DepotKeyHex(250908).has_value());
        CHECK(ld::RetiredDepotKeyHex(250908).has_value());
        CHECK_EQ(*ld::RetiredDepotKeyHex(250908), std::string(kKeyB));
    }

    // 4. Seeding from disk skips empty keys and never shadows active keys;
    //    pruning removes every depot absent from the keep set.
    {
        ResetLuaState();
        ld::BeginFile("250900.lua");
        ld::RecordDepot(250905, kKeyA);
        ld::EndFile();

        ld::SeedRetiredDepotKeys({
            {250905, kKeyB}, // active -> ignored
            {250908, kKeyB}, // retired -> kept
            {250911, kKeyA}, // retired -> kept
            {250912, ""},    // empty -> ignored
        });

        CHECK(!ld::RetiredDepotKeyHex(250905).has_value());
        CHECK(ld::RetiredDepotKeyHex(250908).has_value());
        CHECK(ld::RetiredDepotKeyHex(250911).has_value());
        CHECK(!ld::RetiredDepotKeyHex(250912).has_value());

        const std::size_t pruned = ld::PruneRetiredDepotKeys(std::unordered_set<ac::steam::AppId>{250908});
        CHECK_EQ(pruned, std::size_t{1});
        CHECK(ld::RetiredDepotKeyHex(250908).has_value());
        CHECK(!ld::RetiredDepotKeyHex(250911).has_value());

        const auto snap = ld::RetiredDepotKeysSnapshot();
        CHECK_EQ(snap.size(), std::size_t{1});
        CHECK_EQ(snap.at(250908), std::string(kKeyB));
    }

    ResetLuaState();
}

void RetiredDepotKeysCodecTest() {
    namespace codec = ac::retiredkeys;

    // 1. Deterministic serialize (sorted by depotId) and round-trip parse.
    {
        const std::unordered_map<ac::steam::AppId, std::string> input = {
            {250911, kKeyB},
            {250905, kKeyA},
        };
        const std::string json = codec::SerializeJson(input);
        CHECK_EQ(json,
                 std::string("{\"version\":1,\"keys\":{\"250905\":\"") + kKeyA + "\",\"250911\":\"" + kKeyB + "\"}}");

        const auto parsed = codec::ParseJson(json);
        CHECK(parsed.has_value());
        CHECK_EQ(parsed->size(), std::size_t{2});
        CHECK_EQ(parsed->at(250905), std::string(kKeyA));
        CHECK_EQ(parsed->at(250911), std::string(kKeyB));
    }

    // 2. Pretty-printed JSON (as Rust serde_json produces) + skips malformed entries.
    {
        const std::string pretty = "{\n"
                                   "  \"version\": 1,\n"
                                   "  \"keys\": {\n"
                                   "    \"250905\": \"" +
                                   std::string(kKeyA) +
                                   "\",\n"
                                   "    \"0\": \"" +
                                   std::string(kKeyB) +
                                   "\",\n"
                                   "    \"notanumber\": \"" +
                                   std::string(kKeyB) +
                                   "\",\n"
                                   "    \"250908\": \"not-hex\",\n"
                                   "    \"250909\": \"abc\",\n"
                                   "    \"250911\": \"\"\n"
                                   "  }\n"
                                   "}\n";
        const auto parsed = codec::ParseJson(pretty);
        CHECK(parsed.has_value());
        CHECK_EQ(parsed->size(), std::size_t{1});
        CHECK_EQ(parsed->at(250905), std::string(kKeyA));
    }

    // 3. Empty keys object is valid; corrupt / missing keys object returns nullopt.
    {
        const auto empty = codec::ParseJson("{\"version\":1,\"keys\":{}}");
        CHECK(empty.has_value());
        CHECK(empty->empty());

        CHECK(!codec::ParseJson("").has_value());
        CHECK(!codec::ParseJson("{broken").has_value());
        CHECK(!codec::ParseJson("{\"version\":1}").has_value());
    }

    // 4. ACF depot extraction collects both InstalledDepots and MountedDepots,
    //    ignoring unrelated sections such as UserConfig.
    {
        const std::string acf = "\"AppState\"\n"
                                "{\n"
                                "\t\"appid\"\t\t\"250900\"\n"
                                "\t\"StateFlags\"\t\t\"4\"\n"
                                "\t\"InstalledDepots\"\n"
                                "\t{\n"
                                "\t\t\"250902\"\n"
                                "\t\t{\n"
                                "\t\t\t\"manifest\"\t\t\"4994611894646808503\"\n"
                                "\t\t\t\"size\"\t\t\"500000\"\n"
                                "\t\t}\n"
                                "\t\t\"250905\"\n"
                                "\t\t{\n"
                                "\t\t\t\"manifest\"\t\t\"1709017229885880564\"\n"
                                "\t\t\t\"size\"\t\t\"100000\"\n"
                                "\t\t}\n"
                                "\t}\n"
                                "\t\"MountedDepots\"\n"
                                "\t{\n"
                                "\t\t\"250902\"\t\t\"4994611894646808503\"\n"
                                "\t\t\"250908\"\t\t\"7333987924869605149\"\n"
                                "\t}\n"
                                "\t\"UserConfig\"\n"
                                "\t{\n"
                                "\t\t\"999999\"\t\t\"ignored\"\n"
                                "\t}\n"
                                "}\n";
        std::unordered_set<ac::steam::AppId> depots;
        codec::ExtractAcfReferencedDepots(acf, depots);
        CHECK_EQ(depots.size(), std::size_t{3});
        CHECK(depots.count(250902) == 1);
        CHECK(depots.count(250905) == 1);
        CHECK(depots.count(250908) == 1);
        CHECK(depots.count(250900) == 0);
        CHECK(depots.count(999999) == 0);
    }
}
