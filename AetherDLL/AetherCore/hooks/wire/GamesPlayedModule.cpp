#include "pch.h"
#include "hooks/wire/GamesPlayedModule.h"
#include "utils/LogBurstBudget.h"

#include <atomic>
#include <cctype>
#include <cstdint>
#include <cstring>
#include <string>
#include <utility>
#include <vector>

#include "core/AetherCoreState.h"
#include "core/Constants.h"
#include "core/Logger.h"
#include "hooks/aetheronline/LaunchPolicy.h"
#include "hooks/aetheronline/PresenceSession.h"
#include "hooks/ipc/PipeWatch.h"
#include "hooks/wire/AchievementBackup.h"
#include "hooks/wire/CloudSyncTrigger.h"
#include "hooks/wire/CrackAchievementWatcher.h"
#include "hooks/wire/GamesPlayedFormat.h"
#include "hooks/wire/GamesPlayedRewriter.h"
#include "hooks/wire/PersonaInject.h"
#include "scripting/LuaData.h"
#include "utils/GameNameResolver.h"
#include "utils/SteamLibraryPaths.h"

#include "steam_messages.pb.h"

namespace ac::hooks::GamesPlayed {
namespace {

namespace fmt = GamesPlayedFormat;

constexpr const char* kModule = "Wire.GamesPlayed";
constexpr std::int32_t kNoChange = -1;

bool SnapshotLooksSpoofed(const pipewatch::ProcessSnapshot& snap) {
    if (!snap.likelyGame || snap.steamProcess)
        return false;
    return snap.appId == constants::kSpacewarAppId || snap.envSteamOverlayGameId == constants::kSpacewarAppId ||
           snap.envSteamAppId == constants::kSpacewarAppId || snap.envSteamGameId == constants::kSpacewarAppId;
}

// Real app behind a Spacewar (480) session: Online Aether session first,
// then the last spawned non-480 app, then UCO2/OFME recovered from the live
// pipe image. Never holds pipeWatch.mutex across filesystem I/O or name lookup,
// refuses standalone copies outside Steam libraries, and honors exclude_apps.
steam::AppId RealAppForSpoofedSession(const Settings& settings, std::uint32_t pid480, const char*& sourceOut) {
    sourceOut = "none";

    const steam::AppId ofReal = presence::SpoofedRealAppId();
    if (ofReal != 0 && ofReal != constants::kSpacewarAppId) {
        if (presence::IsAppExcluded(settings, ofReal)) {
            sourceOut = "excluded_session";
            return 0;
        }
        sourceOut = "session";
        return ofReal;
    }

    const steam::AppId spawned = presence::SpawnedAppId();
    if (spawned != 0 && spawned != constants::kSpacewarAppId) {
        if (presence::IsAppExcluded(settings, spawned)) {
            sourceOut = "excluded_spawned";
            return 0;
        }
        sourceOut = "spawned";
        return spawned;
    }

    std::vector<pipewatch::ProcessSnapshot> candidates;
    {
        std::lock_guard<std::mutex> lock(g_state.pipeWatch.mutex);
        for (const auto& entry : g_state.pipeWatch.snapshots) {
            const auto& snap = entry.second;
            if (!SnapshotLooksSpoofed(snap))
                continue;
            if (pid480 != 0 && snap.pid != pid480)
                continue;
            candidates.push_back(snap);
        }
    }
    if (candidates.empty()) {
        if (pid480 != 0)
            sourceOut = "pipewatch_pid_miss";
        return 0;
    }

    const auto steamAppsDirs = steamlibrary::SteamAppsDirs(g_state.steamInstallPath);
    for (const auto& snap : candidates) {
        if (!snap.imagePath.empty() && !steamAppsDirs.empty() &&
            !steamlibrary::IsPathUnderSteamLibrary(snap.imagePath, steamAppsDirs)) {
            AC_LOG_INFO_ONCE(kModule,
                             "PipeWatch spoofed process '%s' (pid=%u) is outside Steam libraries; keeping Spacewar "
                             "(480) untouched.",
                             snap.imagePath.c_str(), snap.pid);
            sourceOut = "outside_steam_library";
            continue;
        }
        const std::string stem = fmt::ImageStem(snap.imageName.empty() ? snap.imagePath : snap.imageName);
        if (stem.empty())
            continue;
        const steam::AppId byName = gamename::ResolveAppIdByName(stem);
        if (byName == 0 || byName == constants::kSpacewarAppId)
            continue;
        if (presence::IsAppExcluded(settings, byName)) {
            AC_LOG_INFO_ONCE(kModule,
                             "PipeWatch resolved app %u ('%s', pid=%u) is in exclude_apps; keeping Spacewar (480) "
                             "untouched.",
                             byName, stem.c_str(), snap.pid);
            sourceOut = "excluded_pipewatch";
            return 0;
        }
        sourceOut = "pipewatch";
        return byName;
    }
    return 0;
}

void LearnSelfSteamId(const WireFrame& frame) {
    if (!frame.header || frame.headerLen == 0)
        return;
    CMsgProtoBufHeader hdr;
    if (!hdr.ParseFromArray(frame.header, static_cast<int>(frame.headerLen)))
        return;
    if (!hdr.has_steamid() || hdr.steamid() == 0)
        return;

    std::lock_guard<std::mutex> lock(g_state.presence.mutex);
    if (g_state.presence.selfSteamId != hdr.steamid()) {
        g_state.presence.selfSteamId = hdr.steamid();
        AC_LOG_DEBUG(kModule, "Captured local SteamID 0x%llX.", static_cast<unsigned long long>(hdr.steamid()));
    }
}

} // namespace

std::int32_t HandleSend(const WireFrame& frame, std::uint8_t* out, std::uint32_t outCap) {
    const auto settings = Settings::Snapshot();
    // Retain one immutable configuration for this frame; DirWatch owns reload.

    CMsgClientGamesPlayed msg;
    if (!msg.ParseFromArray(frame.body, static_cast<int>(frame.bodyLen))) {
        return kNoChange;
    }

    LearnSelfSteamId(frame);

    steam::AppId topmost = 0;
    bool stackHas480 = false;
    std::uint32_t pid480 = 0;
    if (msg.games_played_size() > 0) {
        const auto& tail = msg.games_played(msg.games_played_size() - 1);
        if (tail.has_game_id())
            topmost = fmt::AppIdFromGameId(tail.game_id());
        for (int i = 0; i < msg.games_played_size(); ++i) {
            const auto& entry = msg.games_played(i);
            if (fmt::AppIdFromGameId(entry.game_id()) == constants::kSpacewarAppId) {
                stackHas480 = true;
                pid480 = entry.process_id();
                break;
            }
        }
    }

    const char* spoofSource = "none";
    const steam::AppId spoofReal = RealAppForSpoofedSession(*settings, pid480, spoofSource);
    const bool excludedTop = topmost != 0 && presence::IsAppExcluded(*settings, topmost);
    // Foreign DLL (UCO2/OFME) owns Spacewar: known at spawn, or 480 already
    // on the stack with a resolved, non-excluded real app.
    const bool foreignSpoof = spoofReal != 0 && (presence::SpacewarSpoofExpected() || stackHas480);

    {
        static std::atomic<std::uint64_t> s_lastCtxSig{~0ull};
        std::uint64_t sig = static_cast<std::uint64_t>(topmost);
        sig = sig * 1000003ull + (stackHas480 ? 1ull : 0ull);
        sig = sig * 1000003ull + static_cast<std::uint64_t>(pid480);
        sig = sig * 1000003ull + static_cast<std::uint64_t>(spoofReal);
        sig = sig * 1000003ull + (foreignSpoof ? 1ull : 0ull);
        sig = sig * 1000003ull + (excludedTop ? 1ull : 0ull);
        for (const char* p = spoofSource; p && *p; ++p)
            sig = sig * 131ull + static_cast<unsigned char>(*p);
        if (s_lastCtxSig.exchange(sig) != sig) {
            AC_LOG_INFO(kModule,
                        "Presence context: topmost=%u stack480=%d pid480=%u spoof_real=%u source=%s "
                        "foreign_spoof=%d excluded_top=%d.",
                        topmost, stackHas480 ? 1 : 0, pid480, spoofReal, spoofSource, foreignSpoof ? 1 : 0,
                        excludedTop ? 1 : 0);
        }
    }

    const steam::AppId prevPlaying = PersonaInject::PlayingApp();
    if (foreignSpoof) {
        presence::ClearShowOnline();
        if (PersonaInject::PlayingApp() != 0)
            PersonaInject::SetPlayingApp(0);
    } else if (!excludedTop && settings->presenceInjectLocal && topmost != 0 && topmost != constants::kSpacewarAppId &&
               luadata::HasDepot(topmost)) {
        if (PersonaInject::PlayingApp() != topmost) {
            PersonaInject::SetPlayingApp(topmost);
            std::lock_guard<std::mutex> lock(g_state.presence.mutex);
            ++g_state.presence.gamesPlayedTrackCount;
        }
    } else if (PersonaInject::PlayingApp() != 0) {
        AC_LOG_DEBUG(kModule, "Presence cleared: prev_app=%u topmost_app=%u.", prevPlaying, topmost);
        PersonaInject::SetPlayingApp(0);
        if (topmost == 0)
            pipewatch::ResetSessionTracking();
    }

    // Presence session reset when Steam no longer reports any running game:
    // drops the "dirty" state that would otherwise survive until the next
    // SpawnProcess (P6).
    if (topmost == 0) {
        const steam::AppId endedSpawned = presence::SpawnedAppId();
        presence::EndSession();
        CrackAchievementWatcher::OnSessionEnded(endedSpawned);
    }

    // Event-driven persistence: any transition ENDING a played session (exit,
    // game switch, 480 mask) schedules the final stats copy of the just-closed
    // app (delayed: Steam writes the cache after the empty frame).
    if (prevPlaying != 0 && prevPlaying != PersonaInject::PlayingApp()) {
        std::uint64_t selfId = 0;
        {
            std::lock_guard<std::mutex> lock(g_state.presence.mutex);
            selfId = g_state.presence.selfSteamId;
        }
        AchievementBackup::SessionEnded(prevPlaying, selfId);
        CloudSyncTrigger::OnManagedGameExited(prevPlaying);
    }

    // [DIAG] What we are actually announcing to the CM, logged only on change
    // (GamesPlayed is periodic).
    {
        static std::atomic<std::uint64_t> s_lastTxSig{~0ull};
        std::uint64_t sig = static_cast<std::uint64_t>(msg.games_played_size());
        for (int i = 0; i < msg.games_played_size(); ++i) {
            sig = sig * 1000003ull + msg.games_played(i).game_id();
        }
        if (s_lastTxSig.exchange(sig) != sig) {
            AC_LOG_INFO(kModule, "GamesPlayed state changed: entries=%d topmost_app=%u.", msg.games_played_size(),
                        topmost);
            static logutil::LogBurstBudget detailBudget;
            for (int i = 0; i < msg.games_played_size(); ++i) {
                if (!log::Enabled(LogLevel::Debug))
                    break;
                const auto decision = detailBudget.Admit();
                if (decision.suppressed) {
                    AC_LOG_DEBUG(kModule, "TX detail budget: skipped %llu attempts in previous window (20/10s).",
                                 static_cast<unsigned long long>(decision.suppressed));
                }
                if (!decision.emit)
                    continue;
                const auto& g = msg.games_played(i);
                AC_LOG_DEBUG(kModule,
                             "[DIAG] TX[%d] game_id=%llu (app=%u) extra='%s' "
                             "owner_id=%u process_id=%u game_flags=%u",
                             i, static_cast<unsigned long long>(g.game_id()), fmt::AppIdFromGameId(g.game_id()),
                             g.game_extra_info().c_str(), g.owner_id(), g.process_id(), g.game_flags());
            }
            if (msg.games_played_size() == 0) {
                AC_LOG_INFO(kModule, "[DIAG] TX: empty games_played (game exit).");
            }
        }
    }

    // ---- presence rewrite (P9: a single pure rewriter) -----------------
    // Both passes (-showonline mask + game_extra_info) live in
    // GamesPlayedRewriter::Rewrite, deterministic in (msg, ctx); only context
    // construction from presence state + settings remains here.
    GamesPlayedRewriter::RewriteContext rwCtx{
        .settings = *settings,
        .soSession = foreignSpoof ? 0 : presence::ShowOnlineAppId(),
        .foreignSpoof = foreignSpoof,
        .spoofReal = spoofReal,
    };
    const bool patched = GamesPlayedRewriter::Rewrite(msg, rwCtx);

    if (!patched)
        return kNoChange;

    {
        std::lock_guard<std::mutex> lock(g_state.presence.mutex);
        ++g_state.presence.extraInfoPatchCount;
    }

    const std::uint32_t size = static_cast<std::uint32_t>(msg.ByteSizeLong());
    if (size > outCap || !msg.SerializeToArray(out, static_cast<int>(outCap))) {
        AC_LOG_WARN(kModule, "GamesPlayed rewrite too large (%u bytes).", size);
        return kNoChange;
    }
    return static_cast<std::int32_t>(size);
}

std::int32_t HandleRichPresenceUpload(const WireFrame& frame) {
    const steam::AppId playing = PersonaInject::PlayingApp();
    if (playing == 0)
        return kNoChange;

    CMsgClientRichPresenceUpload up;
    if (!up.ParseFromArray(frame.body, static_cast<int>(frame.bodyLen)))
        return kNoChange;
    if (!up.has_rich_presence_kv())
        return kNoChange;

    const std::string& raw = up.rich_presence_kv();
    std::vector<std::pair<std::string, std::string>> kvs;
    fmt::ExtractStringKVs(reinterpret_cast<const std::uint8_t*>(raw.data()), static_cast<std::uint32_t>(raw.size()),
                          kvs);

    {
        std::lock_guard<std::mutex> lock(g_state.presence.mutex);
        g_state.presence.rpKvs[playing] = std::move(kvs);
        AC_LOG_DEBUG_ONCE(kModule, "RP upload appid=%u pairs=%zu.", playing, g_state.presence.rpKvs[playing].size());
    }
    PersonaInject::SetPlayingApp(playing, /*forceRestage=*/true);
    return kNoChange; // never rewrite the outbound upload
}

} // namespace ac::hooks::GamesPlayed
