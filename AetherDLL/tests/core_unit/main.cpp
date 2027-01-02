#include "cases.h"

#include <iostream>
#include <utility>

// Single dispatch table for all core unit suites: ctest runs one case per
// process (isolation + per-case timeouts), while no argument runs everything
// in one process for local iteration.
int main(int argc, char** argv) {
    static constexpr std::pair<const char*, void (*)()> kCases[] = {
        {"strings", Strings},
        {"paths", Paths},
        {"policy", Policy},
        {"worker", Worker},
        {"budget", Budget},
        {"settings", Settings},
        {"registry", Registry},
        {"workers", Workers},
        {"schema_buckets", SchemaBuckets},
        {"workers_reap_slow", WorkersReapSlow},
        {"workers_race", WorkersShutdownRace},
        {"netpacket", NetPacket},
        {"sentinel", Sentinel},
        {"structguard", StructGuard},
        {"gamesplayed_format", GamesPlayedFormatTest},
        {"donorpool", DonorPoolTest},
        {"donorpool_learning", DonorPoolLearningTest},
        {"donorpool_snapshot", DonorPoolSnapshotTest},
        {"schema_cache", SchemaCacheTest},
        {"schema_cache_restore", SchemaCacheRestore},
        {"schema_transcription", SchemaTranscription},
        {"donor_probe", DonorProbeTest},
        {"keyvalues", KeyValuesTest},
        {"vdftext", VdfTextTest},
        {"jsonutil_escapes", JsonEscapesTest},
        {"manifest_identity", ManifestIdentityTest},
        {"ipcreply", IpcReplyTest},
        {"snapshot_merge", SnapshotMergeTest},
        {"ttlcache", TtlCacheTest},
        {"hexcodec", HexCodecTest},
        {"signature", SignatureTest},
        {"ipcspec", IpcSpecParseTest},
        {"jsonwriter", JsonWriterTest},
        {"manifest_contract", ManifestContractTest},
        {"acfowner", AcfOwnerTest},
        {"installeddepots", InstalledDepotsTest},
        {"ownership", OwnershipDecisionTest},
        {"loginusers", LoginUsersTest},
        {"steamuicss", SteamUiCssTest},
        {"steamuipatch", SteamUiPatchTest},
        {"callbackcopy", CallbackCopyTest},
        {"memory", MemoryRangeTest},
        {"payloadattest", PayloadAttestTest},
        {"productinfo_queue", ProductInfoQueueTest},
        {"hubcap_key", HubcapKeyPolicyTest},
        {"steam_beta", SteamBetaChannelTest},
        {"startup_notice_policy", StartupNoticePolicyTest},
        {"overview", AppOverviewTest},
        {"depot_plan", DepotPlanTest},
        {"package_seed", PackageSeedTest},
        {"license_dispatch", LicenseDispatchTest},
        {"recheck", RecheckTest},
        {"achievement_state", AchievementState},
        {"achievement_bitfield", AchievementBitfield},
        {"achievement_prefetch", AchievementPrefetchPolicyTest},
        {"achievement_schema", AchievementSchema},
        {"achievement_export", AchievementExport},
        {"achievement_policy", AchievementPolicy},
        {"family_banner", FamilyBannerTest},
        {"family_lender", FamilyLenderTest},
        {"pattern_state", PatternStateParseTest},
        {"pattern_sidecar", PatternSidecarTest},
        {"signature_scan", SignatureScanTest},
        {"send_origin", SendOriginPolicyTest},
        {"retired_depot_keys", RetiredDepotKeysTest},
        {"retired_depot_keys_codec", RetiredDepotKeysCodecTest},
        {"uninstall_cleanup", UninstallCleanupPolicyTest},
        {"presence_session", PresenceSessionTest},
        {"launch_policy", LaunchPolicyTest},
        {"invite_rewriter", InviteRewriterTest},
        {"hook_telemetry", HookTelemetryTest},
        {"cloud_sync_trigger", CloudSyncTriggerTest},
        {"store_cdp", StoreCdpTest},
        {"store_ui_policy", StoreUiPolicyTest},
        {"ticket_reply_policy", TicketReplyPolicyTest},
        {"ticket_warmup_policy", TicketWarmupPolicyTest},
        {"ticket_forge_policy", TicketForgePolicyTest},
        {"workshop_acf", WorkshopAcfTest},
        {"stats_bin_policy", StatsBinPolicyTest},
        {"cloud_gate", CloudGateTest},
        {"loader_diagnostics", LoaderDiagnosticsTest},
        {"conflicting_scripts", ConflictingScriptsTest},
#ifdef AETHER_HAVE_PROTO
        {"achievement_service", AchievementServiceWire},
        {"gamesplayed_order", GamesPlayedOrderTest},
#endif
#ifdef AETHER_HAVE_LUA
        {"lua_bindings_protection", LuaBindingsProtectionTest},
#endif
    };
    try {
        if (argc == 1) {
            for (const auto& [name, fn] : kCases) {
                fn();
                std::cout << name << ": PASS\n";
            }
            return 0;
        }
        CHECK(argc == 2);
        const std::string test = argv[1];
        if (test == "workers_process_exit") {
            WorkersProcessExit();
            std::cout << test << ": PASS\n";
            return 0;
        }
        for (const auto& [name, fn] : kCases) {
            if (test == name) {
                fn();
                std::cout << test << ": PASS\n";
                return 0;
            }
        }
        CHECK(false);
        return 1;
    } catch (const std::exception& e) {
        std::cerr << e.what() << '\n';
        return 1;
    }
}
