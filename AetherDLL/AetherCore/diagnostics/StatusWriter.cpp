#include "pch.h"
#include "diagnostics/StatusWriter.h"

#include "utils/CoalescingWorker.h"
#include <ctime>
#include <fstream>
#include <string>
#include <vector>

#include "core/AbiSentinel.h"
#include "core/AetherCoreState.h"
#include "core/HookManager.h"
#include "core/Logger.h"
#include "core/NetPacketAbi.h"
#include "core/StructGuard.h"
#include "credentials/CredentialStore.h"
#include "hooks/aetheronline/OnlinePayload.h"
#include "hooks/aetheronline/PresenceSession.h"
#include "hooks/ipc/PipeWatch.h"
#include "hooks/license/LicenseManager.h"
#include "hooks/steamui/AppOverviewHooks.h"
#include "hooks/wire/AchievementModule.h"
#include "hooks/wire/AchievementUi.h"
#include "network/EticketFetcher.h"
#include "scripting/LuaData.h"
#include "security/HubcapKeyCheck.h"
#include "utils/DeskPaths.h"
#include "utils/IpcSpec.h"
#include "utils/JsonWriter.h"
#include "utils/WinFile.h"

namespace ac::status {
namespace {

constexpr const char* kModule = "StatusWriter";
// Pinned DLL: intentionally process-lifetime allocation, so CRT detach never
// invokes a joining std::thread destructor. Stop is only called explicitly.
utils::CoalescingWorker* s_worker = nullptr;

std::string ResolveSelfBuildTime() {
    const auto* base = reinterpret_cast<const BYTE*>(g_state.selfModule);
    if (base) {
        const auto* dos = reinterpret_cast<const IMAGE_DOS_HEADER*>(base);
        if (dos->e_magic == IMAGE_DOS_SIGNATURE && dos->e_lfanew > 0) {
            const auto* nt = reinterpret_cast<const IMAGE_NT_HEADERS*>(base + dos->e_lfanew);
            if (nt->Signature == IMAGE_NT_SIGNATURE && nt->FileHeader.TimeDateStamp != 0) {
                const std::time_t ts = static_cast<std::time_t>(nt->FileHeader.TimeDateStamp);
                std::tm localTm{};
                if (localtime_s(&localTm, &ts) == 0) {
                    char buf[32]{};
                    if (std::strftime(buf, sizeof(buf), "%Y-%m-%d %H:%M:%S", &localTm) > 0) {
                        return buf;
                    }
                }
            }
        }
    }
    return __DATE__ " " __TIME__;
}

void WriteBuildAndPatternSection(jsonw::Writer& w) {
    // hooks_missed_list entries carry their reason ("Name (reason)"): the
    // field is a string list, but consumers that parse hook names must expect
    // this shape, not a bare name.
    w.Int64("schema_version", 9);
    w.Int64("ts", static_cast<long long>(std::time(nullptr)));

    w.Str("build_id", g_state.buildId);
    w.Str("build_config",
#ifdef AETHERCORE_RELEASE
          "Release"
#else
          "Debug"
#endif
    );
    w.Str("build_time", ResolveSelfBuildTime());
    std::lock_guard lock(g_state.statusMetadataMutex);
    w.Str("steamclient_attach", g_state.steamclientAttach);
    // Empty on the stable client; the branch name ("publicbeta") on a beta one.
    w.Str("steam_beta_branch", g_state.steamBetaBranch);
    w.Str("steamclient_sha", g_state.steamclientSha);
    w.Bool("steamclient_toml_found", g_state.steamclientTomlFound);
    w.Str("steamclient_pattern_source", g_state.steamclientPatternSource);
    w.UInt64("steamclient_pattern_version", g_state.steamclientPatternVersion);
    w.Str("steamui_sha", g_state.steamuiSha);
    w.Str("steamui_attach", g_state.steamuiAttach);
    w.Bool("steamui_toml_found", g_state.steamuiTomlFound);
    w.Str("steamui_pattern_source", g_state.steamuiPatternSource);
    w.UInt64("steamui_pattern_version", g_state.steamuiPatternVersion);
    w.UInt64("steamclientipc_pattern_version", g_state.steamclientIpcPatternVersion);
    w.Str("pattern_index_source", g_state.patternIndexSource);
}

void WriteAbiSection(jsonw::Writer& w, const HookManager::StatusSnapshot& hooks,
                     const telemetry::SnapshotData& hookTelemetry, const std::vector<diag::Entry>& diagnostics) {
    std::size_t wireEresultEvents = 0;
    std::size_t wireAccessDeniedEvents = 0;
    std::size_t wireTransportCandidateEvents = 0;
    std::size_t cloudBlockedEvents = 0;
    for (const auto& event : diagnostics) {
        if (event.category == "wire_eresult") {
            ++wireEresultEvents;
            if (event.detail.find("label=AccessDenied") != std::string::npos) {
                ++wireAccessDeniedEvents;
            }
            if (event.detail.find("class=transport_or_provider_candidate") != std::string::npos) {
                ++wireTransportCandidateEvents;
            }
        }
        if (event.category == "cloud_state_blocked" || event.category == "cloud_close_blocked" ||
            event.category == "cloud_last_sync_blocked" || event.category == "cloud_ui_blocked" ||
            event.category == "cloud_ui_sync_blocked") {
            ++cloudBlockedEvents;
        }
    }

    w.Str("netpacket_abi_layout", abi::netpkt::LayoutName());
    w.UInt64("netpacket_abi_data_off", abi::netpkt::ResolvedDataOffset());
    w.Bool("netpacket_abi_resolved", abi::netpkt::IsResolved());
    w.Int64("netpacket_abi_probe_attempts", abi::netpkt::ProbeAttempts());
    w.Int64("netpacket_abi_confirmations", abi::netpkt::ProbeConfirmations());
    w.Int64("netpacket_abi_write_rejects", abi::netpkt::WriteRejects());
    w.Str("netpacket_abi_hint_source", abi::netpkt::HintSource());
    w.UInt64("sentinel_verified_count", abi::sentinel::VerifiedCount());
    w.UInt64("sentinel_rejected_count", abi::sentinel::RejectedCount());
    w.UInt64("abi_struct_rejects", abi::guard::RejectionCount());
    w.SizeT("abi_table_fields_checked", abi::guard::TableFieldsChecked());
    w.Bool("abi_layout_contradicted", abi::guard::LayoutContradicted());
    w.UInt64("abi_anomaly_count", hookTelemetry.totalAnomalies);
    w.Str("abi_last_anomaly", hookTelemetry.lastAnomaly);
    std::size_t benignMisses = 0;
    for (const auto& m : hooks.missed) {
        if (IsBenignMiss(m.reason))
            ++benignMisses;
    }
    w.SizeT("hooks_installed_count", hooks.installed.size());
    w.SizeT("hooks_missed_count", hooks.missed.size() - benignMisses);
    w.SizeT("hooks_alias_count", benignMisses);
    w.SizeT("wire_eresult_events", wireEresultEvents);
    w.SizeT("wire_access_denied_events", wireAccessDeniedEvents);
    w.SizeT("wire_transport_candidate_events", wireTransportCandidateEvents);
    w.SizeT("cloud_blocked_events", cloudBlockedEvents);
}

void WriteLibraryAndOverviewSection(jsonw::Writer& w) {
    w.Bool("package0_captured", g_state.pPackage0.load() != nullptr);
    w.Bool("package0_published", g_state.package0Published.load());
    w.Bool("license_refresh_pending", g_state.licenseRefreshPending.load());
    w.Bool("config_store_user_local_captured", g_state.pConfigStoreUserLocal.load() != nullptr);
    w.SizeT("config_store_cached_app_tickets", credential::CachedConfigStoreTicketCount());
    w.SizeT("lua_files_loaded", luadata::LoadedFileCount());
    w.SizeT("configured_depots", luadata::ConfiguredDepotCount());
    // Library membership populations. `configured_depots` above is the universe:
    // every configured id (app roots and depots). `owned`, `spoofed` and real
    // `family_shared` are disjoint subsets of it; an id in none of the three is
    // either configured but not classified yet (Steam never asked) or a listed
    // banner app, which `banner_family` counts on its own. `spoofed` is the set
    // Aether actually manages; `owned` is Steam's own and Aether must leave the
    // answer alone; a real `family_shared` keeps the lender banner and Valve's
    // state, while `banner_family` keeps the banner and Aether's answer.
    // `package0_app_ids` is the license itself: when it equals configured_depots
    // the seed ran, and any card still missing is an AppInfo problem, not a
    // membership one.
    w.SizeT("membership_library_roots", luadata::LibraryAppCount());
    w.SizeT("membership_owned", luadata::OwnedCount());
    w.SizeT("membership_spoofed", luadata::SpoofedCount());
    w.SizeT("membership_family_shared", luadata::FamilySharedCount());
    w.SizeT("membership_banner_family", luadata::BannerFamilyCount());
    w.SizeT("package0_app_ids", hooks::LicenseManager::Package0AppCount());

    // SteamUI app-overview layer: every card observed, every repair, and why a
    // write was refused. `unproven` means the layout was never confirmed, so
    // nothing was written; `rejected:<reason>` means the object did not match
    // the compiled prefix and the layer is off for this session.
    w.UInt64("overview_fills", g_state.overview.fills.load(std::memory_order_relaxed));
    w.UInt64("overview_writes", g_state.overview.writes.load(std::memory_order_relaxed));
    w.UInt64("overview_clears", g_state.overview.clears.load(std::memory_order_relaxed));
    w.UInt64("overview_restores", g_state.overview.restores.load(std::memory_order_relaxed));
    w.UInt64("overview_rejects", g_state.overview.rejects.load(std::memory_order_relaxed));
    {
        // `overview_retired` is how many removals are still waiting for their
        // card to be rebuilt or restored; a steady non-zero value after a re-add
        // means the restore pass could not find the object. `overview_hidden` is
        // how many cards were taken back and are waiting for their `.lua` to
        // come back.
        std::lock_guard lock(g_state.overview.stampMutex);
        w.SizeT("overview_retired", g_state.overview.retired.size());
        w.SizeT("overview_hidden", g_state.overview.hidden.size());
    }
    {
        std::lock_guard lock(g_state.statusMetadataMutex);
        const bool latched = g_state.overview.latched.load(std::memory_order_acquire);
        w.Str("overview_probe", latched                               ? "latched"
                                : g_state.overview.lastReject.empty() ? "unproven"
                                                                      : "rejected:" + g_state.overview.lastReject);
    }
    // Recheck layer: every id handed to the client, what is still queued, and
    // whether the pair that asks exists at all. `no-source` is the honest answer
    // while the queue has work but MarkAppChange never ran, because the drain
    // will not invent an owner; `unsupported` wins over it, since a missing pair
    // makes both cases permanent.
    w.UInt64("overview_rechecks", g_state.overview.recheckCalls.load(std::memory_order_relaxed));
    std::size_t recheckPending = 0;
    {
        std::lock_guard lock(g_state.overview.recheckMutex);
        recheckPending = g_state.overview.rechecks.Size();
    }
    const bool appChangeSourceKnown = g_state.overview.appChangeSource.load(std::memory_order_acquire) != nullptr;
    w.SizeT("overview_recheck_pending", recheckPending);
    w.Str("recheck_state", !hooks::steamui::AppRecheckSupported()         ? "unsupported"
                           : recheckPending != 0 && !appChangeSourceKnown ? "no-source"
                                                                          : "ready");
    // The per-app update check the drain runs after that notification. `ready`
    // needs both the pattern and the manager the BuildDepotDependency hook
    // captured; without either, a moved pin keeps the action of the state Steam
    // last computed until the app is launched.
    w.UInt64("overview_update_checks", g_state.overview.updateChecks.load(std::memory_order_relaxed));
    w.Str("update_check_state", g_state.overview.clientCheckAppForUpdate.load(std::memory_order_acquire) != nullptr &&
                                        g_state.overview.clientAppManager.load(std::memory_order_acquire) != nullptr
                                    ? "ready"
                                    : "unsupported");
    // Restore layer: whether a card Aether took back can be put back when its
    // `.lua` returns. `no-controller` means the client never ran the lookup the
    // owner is learned from; `no-shape` means the returned object never matched
    // the compiled prefix twice, so nothing is written on a guess.
    w.Str("restore_state", !hooks::steamui::AppRestoreSupported()                                      ? "unsupported"
                           : g_state.overview.appController.load(std::memory_order_acquire) == nullptr ? "no-controller"
                           : !g_state.overview.lookupLatched.load(std::memory_order_acquire)           ? "no-shape"
                                                                                                       : "ready");
}

void WriteAchievementSection(jsonw::Writer& w) {
    // Client achievement page (service path): every request pair seen, every
    // schema captured, and what happened to the user-state reply. `last_reason`
    // names the outcome: `rebuilt`, `no-schema`/`no-state` (the reply was held
    // for a later delivery), `not-managed`, `too-large`, `off`.
    w.UInt64("achievement_service_calls", g_state.achievements.ui.calls.load(std::memory_order_relaxed));
    w.UInt64("achievement_schemas", g_state.achievements.ui.schemasCaptured.load(std::memory_order_relaxed));
    w.UInt64("achievement_rebuilt", g_state.achievements.ui.rebuilt.load(std::memory_order_relaxed));
    w.UInt64("achievement_passthrough", g_state.achievements.ui.passthrough.load(std::memory_order_relaxed));
    w.UInt64("achievement_held", g_state.achievements.ui.heldCount.load(std::memory_order_relaxed));
    w.UInt64("achievement_delivered", g_state.achievements.ui.delivered.load(std::memory_order_relaxed));
    w.UInt64("achievement_progress_values", g_state.achievements.ui.progressValues.load(std::memory_order_relaxed));
    w.UInt64("achievement_schemas_written", g_state.achievements.ui.schemaFilesWritten.load(std::memory_order_relaxed));
    w.UInt64("achievement_schemas_prefetched",
             g_state.achievements.ui.prefetchRequests.load(std::memory_order_relaxed));
    w.Str("achievement_service_state", achieve::Enabled() ? "ready" : "off");
    std::lock_guard<std::mutex> lock(g_state.achievements.ui.mutex);
    w.Str("achievement_last_reason", g_state.achievements.ui.lastReason);
    w.SizeT("achievement_schemas_cached", g_state.achievements.ui.schemas.size());
    w.SizeT("achievement_states_cached", g_state.achievements.ui.states.size());
    w.SizeT("achievement_held_now", g_state.achievements.ui.held.size());
}

void WriteNetworkAndPresenceSection(jsonw::Writer& w, const Settings& settings) {
    w.SizeT("access_tokens", luadata::AccessTokenCount());
    w.SizeT("manifest_overrides", luadata::ManifestOverrideCount());
    w.Bool("eticket_backend_configured", !luadata::EticketUrl().empty());
    w.UInt64("eticket_mint_successes", g_state.eticketFetch.mintSuccessCount.load());
    w.UInt64("eticket_mint_failures", g_state.eticketFetch.mintFailureCount.load());
    w.SizeT("eticket_runtime_cache_entries", eticketfetch::CacheCount());
    w.SizeT("eticket_inflight", eticketfetch::InflightCount());
    w.UInt64("ticket_forge_successes", g_state.ticketForgeSuccessCount.load());
    w.UInt64("ticket_forge_failures", g_state.ticketForgeFailureCount.load());
    w.Str("manifest_fetch_production_route", "authenticated_hubcap_standalone");
    w.Str("hubcap_key_state", hubcapkey::StateName(static_cast<hubcapkey::State>(g_state.hubcapKeyState.load())));
    w.Int64("hubcap_key_checked_epoch", static_cast<long long>(g_state.hubcapKeyCheckedEpoch.load()));
    // Desk bridge: "stale" names a pointer whose folder is gone, which is what
    // turns every AetherData writer off for the session.
    w.Str("desk_bridge",
          deskpaths::BridgeStatusName(static_cast<deskpaths::BridgeStatus>(g_state.deskBridgeState.load())));
    w.Bool("online_payload_present", winfile::Exists(g_state.payloadDllPath));
    w.SizeT("online_payload_injected_pids", hooks::onlinepayload::InjectedPidCount());
    w.UInt64("online_payload_inject_successes", g_state.onlinePayload.injectSuccessCount.load());
    w.UInt64("online_payload_inject_failures", g_state.onlinePayload.injectFailureCount.load());
    w.SizeT("pipewatch_snapshots", pipewatch::SnapshotCount());
    w.SizeT("pipewatch_evictions", pipewatch::EvictionCount());
    // Do not read the maps while the init/retry thread is publishing them.
    const bool ipcLoaded = g_state.ipcSpec.loaded.load();
    std::size_t ipcEntries = 0, withFencepost = 0, withArgc = 0;
    if (ipcLoaded) {
        ipcEntries = g_state.ipcSpec.methods.size();
        for (const auto& [_, spec] : g_state.ipcSpec.methods) {
            if (spec.fencepost != 0)
                ++withFencepost;
            if (spec.argc != 0)
                ++withArgc;
        }
    }
    w.Bool("ipc_spec_loaded", ipcLoaded);
    w.SizeT("ipc_spec_entries", ipcEntries);
    w.SizeT("ipc_spec_methods_with_fencepost", withFencepost);
    w.SizeT("ipc_spec_methods_with_argc", withArgc);
    {
        std::lock_guard<std::mutex> lock(g_state.presence.mutex);
        w.UInt64("presence_playing_appid", g_state.presence.playingAppId);
        w.UInt64("presence_self_steamid", g_state.presence.selfSteamId);
        w.Bool("presence_have_template", g_state.presence.haveSelfTemplate);
        w.Bool("presence_inject_pending", g_state.presence.injectPending);
        w.UInt64("presence_inject_deliveries", g_state.presence.injectDeliverCount);
        w.UInt64("presence_inject_build_fails", g_state.presence.injectBuildFailCount);
        w.UInt64("presence_gamesplayed_tracks", g_state.presence.gamesPlayedTrackCount);
        w.UInt64("presence_extra_info_patches", g_state.presence.extraInfoPatchCount);
    }
    w.Bool("presence_inject_local", settings.presenceInjectLocal);
    w.Bool("presence_always_extra_info", settings.presenceAlwaysExtraInfo);
    w.Bool("presence_showonline_broadcast", settings.presenceShowOnlineBroadcast);
    w.Bool("presence_friend_appid_from_name", settings.presenceFriendAppIdFromName);
    w.Bool("library_owner_banner", settings.libraryOwnerBanner);
    w.SizeT("library_owner_banner_apps", settings.libraryOwnerBannerApps.size());
    w.UInt64("library_owner_banner_steamid", settings.libraryOwnerBannerSteamId);
    w.UInt64("aetheronline_real_appid", presence::RealAppId());
    w.UInt64("showonline_appid", presence::ShowOnlineAppId());
    w.UInt64("license_reload_forced_count", g_state.licenseReloadForcedCount.load());
    w.UInt64("license_reload_direct_count", g_state.licenseReloadDirectCount.load());
    w.SizeT("gamename_cache_size", g_state.gameName.nameCache.Size());
    w.SizeT("gamename_cache_hits", g_state.gameName.nameCache.HitCount());
    w.SizeT("gamename_cache_misses", g_state.gameName.nameCache.MissCount());
    w.SizeT("gamename_cache_evictions", g_state.gameName.nameCache.EvictionCount());
    w.SizeT("gamename_cache_negative", g_state.gameName.nameCache.NegativeCount());
}

void WriteListsSection(jsonw::Writer& w, const HookManager::StatusSnapshot& hooks,
                       const telemetry::SnapshotData& hookTelemetry, const std::vector<diag::Entry>& diagnostics) {
    w.StrArray("hooks_installed_list", hooks.installed);

    // Each entry carries its reason ("Name (address collision with another
    // hook)"): the status file is the only place a hook miss survives after
    // the log rotates, and "missed" alone could not distinguish a pattern
    // that the build does not have from a hook deliberately not applied.
    std::vector<std::string> missedTexts;
    missedTexts.reserve(hooks.missed.size());
    for (const auto& m : hooks.missed) {
        missedTexts.push_back(MissedHookText(m.name, m.reason, m.detail));
    }
    w.StrArray("hooks_missed_list", missedTexts);

    w.ObjectArray("hooks_runtime");
    for (const auto& entry : hookTelemetry.hooks) {
        w.RawObject("{\"hook\": \"" + jsonw::Escape(entry.name) + "\", \"calls\": " + std::to_string(entry.calls) +
                    ", \"effective\": " + std::to_string(entry.effective) +
                    ", \"anomalies\": " + std::to_string(entry.anomalies) + "}");
    }
    w.ArrayEnd();

    w.ObjectArray("diagnostics");
    for (const auto& d : diagnostics) {
        w.RawObject("{\"ts_ms\": " + std::to_string(d.timestampMs) + ", \"category\": \"" + jsonw::Escape(d.category) +
                    "\", \"detail\": \"" + jsonw::Escape(d.detail) + "\"}");
    }
    w.ArrayEnd();
}

} // namespace

static void WriteSnapshot(std::uint64_t requests) {
    // I-C: declarative emission via jsonw::Writer. JSON punctuation
    // (commas/indent/newlines) lives in the writer; only the field list is
    // here. The format stays byte-compatible with schema_version 9: the
    // "jsonwriter" suite golden test pins it character by character.
    const auto settings = Settings::Snapshot();
    const auto diagnostics = diag::Snapshot();
    const auto hooks = g_state.hookManager.Snapshot();
    const auto hookTelemetry = g_state.hookTelemetry.Snapshot();

    jsonw::Writer w;
    WriteBuildAndPatternSection(w);
    WriteAbiSection(w, hooks, hookTelemetry, diagnostics);
    WriteLibraryAndOverviewSection(w);
    WriteAchievementSection(w);
    WriteNetworkAndPresenceSection(w, *settings);
    WriteListsSection(w, hooks, hookTelemetry, diagnostics);

    const std::string path = g_state.aetherCoreDir + "\\status.json";
    if (winfile::WriteTextAtomically(path, w.Finish())) {
        AC_LOG_DEBUG(kModule, "Wrote %s (installed=%zu, missed=%zu, coalesced_requests=%llu).", path.c_str(),
                     hooks.installed.size(), hooks.missed.size(), static_cast<unsigned long long>(requests));
    } else {
        AC_LOG_WARN(kModule, "Failed to write %s.", path.c_str());
    }
}

void Start() {
    if (s_worker)
        return;
    s_worker = new utils::CoalescingWorker;
    s_worker->Start([](std::uint64_t requests) {
        try {
            WriteSnapshot(requests);
        } catch (const std::exception& e) {
            AC_LOG_WARN(kModule, "Snapshot failed: %s", e.what());
        } catch (...) {
            AC_LOG_WARN(kModule, "Snapshot failed: unknown exception.");
        }
    });
    AC_LOG_INFO(kModule, "Async writer started (100 ms coalescing). Success details at DEBUG.");
}

void Write() {
    if (s_worker && !g_state.shuttingDown.load())
        s_worker->Request();
}

void Stop() {
    if (s_worker)
        s_worker->Stop();
    AC_LOG_INFO(kModule, "Async writer stopped.");
}

} // namespace ac::status
