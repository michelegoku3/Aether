#include "cases.h"
#include "diagnostics/HookTelemetry.h"

void HookTelemetryTest() {
    // Counters & anomaly snapshot
    {
        ac::telemetry::State state;
        state.RecordCall(ac::telemetry::HookId::SpawnProcess);
        state.RecordCall(ac::telemetry::HookId::BuildSpawnEnvBlock);
        state.RecordEffective(ac::telemetry::HookId::BuildSpawnEnvBlock);
        state.RecordAnomaly(ac::telemetry::HookId::BuildSpawnEnvBlock, "unexpected-overlay-gameid");

        const auto snap = state.Snapshot();
        CHECK_EQ(snap.totalAnomalies, 1u);
        CHECK_EQ(snap.lastAnomaly, std::string("BuildSpawnEnvBlock: unexpected-overlay-gameid"));

        const auto& spawn = snap.hooks[static_cast<std::size_t>(ac::telemetry::HookId::SpawnProcess)];
        CHECK_EQ(std::string(spawn.name), std::string("SpawnProcess"));
        CHECK_EQ(spawn.calls, 1u);
        CHECK_EQ(spawn.effective, 0u);
        CHECK_EQ(spawn.anomalies, 0u);

        const auto& env = snap.hooks[static_cast<std::size_t>(ac::telemetry::HookId::BuildSpawnEnvBlock)];
        CHECK_EQ(std::string(env.name), std::string("BuildSpawnEnvBlock"));
        CHECK_EQ(env.calls, 1u);
        CHECK_EQ(env.effective, 1u);
        CHECK_EQ(env.anomalies, 1u);
    }

    // ValidateSpawnProcessArgs
    {
        const std::uint64_t validGameId = 4001890u;
        const std::uint64_t zeroGameId = 0u;
        CHECK(ac::telemetry::ValidateSpawnProcessArgs("game.exe", &validGameId) == nullptr);
        CHECK_EQ(std::string(ac::telemetry::ValidateSpawnProcessArgs(nullptr, &validGameId)), std::string("empty-exe"));
        CHECK_EQ(std::string(ac::telemetry::ValidateSpawnProcessArgs("", &validGameId)), std::string("empty-exe"));
        CHECK_EQ(std::string(ac::telemetry::ValidateSpawnProcessArgs("game.exe", nullptr)), std::string("null-gameid"));
        CHECK_EQ(std::string(ac::telemetry::ValidateSpawnProcessArgs("game.exe", &zeroGameId)),
                 std::string("zero-appid"));
    }

    // ValidateBuildSpawnEnvParams
    {
        ac::presence::SpawnEnvParams params;
        params.gameId = 480u;
        params.overlayGameId = 480u;

        // Valid during spoofed session
        CHECK(ac::telemetry::ValidateBuildSpawnEnvParams(&params, 4001890u) == nullptr);

        // Already patched to realAppId is also valid
        params.overlayGameId = 4001890u;
        CHECK(ac::telemetry::ValidateBuildSpawnEnvParams(&params, 4001890u) == nullptr);

        // No-op when not in a spoofed session
        CHECK(ac::telemetry::ValidateBuildSpawnEnvParams(nullptr, 0u) == nullptr);
        CHECK(ac::telemetry::ValidateBuildSpawnEnvParams(nullptr, 480u) == nullptr);

        // Drift detection: null params, shifted gameId, or shifted overlayGameId
        CHECK_EQ(std::string(ac::telemetry::ValidateBuildSpawnEnvParams(nullptr, 4001890u)),
                 std::string("null-params"));

        params.gameId = 999999u;
        params.overlayGameId = 480u;
        CHECK_EQ(std::string(ac::telemetry::ValidateBuildSpawnEnvParams(&params, 4001890u)),
                 std::string("unexpected-gameid"));

        params.gameId = 480u;
        params.overlayGameId = 0u;
        CHECK_EQ(std::string(ac::telemetry::ValidateBuildSpawnEnvParams(&params, 4001890u)),
                 std::string("unexpected-overlay-gameid"));
    }

    // ValidateAchievementCallbackArgs
    {
        const std::uint64_t payload = 4001890u;
        // Non-achievement callback is ignored
        CHECK(ac::telemetry::ValidateAchievementCallbackArgs(12345, nullptr, 0) == nullptr);
        // Valid achievement callback
        CHECK(ac::telemetry::ValidateAchievementCallbackArgs(ac::constants::achievement_cb::kUserStatsReceived,
                                                             &payload, sizeof(payload)) == nullptr);
        // Null or short achievement callback payload
        CHECK_EQ(std::string(ac::telemetry::ValidateAchievementCallbackArgs(
                     ac::constants::achievement_cb::kUserStatsReceived, nullptr, sizeof(payload))),
                 std::string("null-data"));
        CHECK_EQ(std::string(ac::telemetry::ValidateAchievementCallbackArgs(
                     ac::constants::achievement_cb::kUserAchievementStored, &payload, 4)),
                 std::string("short-payload"));
    }
}
