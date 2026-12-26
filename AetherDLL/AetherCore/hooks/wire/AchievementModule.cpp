#include "pch.h"
#include "hooks/wire/AchievementModule.h"

#include <atomic>
#include <bit>
#include <chrono>
#include <ctime>
#include <mutex>
#include <string>
#include <unordered_map>

#include "core/AetherCoreState.h"
#include "core/Constants.h"
#include "core/Logger.h"
#include "core/Workers.h"
#include "credentials/SteamId.h"
#include "hooks/aetheronline/PresenceSession.h"
#include "hooks/wire/AchievementBackup.h"
#include "hooks/wire/AchievementBitfield.h"
#include "hooks/wire/BackupIo.h"
#include "hooks/wire/CrackAchievementIngest.h"
#include "hooks/wire/CrackAchievementWatcher.h"
#include "hooks/wire/DonorPool.h"
#include "hooks/wire/DonorProbe.h"
#include "hooks/wire/SchemaCache.h"
#include "hooks/wire/SteamStatsCache.h"
#include "scripting/LuaData.h"
#include "steam_messages.pb.h"
#include "utils/Hasher.h"

// ============================================================================
// Achievement / UserStats spoofing (LumaCore-compatible).
//
//   1. Donor selection uses a fixed 15-donor SteamID pool with self-learning:
//      remember which donor returned real schema / stat / achievement data and
//      reuse it; advance to the next pool entry when a donor stops returning
//      data. The learning is persisted per app (aethercore\donors.txt) and a
//      donor that returns nothing starts a probe walk over the rest of the pool
//      (hooks/wire/DonorProbe), whose schema is published into Steam's cache
//      (hooks/wire/SchemaCache) so later sessions serve it directly.
//   2. A GetUserStats request that already carries a local schema has its
//      `sha_schema` cleared and is spoofed anyway (as LumaCore does), so games
//      that send a cached schema still get donor data.
//   3. The OpenSteamTool donor API (stats.opensteamtool.com) was removed: it
//      never returned usable data.
//
// ----------------------------------------------------------------------------
// LOGGING, MIRROR AND BACKUP:
//
// The Steam client keeps achievements ONLY in the local cache
// (<steam>\appcache\stats\UserGameStats_<account>_<appid>.bin): the server
// rejects StoreUserStats2 from accounts that do not own the game, so that
// cache is the ONLY copy of progress and any client-side invalidation is a
// permanent loss (see also the "PendingChanges" field in the binary file:
// changes never confirmed by the server).
//
// Every stage of the flow leaves a detailed trace in the log and every unlock
// is replicated into AetherDesk's Backup section (when installed, via
// desk_path.cfg) with Steam's per-(account, appid) naming. Persistence lives in
// hooks/wire/AchievementBackup: RecordUnlock() is asynchronous, so no disk I/O
// runs on Steam's network thread.
//
//   <AetherData>\backup\<appid>\achievements\            [via desk_path.cfg;
//                                                        no AetherDesk = no backup]
//       UserGameStats_<account>_<appid>.json   unlock snapshot (readable,
//                                               regenerates the .bin with the tool)
//       UserGameStats_<account>_<appid>.bin    copy of the Steam cache
//       UserGameStatsSchema_<appid>.bin        copy of the game schema
//
// If Steam's cache is wiped, the backup recovers it: put the .bins back in
// place (Steam closed), or rebuild the .bin from JSON with
// Tools/achievement_decoder.py (the `rebuild` command).
//
// Traced flow (with eMsg):
//   151  Send  Player.GetUserStats (service)          -> donor spoofing
//   152  Recv  Player.GetUserStats response (147)      -> donor data cleanup
//   818  Send  ClientGetUserStats                      -> donor spoofing
//   819  Recv  ClientGetUserStatsResponse              -> donor data cleanup
//   5466 Send  ClientStoreUserStats2                   -> achievement UNLOCK
// ============================================================================

namespace ac::hooks::AchievementModule {
namespace {

constexpr const char* kModule = "Wire.Achievement";
constexpr std::int32_t kNoChange = -1;
// Donor pool, attempt correlation and pending 818s live in hooks/wire/DonorPool:
// only pure decoders and wire handlers remain here.
using DonorPool::Correl;
using DonorPool::StatAttempt;
using Clock = DonorPool::Clock;

// Last known value of the bitfield stats per app (stat_id -> value), to
// detect NEW bits on every commit (achievements via stats).
std::mutex g_statBitsMutex;
std::unordered_map<steam::AppId, std::unordered_map<std::uint32_t, std::uint32_t>> g_statBits;

// Active SteamID cache: GetActiveSteamId64 reads registry/filesystem on
// every call, but 5466 can arrive many times per minute. The account never
// changes without a Steam restart: 30s TTL (freshness-vs-cost tradeoff),
// lock-free atomics (a 64-bit value is atomic on x64).
std::atomic<std::uint64_t> g_cachedActiveSteamId{0};
std::atomic<Clock::rep> g_cachedActiveSteamIdAt{0};
constexpr auto kSteamIdCacheTtl = std::chrono::seconds(30);

std::uint64_t CachedActiveSteamId64() {
    const auto now = Clock::now().time_since_epoch().count();
    const std::uint64_t cached = g_cachedActiveSteamId.load(std::memory_order_relaxed);
    if (cached != 0 && now - g_cachedActiveSteamIdAt.load(std::memory_order_relaxed) < kSteamIdCacheTtl.count()) {
        return cached;
    }
    const std::uint64_t resolved = ac::steamid::GetActiveSteamId64();
    if (resolved != 0) {
        g_cachedActiveSteamId.store(resolved, std::memory_order_relaxed);
        g_cachedActiveSteamIdAt.store(now, std::memory_order_relaxed);
    }
    return resolved;
}

// Single serialization queue for all handlers. Non-null warnTag logs the
// serialization failure (send paths); null stays silent (recv).
template <class TMsg>
std::int32_t SerializeTo(const TMsg& msg, std::uint8_t* out, std::uint32_t outCap, const char* warnTag) {
    const std::uint32_t size = static_cast<std::uint32_t>(msg.ByteSizeLong());
    if (size > outCap || !msg.SerializeToArray(out, static_cast<int>(outCap))) {
        if (warnTag) {
            AC_LOG_WARN(kModule, "%s serialization failed (size=%u, cap=%u): frame unchanged.", warnTag, size, outCap);
        }
        return kNoChange;
    }
    return static_cast<std::int32_t>(size);
}

bool IsOK(std::int32_t eresult) { return eresult == 1; } // k_EResultOK

bool HasStatsPayload(const CPlayer_GetUserStats_Response& resp) {
    return (resp.has_schema() && !resp.schema().empty()) || resp.stats_size() > 0;
}

bool HasStatsPayload(const CMsgClientGetUserStatsResponse& resp) {
    return (resp.has_schema() && !resp.schema().empty()) || resp.stats_size() > 0 || resp.achievement_blocks_size() > 0;
}

// AetherOnline session resolution (single source of truth for this module).
//
// With the "-aetheronline" launch flag the game process is masked as Spacewar
// (AppID 480): every UserStats frame it sends carries appid/game_id == 480,
// and the Lua-managed gate below (HasDepot) would reject it because depot
// keys are registered under the REAL app id. Rewriting the frame to the real
// app id restores the donor-spoofing pipeline for AetherOnline sessions.
//
// The real app id is captured at spawn time by AetherOnlineHooks::h_SpawnProcess
// into the PresenceSession snapshot. When no session is active (or the id is
// already the real one) the frame is left untouched.
//
// Returns true when 'appId' was rewritten, so callers can mirror the new id
// back into their protobuf request (the 819 response path has no field to
// mirror — it only uses the resolved id for correlation/gating).
bool ResolveAetherOnlineAppId(steam::AppId& appId, const char* flow) {
    const steam::AppId real = presence::SpoofedRealAppId();
    if (appId == constants::kSpacewarAppId && real != 0 && real != constants::kSpacewarAppId) {
        AC_LOG_INFO_ONCE(kModule, "AetherOnline: %s AppID %u -> %u.", flow, appId, real);
        appId = real;
        return true;
    }
    return false;
}

// ---------------------------------------------------------------------------
// Donor probe wiring.
//
// The client asks GetUserStats once or twice per session, and each answer only
// advances DonorPool by one slot: a game whose donor sits late in the pool can
// go through whole sessions without ever reaching a donor that owns it (The
// Loopler, AppID 4150860, was stuck on this). The probe composes the remaining
// requests itself, publishes the schema it finds into Steam's stats cache and
// the learning is persisted, so later sessions start from the donor that works.
// ---------------------------------------------------------------------------

// Probe job ids start in the upper half so they stand out in the log. Routing
// never relies on the value (Steam's own ids reach the same range): the attempt
// map carries the `probe` flag.
std::atomic<std::uint64_t> g_probeJobSeed{0x8000000000000000ull};

std::uint64_t NextProbeJobId() { return g_probeJobSeed.fetch_add(1, std::memory_order_relaxed); }

// <steam>\aethercore\donors.txt — donor learning across Steam restarts.
std::string LearningPath() {
    return g_state.aetherCoreDir.empty() ? std::string() : g_state.aetherCoreDir + "\\donors.txt";
}

// Persist after a learning change. The write runs on the worker queue: the recv
// hook must not stall the network thread on disk I/O, and learning only changes
// once per donor answer.
void ScheduleLearningSave() {
    const std::string path = LearningPath();
    if (path.empty())
        return;
    workers::Submit([path] { DonorPool::SaveLearning(path); });
}

// Sends one probe request and tags the attempt so its response comes back here
// instead of being forwarded to the client. Returns the jobid, 0 on failure.
std::uint64_t SendProbeRequest(steam::AppId appId, std::size_t donor) {
    CPlayer_GetUserStats_Request req;
    req.set_steamid(DonorPool::DonorSteamId(donor));
    req.set_appid(appId);
    req.set_crc_stats(0);
    // No sha_schema, like the client's own first request: the full schema is
    // what the game needs and what the client caches on disk.

    const std::uint64_t jobId = NextProbeJobId();
    std::string body;
    body.resize(static_cast<std::size_t>(req.ByteSizeLong()));
    if (body.size() > constants::kWireMaxBodyBytes || !req.SerializeToArray(body.data(), static_cast<int>(body.size())))
        return 0;

    if (!SendClientServiceCall(constants::job_hash::kGetUserStatsName, jobId,
                               reinterpret_cast<const std::uint8_t*>(body.data()),
                               static_cast<std::uint32_t>(body.size())))
        return 0;

    StatAttempt attempt;
    attempt.appId = appId;
    attempt.poolIndex = donor;
    attempt.probe = true;
    DonorPool::RecordAttempt(attempt, /*hasJobId=*/true, jobId);
    return jobId;
}

// Publishes a schema found by the probe into Steam's stats cache and the
// AetherData backup, which is what the client serves from then on.
bool StoreProbedSchema(steam::AppId appId, const std::string& schema) {
    const std::string statsDir =
        g_state.steamInstallPath.empty() ? std::string() : g_state.steamInstallPath + "\\appcache\\stats";
    return ac::hooks::wire::schemacache::Store(appId, schema, statsDir, ac::backup::io::BackupDirForApp(appId));
}

} // namespace

// Outgoing Request Interception and Spoofing (HandleSend)

std::int32_t HandleSendGetUserStats(const WireFrame& frame, std::uint8_t* out, std::uint32_t outCap) {
    CPlayer_GetUserStats_Request req;
    if (!req.ParseFromArray(frame.body, static_cast<int>(frame.bodyLen))) {
        AC_LOG_WARN(kModule, "[151 GetUserStats] Parse failed (bodyLen=%u): frame unchanged.", frame.bodyLen);
        return kNoChange;
    }

    steam::AppId appId = req.appid();

    // AetherOnline: the request may arrive masked as 480 (see
    // ResolveAetherOnlineAppId) — rewrite the frame before the Lua-managed gate.
    if (ResolveAetherOnlineAppId(appId, "GetUserStats")) {
        req.set_appid(appId);
    }

    if (!ac::luadata::HasDepot(appId)) {
        AC_LOG_DEBUG(kModule, "[151 GetUserStats] AppID %u not configured (HasDepot=false): frame unchanged.", appId);
        return kNoChange;
    }

    const std::uint64_t originalSteamId = req.steamid();

    AC_LOG_DEBUG(
        kModule,
        "[151 GetUserStats] Outgoing request for AppID %u: requested steamid=%llu, crc_stats=%u, "
        "sha_schema present=%s (%u byte, fnv1a %016llx).",
        appId, static_cast<unsigned long long>(originalSteamId), req.crc_stats(),
        req.has_sha_schema() && !req.sha_schema().empty() ? "yes" : "no",
        req.has_sha_schema() ? static_cast<std::uint32_t>(req.sha_schema().size()) : 0u,
        (ac::log::Enabled(LogLevel::Debug) && req.has_sha_schema())
            ? static_cast<unsigned long long>(ac::hasher::Fnv1a64(req.sha_schema().data(), req.sha_schema().size()))
            : 0ull);

    // LumaCore behaviour: clear any local schema and spoof anyway. Bailing out
    // on a request that already carries a sha_schema breaks games that send a
    // cached schema.
    req.clear_sha_schema();

    const std::size_t poolIndex = DonorPool::PickIndex(appId);
    const std::uint64_t donorId = DonorPool::DonorSteamId(poolIndex);

    // Correlate with the response so we can learn from the donor result.
    StatAttempt attempt;
    attempt.appId = appId;
    attempt.poolIndex = poolIndex;
    CMsgProtoBufHeader hdr;
    bool hasJobId = false;
    std::uint64_t jobId = 0;
    if (hdr.ParseFromArray(frame.header, static_cast<int>(frame.headerLen)) && hdr.has_jobid_source()) {
        hasJobId = true;
        jobId = hdr.jobid_source();
    }
    DonorPool::RecordAttempt(attempt, hasJobId, jobId);

    req.set_steamid(donorId);

    const std::int32_t serialized = SerializeTo(req, out, outCap, "[151 GetUserStats]");
    if (serialized == kNoChange)
        return kNoChange;

    AC_LOG_INFO_ONCE(kModule, "[151 GetUserStats] Spoofing AppID %u: steamid %llu -> donor %llu (pool %zu, jobid %s).",
                     appId, static_cast<unsigned long long>(originalSteamId), donorId, poolIndex,
                     hasJobId ? "yes" : "no");
    return serialized;
}

std::int32_t HandleSendClientGetUserStats(const WireFrame& frame, std::uint8_t* out, std::uint32_t outCap) {
    CMsgClientGetUserStats req;
    if (!req.ParseFromArray(frame.body, static_cast<int>(frame.bodyLen))) {
        AC_LOG_WARN(kModule, "[818 ClientGetUserStats] Parse failed (bodyLen=%u): frame unchanged.", frame.bodyLen);
        return kNoChange;
    }

    steam::AppId appId = static_cast<steam::AppId>(req.game_id());

    // AetherOnline: the request may arrive masked as 480 (see
    // ResolveAetherOnlineAppId) — rewrite the frame before the Lua-managed gate.
    if (ResolveAetherOnlineAppId(appId, "ClientGetUserStats")) {
        req.set_game_id(appId);
    }

    if (!ac::luadata::HasDepot(appId)) {
        AC_LOG_DEBUG(kModule, "[818 ClientGetUserStats] AppID %u not configured (HasDepot=false): frame unchanged.",
                     appId);
        return kNoChange;
    }

    const std::size_t poolIndex = DonorPool::PickIndex(appId);
    const std::uint64_t donorId = DonorPool::DonorSteamId(poolIndex);
    const std::uint64_t originalUserId = req.steam_id_for_user();

    // Session backup: on the app's first 818, copy the existing .bin cache
    // (protects already-accumulated progress even with no new unlocks).
    AchievementBackup::TouchSession(appId, originalUserId);

    AC_LOG_DEBUG(kModule,
                 "[818 ClientGetUserStats] Outgoing request for AppID %u: steam_id_for_user=%llu, "
                 "crc_stats=%u, schema_local_version=%d -> spoofing with donor %llu (pool %zu), "
                 "crc_stats cleared and schema_local_version=-1.",
                 appId, static_cast<unsigned long long>(originalUserId), req.crc_stats(), req.schema_local_version(),
                 donorId, poolIndex);

    // Force the schema request by zeroing the local version (fetches the
    // updated schema) and the local crc (like LumaCore).
    req.clear_crc_stats();
    req.set_schema_local_version(-1);

    req.set_steam_id_for_user(donorId);

    StatAttempt attempt;
    attempt.appId = appId;
    attempt.poolIndex = poolIndex;
    attempt.seen = Clock::now(); // Without this the default is epoch →
                                 // TakePendingClientStats' prune treats the
                                 // entry as expired and deletes it, so every
                                 // 819 comes out "uncorrelated" (a leak with a
                                 // data-carrying donor).
    DonorPool::RecordPendingClientStats(appId, attempt);

    const std::int32_t serialized = SerializeTo(req, out, outCap, "[818 ClientGetUserStats]");
    if (serialized == kNoChange)
        return kNoChange;

    AC_LOG_DEBUG(kModule,
                 "[818 ClientGetUserStats] Spoofing AppID %u with DonorID %llu (pool %zu): rewritten and forwarded.",
                 appId, donorId, poolIndex);
    return serialized;
}

// Incoming Response Normalization (HandleRecv)

std::int32_t HandleRecvGetUserStatsResponse(const WireFrame& frame, std::uint8_t* out, std::uint32_t outCap,
                                            std::uint8_t* outHdr, std::uint32_t outHdrCap, std::int32_t* outNewHdrLen) {
    // Resolve which (spoofed) request this response belongs to.
    CMsgProtoBufHeader hdrMsg;
    if (!hdrMsg.ParseFromArray(frame.header, static_cast<int>(frame.headerLen))) {
        return kNoChange;
    }
    StatAttempt attempt;
    const Correl correl = DonorPool::ResolveAttempt(hdrMsg.has_jobid_target(), hdrMsg.jobid_target(), attempt);
    if (correl == Correl::NoMatch) {
        AC_LOG_DEBUG(kModule,
                     "[152 GetUserStats Response] No correlated attempt: response passed through unchanged "
                     "(eresult original=%d).",
                     hdrMsg.has_eresult() ? hdrMsg.eresult() : -1);
        return kNoChange;
    }

    // Learn which donor actually returned useful data.
    CPlayer_GetUserStats_Response resp;
    if (!resp.ParseFromArray(frame.body, static_cast<int>(frame.bodyLen))) {
        AC_LOG_WARN(kModule, "[152 GetUserStats Response] Body parse failed (bodyLen=%u): response unchanged.",
                    frame.bodyLen);
        return kNoChange;
    }

    // Answer to a request we composed (DonorProbe): only the schema is kept and
    // the body is emptied, so donor progress never travels to the game. The
    // client ignores the job id it never asked for.
    if (attempt.probe) {
        const std::int32_t probeResult = hdrMsg.has_eresult() ? hdrMsg.eresult() : -1;
        const bool hasSchema = IsOK(probeResult) && resp.has_schema() && !resp.schema().empty();
        AC_LOG_DEBUG(kModule,
                     "[152 GetUserStats Response] Probe AppID %u donor %llu (pool %zu): eresult=%d, schema=%u byte.",
                     attempt.appId, DonorPool::DonorSteamId(attempt.poolIndex), attempt.poolIndex, probeResult,
                     resp.has_schema() ? static_cast<std::uint32_t>(resp.schema().size()) : 0u);
        wire::donorprobe::OnProbeResult(attempt.appId, attempt.poolIndex, hasSchema,
                                        hasSchema ? resp.schema() : std::string(), probeResult);
        ScheduleLearningSave();
        return 0; // empty body: no donor payload reaches the client
    }

    // DONOR response not precisely correlatable: Ambiguous (multiple spoofed
    // requests in flight) or Resolved onto an app that became unmanaged after
    // the send (e.g. MarkOwned fired in the meantime). In both cases the
    // payload belongs to the donor and must NOT reach the game (the "The Fool"
    // leak: donor achievements delivered to the user). We strip stats and crc,
    // keep the schema, header unchanged.
    if (correl == Correl::Ambiguous || !ac::luadata::HasDepot(attempt.appId)) {
        const int removedStats = resp.stats_size();
        const std::uint32_t schemaBytes = resp.has_schema() ? static_cast<std::uint32_t>(resp.schema().size()) : 0u;
        resp.clear_stats();
        resp.clear_crc_stats();
        const std::int32_t serialized = SerializeTo(resp, out, outCap, nullptr);
        if (serialized == kNoChange)
            return kNoChange;
        AC_LOG_WARN(kModule,
                    "[152 GetUserStats Response] Donor response %s: %d stats removed for safety, "
                    "schema preserved (%u byte). No leak to the game.",
                    correl == Correl::Ambiguous ? "not correlatable (overlapping requests)"
                                                : "for an app no longer managed",
                    removedStats, schemaBytes);
        return serialized;
    }
    const std::int32_t originalResult = hdrMsg.has_eresult() ? hdrMsg.eresult() : -1;
    const bool okWithData = IsOK(originalResult) && HasStatsPayload(resp);
    const int donorStatsCount = resp.stats_size();
    const std::uint32_t schemaSize = resp.has_schema() ? static_cast<std::uint32_t>(resp.schema().size()) : 0u;

    AC_LOG_DEBUG(kModule,
                 "[152 GetUserStats Response] AppID %u donor %llu (pool %zu): eresult=%d, schema=%u byte "
                 "(fnv1a %016llx, sha_schema %s), stats=%d, crc_stats=%u -> donor %s.",
                 attempt.appId, DonorPool::DonorSteamId(attempt.poolIndex), attempt.poolIndex, originalResult,
                 resp.has_schema() ? static_cast<std::uint32_t>(resp.schema().size()) : 0u,
                 (ac::log::Enabled(LogLevel::Debug) && resp.has_schema())
                     ? static_cast<unsigned long long>(ac::hasher::Fnv1a64(resp.schema().data(), resp.schema().size()))
                     : 0ull,
                 (resp.has_sha_schema() && !resp.sha_schema().empty()) ? "present" : "absent", resp.stats_size(),
                 resp.crc_stats(), okWithData ? "WITH data" : "WITHOUT data");

    // Detail of the donor data about to be dropped (debug).
    // The loop is skipped entirely when Debug is off: the donor can carry
    // dozens of stats and log-time parsing is not free.
    if (ac::log::Enabled(LogLevel::Debug))
        for (const auto& st : resp.stats()) {
            if (st.unlock_times_size() > 0) {
                for (const auto& ut : st.unlock_times()) {
                    AC_LOG_DEBUG(kModule,
                                 "[152 GetUserStats Response] Discarded donor data: stat_id=%u achievement_bit=%u "
                                 "unlock_time=%u (%s local).",
                                 st.stat_id(), ut.achievement_bit(), ut.unlock_time(),
                                 AchievementBackup::FormatUnixTime(ut.unlock_time()).c_str());
                }
            } else {
                AC_LOG_DEBUG(kModule, "[152 GetUserStats Response] Discarded donor data: stat_id=%u value=%u.",
                             st.stat_id(), st.stat_value());
            }
        }

    DonorPool::NoteAttemptResult(attempt.appId, attempt.poolIndex, okWithData);

    // This donor has nothing for the app: walk the rest of the pool now instead
    // of waiting for the client's next request (which may be a whole session
    // away). A data-bearing donor needs no walk; persist the new preference.
    ScheduleLearningSave();
    if (!okWithData)
        wire::donorprobe::OnDonorWithoutData(attempt.appId);

    // 1. Header: force eresult = k_EResultOK.
    hdrMsg.set_eresult(1); // k_EResultOK
    const std::uint32_t newHdrSize = static_cast<std::uint32_t>(hdrMsg.ByteSizeLong());
    if (newHdrSize > outHdrCap || !hdrMsg.SerializeToArray(outHdr, static_cast<int>(outHdrCap))) {
        return kNoChange;
    }
    *outNewHdrLen = static_cast<std::int32_t>(newHdrSize);

    // 2. Body: drop the donor's progress and CRC, keeping the schema (useful).
    resp.clear_stats();
    resp.clear_crc_stats();

    const std::int32_t serialized = SerializeTo(resp, out, outCap, nullptr);
    if (serialized == kNoChange)
        return kNoChange;

    AC_LOG_INFO_ONCE(kModule,
                     "[152 GetUserStats Response] Rewritten for the game: eresult=OK, %d donor stats removed, "
                     "schema preserved (%u byte).",
                     donorStatsCount, schemaSize);
    return serialized;
}

std::int32_t HandleRecvClientGetUserStatsResponse(const WireFrame& frame, std::uint8_t* out, std::uint32_t outCap) {
    CMsgClientGetUserStatsResponse resp;
    if (!resp.ParseFromArray(frame.body, static_cast<int>(frame.bodyLen))) {
        AC_LOG_WARN(kModule, "[819 ClientGetUserStatsResponse] Body parse failed (bodyLen=%u): response unchanged.",
                    frame.bodyLen);
        return kNoChange;
    }

    steam::AppId appId = static_cast<steam::AppId>(resp.game_id());

    // AetherOnline: the response arrives with game_id 480 — resolve the real
    // appid before the pending lookup, so the response finds the attempt
    // registered by the send on redirect (real appid). The body stays
    // untouched: the game's pipe is registered as 480 and must receive
    // game_id=480.
    ResolveAetherOnlineAppId(appId, "ClientGetUserStatsResponse");

    if (!ac::luadata::HasDepot(appId)) {
        AC_LOG_DEBUG(kModule,
                     "[819 ClientGetUserStatsResponse] AppID %u not configured (HasDepot=false): "
                     "response passed through unchanged (eresult=%d).",
                     appId, resp.eresult());
        return kNoChange;
    }

    StatAttempt attempt;
    const bool wasSpoofed = DonorPool::TakePendingClientStats(appId, attempt);
    if (!wasSpoofed) {
        // WARNING: response to a request WE did not spoof (or failed to
        // correlate). This is the path to watch in the logs when investigating
        // a loss: an "OK with empty stats" response delivered to the client MAY
        // induce it to rewrite the local cache (UserGameStats_*.bin) which —
        // for unowned apps — is the only copy of progress. And it is also the
        // donor-leak door: when the response carries stats/achievements with
        // eresult OK, for a managed app it can ONLY be the donor's response
        // (two close 818s, expired 30s window, ...): full pass-through would
        // deliver the donor's achievements to the game — e.g. Cyberpunk's
        // "The Fool" unlocked on first launch.
        AC_LOG_WARN(
            kModule,
            "[819 ClientGetUserStatsResponse] AppID %u: response NOT correlated to one of our spoofs "
            "(eresult=%d, stats=%d, achievement_blocks=%d, schema=%u byte fnv1a %016llx, crc_stats=%u). "
            "Possible causes: request sent before injection, Lua config missing/reloading, "
            "30s window expired.",
            appId, resp.eresult(), resp.stats_size(), resp.achievement_blocks_size(),
            resp.has_schema() ? static_cast<std::uint32_t>(resp.schema().size()) : 0u,
            (ac::log::Enabled(LogLevel::Warn) && resp.has_schema())
                ? static_cast<unsigned long long>(ac::hasher::Fnv1a64(resp.schema().data(), resp.schema().size()))
                : 0ull,
            resp.crc_stats());

        // Detail of the achievement blocks present in the response.
        if (ac::log::Enabled(LogLevel::Debug))
            for (const auto& blk : resp.achievement_blocks()) {
                for (int i = 0; i < blk.unlock_time_size(); ++i) {
                    AC_LOG_DEBUG(kModule,
                                 "[819 ClientGetUserStatsResponse] Achievement block achievement_id=%u "
                                 "unlock_time[%d]=%u (%s local).",
                                 blk.achievement_id(), i, blk.unlock_time(i),
                                 AchievementBackup::FormatUnixTime(blk.unlock_time(i)).c_str());
                }
            }

        // OK response WITHOUT payload: harmless (e.g. real user with no stats),
        // passes through untouched. OK response WITH payload (possible donor
        // leak) or error: normalize by emptying stats/achievements — never
        // trust data we cannot attribute to the real user with certainty.
        const bool hasPayload = resp.stats_size() > 0 || resp.achievement_blocks_size() > 0;
        if (IsOK(resp.eresult()) && !hasPayload) {
            return kNoChange;
        }
        resp.clear_stats();
        resp.clear_achievement_blocks();
        resp.clear_crc_stats();
        resp.set_eresult(1);
        const std::int32_t serialized = SerializeTo(resp, out, outCap, nullptr);
        if (serialized == kNoChange)
            return kNoChange;
        AC_LOG_INFO(kModule,
                    "[819 ClientGetUserStatsResponse] AppID %u: uncorrelated response %s -> normalized "
                    "with payload removed (eresult=OK, schema preserved).",
                    appId, hasPayload ? "WITH payload (possible donor leak blocked)" : "but eresult not OK");
        return serialized;
    }

    const bool okWithData = IsOK(resp.eresult()) && HasStatsPayload(resp);

    AC_LOG_DEBUG(kModule,
                 "[819 ClientGetUserStatsResponse] AppID %u donor %llu (pool %zu): eresult=%d, schema=%u byte "
                 "(fnv1a %016llx), stats=%d, achievement_blocks=%d, crc_stats=%u -> %s.",
                 appId, DonorPool::DonorSteamId(attempt.poolIndex), attempt.poolIndex, resp.eresult(),
                 resp.has_schema() ? static_cast<std::uint32_t>(resp.schema().size()) : 0u,
                 (ac::log::Enabled(LogLevel::Debug) && resp.has_schema())
                     ? static_cast<unsigned long long>(ac::hasher::Fnv1a64(resp.schema().data(), resp.schema().size()))
                     : 0ull,
                 resp.stats_size(), resp.achievement_blocks_size(), resp.crc_stats(),
                 okWithData ? "donor WITH data" : "donor WITHOUT data");

    // Detail of the donor's achievement blocks about to be dropped.
    for (const auto& blk : resp.achievement_blocks()) {
        for (int i = 0; i < blk.unlock_time_size(); ++i) {
            AC_LOG_DEBUG(kModule,
                         "[819 ClientGetUserStatsResponse] Discarded donor block: achievement_id=%u "
                         "unlock_time[%d]=%u (%s local).",
                         blk.achievement_id(), i, blk.unlock_time(i),
                         AchievementBackup::FormatUnixTime(blk.unlock_time(i)).c_str());
        }
    }
    if (ac::log::Enabled(LogLevel::Debug))
        for (const auto& st : resp.stats()) {
            AC_LOG_DEBUG(kModule, "[819 ClientGetUserStatsResponse] Discarded donor stat: stat_id=%u value=%u.",
                         st.stat_id(), st.stat_value());
        }

    DonorPool::NoteAttemptResult(appId, attempt.poolIndex, okWithData);

    ScheduleLearningSave();
    if (!okWithData)
        wire::donorprobe::OnDonorWithoutData(appId);

    // Total wipe of foreign unlocks, keeping the schema.
    resp.clear_stats();
    resp.clear_achievement_blocks();
    resp.clear_crc_stats();
    resp.set_eresult(1); // k_EResultOK

    const std::int32_t serialized = SerializeTo(resp, out, outCap, nullptr);
    if (serialized == kNoChange)
        return kNoChange;

    AC_LOG_INFO_ONCE(kModule,
                     "[819 ClientGetUserStatsResponse] AppID %u rewritten for the game: eresult=OK, stats and "
                     "donor achievement_blocks removed, schema preserved (%u byte). The game starts from its "
                     "local cache (UserGameStats).",
                     appId, resp.has_schema() ? static_cast<std::uint32_t>(resp.schema().size()) : 0u);
    return serialized;
}

// In-game Unlock Monitoring and Capture (StoreStats)

std::int32_t HandleSendStoreUserStats2(const WireFrame& frame, std::uint8_t* out, std::uint32_t outCap) {
    CMsgClientStoreUserStats2 req;
    if (!req.ParseFromArray(frame.body, static_cast<int>(frame.bodyLen))) {
        AC_LOG_WARN(kModule, "[5466 StoreUserStats2] Body parse failed (bodyLen=%u): frame unchanged.", frame.bodyLen);
        return kNoChange;
    }

    steam::AppId appId = static_cast<steam::AppId>(req.game_id());

    // AetherOnline: the request may arrive masked as 480 (see
    // ResolveAetherOnlineAppId) — rewrite the frame before the Lua-managed
    // gate, so in-game unlocks are attributed to the real game and the
    // SteamID rewrite (below) takes effect.
    if (ResolveAetherOnlineAppId(appId, "StoreUserStats2")) {
        req.set_game_id(appId);
    }

    if (!ac::luadata::HasDepot(appId)) {
        AC_LOG_DEBUG(kModule, "[5466 StoreUserStats2] AppID %u not configured (HasDepot=false): frame unchanged.",
                     appId);
        return kNoChange;
    }

    const std::uint64_t originalSetter = req.setter_steam_id();
    const std::uint64_t originalSettee = req.settee_steam_id();
    std::uint64_t realSteamId = CachedActiveSteamId64();

    AC_LOG_DEBUG(kModule,
                 "[5466 StoreUserStats2] AppID %u: outgoing commit with %d achievements, %d stats, "
                 "crc_stats=%llu, schema_local_version=%d, setter=%llu, settee=%llu, active account=%llu.",
                 appId, req.achievement_blocks_size(), req.stats_size(),
                 static_cast<unsigned long long>(req.crc_stats()), req.schema_local_version(),
                 static_cast<unsigned long long>(originalSetter), static_cast<unsigned long long>(originalSettee),
                 static_cast<unsigned long long>(realSteamId));

    // Empty commit: the game sent a Store with neither achievements nor stats.
    // Not an error per se, but telling it apart in the logs helps understand
    // whether a missed save is the game's or the pipeline's fault.
    if (req.achievement_blocks_size() == 0 && req.stats_size() == 0) {
        AC_LOG_DEBUG(kModule, "[5466 StoreUserStats2] AppID %u: empty packet (0 achievements, 0 stats).", appId);
    }

    // Interception of game-committed achievements.
    // Every unlock is: (1) logged with a readable timestamp, (2) saved to the
    // per-(account, appid) backup — JSON snapshot + copy of Steam's .bins —
    // so a later cache loss stays recoverable.
    const std::uint64_t mirrorAccount =
        realSteamId != 0 ? realSteamId : (originalSettee != 0 ? originalSettee : originalSetter);
    AchievementBackup::TouchSession(appId, mirrorAccount);

    // Many games (e.g. Spider-Man Remastered) commit achievements NOT as
    // achievement_blocks but as STAT bitfields: stat_id = the schema bucket,
    // value = 32-bit bitfield of unlocked achievements. Example:
    // stat_id=0 value=0x40000000 = bit 30 bucket 0 = "Wing It". We track the
    // bitfields in memory, log NEW bits and save them into the JSON snapshot as
    // real achievements.
    //
    // The schema says what a stat is: an achievement bucket makes every bit an
    // achievement (Paystreak's "Sold" is bucket 0, bit 4), while a counter only
    // grows from bit 0 upward, so its low bits are values, not unlocks. The rule
    // is in hooks/wire/AchievementBitfield.h.
    {
        // Resolved before the bitfield lock: the lookup may read the schema file
        // once per app and never takes g_statBitsMutex.
        const std::unordered_set<std::uint32_t> schemaBuckets = backup::statscache::SchemaBucketsFor(appId);
        std::lock_guard<std::mutex> lock(g_statBitsMutex);
        auto& known = g_statBits[appId];
        std::vector<std::pair<std::uint32_t, std::uint32_t>> stats;
        stats.reserve(static_cast<std::size_t>(req.stats_size()));
        for (const auto& st : req.stats()) {
            stats.emplace_back(st.stat_id(), st.stat_value());
            const std::uint32_t value = st.stat_value();
            const bool firstSighting = known.find(st.stat_id()) == known.end();
            std::uint32_t old = 0;
            if (!firstSighting)
                old = known[st.stat_id()];
            const bool schemaBucket = schemaBuckets.count(st.stat_id()) != 0;
            const std::uint32_t newBits = wire::bitfield::NewAchievementBits(value, old, schemaBucket);
            if (firstSighting) {
                // The first sighting is the state the game recommits at startup,
                // not a transition we observed: claiming an unlock from it would
                // print the same achievements at every session start. The worker
                // records the bits it finds (schema-derived achievement lines) and
                // adopts Steam's own dates, so nothing is lost by staying quiet
                // here. Only a wave is worth a line: it explains a burst of
                // baseline rows without looking like an unlock storm.
                if (std::popcount(newBits) > 3) {
                    AC_LOG_INFO(kModule,
                                "[5466 StoreUserStats2] AppID %u stat_id=%u: baseline bitfield captured "
                                "(0x%08x, %u bit(s) set) — not an unlock wave.",
                                appId, st.stat_id(), value, std::popcount(value));
                }
            } else if (newBits != 0) {
                // A bit that appears after the session's first sighting is a
                // transition: this is the unlock line support greps for.
                for (std::uint32_t bit = 0; bit < 32; ++bit) {
                    if (newBits & (1u << bit)) {
                        const std::uint32_t achievementId = st.stat_id() * 32u + bit;
                        const std::uint32_t now = static_cast<std::uint32_t>(std::time(nullptr));
                        AC_LOG_INFO(kModule,
                                    "*** ACHIEVEMENT UNLOCKED (bitfield) *** AppID %u stat_id=%u "
                                    "0x%08x -> 0x%08x, new bit %u (achievement id %u)",
                                    appId, st.stat_id(), old, value, bit, achievementId);
                        AchievementBackup::RecordUnlock(appId, mirrorAccount, achievementId, now);
                    }
                }
            }
            known[st.stat_id()] = value;
        }
        if (!stats.empty()) {
            AchievementBackup::RecordStats(appId, mirrorAccount, stats);
        }
    }

    for (const auto& ach : req.achievement_blocks()) {
        const std::uint32_t unlockTime = ach.unlock_time();
        AC_LOG_INFO(kModule,
                    "*** ACHIEVEMENT UNLOCKED *** AppID %u achievement_id=%u unlock_time=%u (%s local) "
                    "[bucket=%u bit=%u per id=bucket*32+bit convention] -> JSON snapshot + .bin backup",
                    appId, ach.achievement_id(), unlockTime, AchievementBackup::FormatUnixTime(unlockTime).c_str(),
                    ach.achievement_id() / 32u, ach.achievement_id() % 32u);

        AchievementBackup::RecordUnlock(appId, mirrorAccount, ach.achievement_id(), unlockTime);
    }

    // Detail of the numeric stats sent by the game (for fine-grained debug:
    // counters, times, etc.). Loop skipped when Debug is filtered.
    if (ac::log::Enabled(LogLevel::Debug))
        for (const auto& st : req.stats()) {
            AC_LOG_DEBUG(kModule, "[5466 StoreUserStats2] AppID %u: stat_id=%u value=%u.", appId, st.stat_id(),
                         st.stat_value());
        }

    // SteamID rewrite: if the game believes the user is the spoofed SteamID, it
    // tries to save stats for that ID, but the CM refuses the write because the
    // logged-in session belongs to the real user. Rewrite setter_steam_id and
    // settee_steam_id with the user's real active SteamID.
    if (realSteamId != 0) {
        if (originalSetter != realSteamId || originalSettee != realSteamId) {
            AC_LOG_INFO(kModule,
                        "[5466 StoreUserStats2] AppID %u: rewriting SteamID -> setter %llu -> %llu, "
                        "settee %llu -> %llu (active account).",
                        appId, static_cast<unsigned long long>(originalSetter),
                        static_cast<unsigned long long>(realSteamId), static_cast<unsigned long long>(originalSettee),
                        static_cast<unsigned long long>(realSteamId));
        }
        req.set_setter_steam_id(realSteamId);
        req.set_settee_steam_id(realSteamId);

        // The module's single serialization queue: same path as every other
        // handler, automatic WARN on oversized frames.
        const std::int32_t serialized = SerializeTo(req, out, outCap, "[5466 StoreUserStats2]");
        if (serialized != kNoChange) {
            AC_LOG_INFO_ONCE(kModule,
                             "[5466 StoreUserStats2] AppID %u forwarded to the server with real SteamID %llu: "
                             "NOTE: if the server rejects it (game not owned), the achievement remains valid only "
                             "in the Steam local cache (PendingChanges) and in our backup.",
                             appId, static_cast<unsigned long long>(realSteamId));
            return serialized;
        }
    } else {
        AC_LOG_WARN(kModule,
                    "[5466 StoreUserStats2] AppID %u: active SteamID unresolvable, frame unchanged "
                    "(setter=%llu, settee=%llu).",
                    appId, static_cast<unsigned long long>(originalSetter),
                    static_cast<unsigned long long>(originalSettee));
    }

    return kNoChange;
}

void InstallDonorProbe() {
    DonorPool::LoadLearningFile(LearningPath());
    wire::donorprobe::SetSender(SendProbeRequest);
    wire::donorprobe::SetSink(StoreProbedSchema);
    // Pacing runs on the worker queue: the recv hook must never sleep on
    // Steam's network thread. A refused submit falls back to sending now.
    wire::donorprobe::SetScheduler([](std::chrono::milliseconds delay, std::function<void()> action) {
        std::function<void()> immediate = action; // fallback when the queue is gone
        if (!workers::Submit([delay, action = std::move(action)] {
                std::this_thread::sleep_for(delay);
                action();
            }))
            immediate();
    });
    AC_LOG_INFO(kModule, "Donor probe armed (pool: %zu compiled donors, learning: %s).", DonorPool::PoolCount(),
                LearningPath().c_str());
}

void Shutdown() {
    // Stop external crack-achievement watcher & bridge before draining
    // AchievementBackup so any final unlocks flush cleanly to disk.
    CrackAchievementWatcher::Shutdown();
    CrackAchievementIngest::Shutdown();
    // Backup teardown (queue drain + final .bin copies + worker join) lives in
    // the dedicated module: here we only delegate it.
    AchievementBackup::FlushOnShutdown();
}

} // namespace ac::hooks::AchievementModule
