#include "cases.h"

#include <cstdint>
#include <string>

#include "core/PayloadConfig.h"

void PayloadConfigTest() {
    using namespace ac::payloadcfg;

    // Formatting and parsing round-trips.
    CHECK_EQ(FormatFeatures(kFeatureNone), std::string("none"));
    CHECK_EQ(FormatFeatures(kFeatureEos), std::string("eos"));
    CHECK_EQ(FormatFeatures(kFeatureAchievements), std::string("achievements"));
    CHECK_EQ(FormatFeatures(kFeatureEos | kFeatureAchievements), std::string("eos,achievements"));

    CHECK_EQ(ParseFeatures("none"), kFeatureNone);
    CHECK_EQ(ParseFeatures(""), kFeatureNone);
    CHECK_EQ(ParseFeatures("eos"), kFeatureEos);
    CHECK_EQ(ParseFeatures("achievements"), kFeatureAchievements);
    CHECK_EQ(ParseFeatures("eos,achievements"), kFeatureEos | kFeatureAchievements);
    CHECK_EQ(ParseFeatures("achievements, eos"), kFeatureEos | kFeatureAchievements);
    CHECK_EQ(ParseFeatures("3"), kFeatureEos | kFeatureAchievements);
    CHECK_EQ(ParseFeatures("unknown,achievements"), kFeatureAchievements);

    // Mapping name is deterministic and scoped to Local\.
    CHECK(ConfigMappingName(1234u) == L"Local\\AetherPayloadCfg_1234");

    // Validation requires magic and version.
    LaunchConfig valid{};
    valid.magic = kPayloadConfigMagic;
    valid.version = kPayloadConfigVersion;
    valid.appId = 1091500u;
    valid.features = kFeatureAchievements;
    CHECK(IsValidConfig(valid));

    LaunchConfig badMagic = valid;
    badMagic.magic = 0xDEADBEEFu;
    CHECK(!IsValidConfig(badMagic));

    LaunchConfig badVer = valid;
    badVer.version = 99u;
    CHECK(!IsValidConfig(badVer));

    // Precedence: valid mapping beats env, env beats default, invalid mapping falls back to env.
    {
        const auto resolved = ResolveConfig(true, valid, true, kFeatureEos, 480u);
        CHECK_EQ(resolved.config.appId, 1091500u);
        CHECK_EQ(resolved.config.features, kFeatureAchievements);
        CHECK_EQ(std::string(resolved.source), std::string("shm"));
    }
    {
        const auto resolved = ResolveConfig(true, badMagic, true, kFeatureAchievements, 730u);
        CHECK_EQ(resolved.config.appId, 730u);
        CHECK_EQ(resolved.config.features, kFeatureAchievements);
        CHECK_EQ(std::string(resolved.source), std::string("env"));
    }
    {
        const auto resolved = ResolveConfig(false, LaunchConfig{}, false, kFeatureNone, 0u);
        CHECK_EQ(resolved.config.appId, 0u);
        CHECK_EQ(resolved.config.features, kFeatureEos);
        CHECK_EQ(std::string(resolved.source), std::string("default"));
    }
    // Explicit "none" in env disables all features instead of falling back to default EOS.
    {
        const auto resolved = ResolveConfig(false, LaunchConfig{}, true, kFeatureNone, 555u);
        CHECK_EQ(resolved.config.appId, 555u);
        CHECK_EQ(resolved.config.features, kFeatureNone);
        CHECK_EQ(std::string(resolved.source), std::string("env"));
    }

    // Launch feature selection policy: EOS vs Achievements isolation.
    CHECK_EQ(ComputePayloadFeatures(false, true, false, false), kFeatureNone);
    CHECK_EQ(ComputePayloadFeatures(false, true, false, true), kFeatureAchievements);
    CHECK_EQ(ComputePayloadFeatures(true, true, false, false), kFeatureEos);
    CHECK_EQ(ComputePayloadFeatures(true, true, false, true), kFeatureEos | kFeatureAchievements);
    // Foreign OnlineFix / UCO2 crack stays on Level 2 watcher (no payload injection).
    CHECK_EQ(ComputePayloadFeatures(false, true, true, true), kFeatureNone);
    // Unmanaged apps never get payload injection.
    CHECK_EQ(ComputePayloadFeatures(true, false, false, true), kFeatureNone);
}
