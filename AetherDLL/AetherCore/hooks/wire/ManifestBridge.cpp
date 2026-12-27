#include "pch.h"
#include "hooks/wire/ManifestBridge.h"

#include <chrono>
#include <mutex>
#include <optional>

#include "core/Constants.h"
#include "core/Logger.h"
#include "hooks/wire/ManifestBridgePolicy.h"
#include "network/ManifestFetch.h"
#include "network/MrcFetch.h"
#include "scripting/LuaData.h"

#include "steam_messages.pb.h"

namespace ac::hooks::ManifestBridge {
namespace {

constexpr const char* kModule = "Wire.Manifest";
constexpr std::int32_t kNoChange = -1;
constexpr std::uint32_t kSteamworksCommonRedistAppId = 228980u;
// 4500ms budget is intentional: gives remote MRC + proactive manifest fallback
// enough headroom to finish before AccessDenied passes through to Steam,
// preventing CDN 401 retry storms on slower connections.
constexpr auto kTotalRecvWait = std::chrono::milliseconds(4500);

std::mutex s_mutex;
manifestbridge::RequestTable s_requests;

} // namespace

std::int32_t HandleSend(const WireFrame& frame) {
    CContentServerDirectory_GetManifestRequestCode_Request req;
    if (!req.ParseFromArray(frame.body, static_cast<int>(frame.bodyLen)))
        return kNoChange;
    if (!req.has_depot_id() || !req.has_manifest_id())
        return kNoChange;

    // Never intercept Steamworks Common Redistributables even if a .lua lists
    // its shared depots: Valve always authorizes those natively.
    if (req.has_app_id() && req.app_id() == kSteamworksCommonRedistAppId)
        return kNoChange;

    // Only depots a .lua configures: a genuinely owned depot keeps Steam's own
    // answer, which is what makes real licenses work.
    const std::uint32_t depotId = req.depot_id();
    if (!luadata::HasDepot(depotId))
        return kNoChange;

    CMsgProtoBufHeader hdr;
    if (!hdr.ParseFromArray(frame.header, static_cast<int>(frame.headerLen)) || !hdr.has_jobid_source())
        return kNoChange;

    const manifestbridge::PendingRequest request{req.has_app_id() ? req.app_id() : 0u, depotId, req.manifest_id()};
    {
        std::lock_guard<std::mutex> lock(s_mutex);
        s_requests.Record(hdr.jobid_source(), request);
    }
    if (manifestfetch::HasLocalManifest(request.gid, request.depotId)) {
        mrcfetch::Invalidate(request.gid);
    } else {
        mrcfetch::RequestOrEscalate(request.appId, request.depotId, request.gid);
    }
    AC_LOG_INFO(kModule, "Manifest request code: app=%u depot=%u gid=%llu job=%llu.", request.appId, request.depotId,
                static_cast<unsigned long long>(request.gid), static_cast<unsigned long long>(hdr.jobid_source()));
    return kNoChange; // the request itself is never rewritten
}

std::int32_t HandleRecv(const WireFrame& frame, std::uint64_t jobIdTarget, std::uint8_t* out, std::uint32_t outCap,
                        std::uint8_t* outHeader, std::uint32_t outHeaderCap, std::int32_t* outHeaderLen) {
    if (!outHeaderLen)
        return kNoChange;

    std::optional<manifestbridge::PendingRequest> pending;
    {
        std::lock_guard<std::mutex> lock(s_mutex);
        pending = s_requests.Take(jobIdTarget);
    }
    if (!pending)
        return kNoChange;

    CMsgProtoBufHeader hdr;
    if (!hdr.ParseFromArray(frame.header, static_cast<int>(frame.headerLen)))
        return kNoChange;

    // Never clobber an already-authorized Valve reply (for example on owned/free
    // apps or shared redistributable depots whose IDs also appear in a .lua).
    CContentServerDirectory_GetManifestRequestCode_Response incomingResp;
    const bool valveAlreadyAuthorized =
        hdr.has_eresult() && hdr.eresult() == static_cast<std::int32_t>(constants::kEResultOk) &&
        incomingResp.ParseFromArray(frame.body, static_cast<int>(frame.bodyLen)) &&
        incomingResp.has_manifest_request_code() && incomingResp.manifest_request_code() != 0;
    if (valveAlreadyAuthorized)
        return kNoChange;

    // Never rewrite a reply to code 0 when the manifest is already local:
    // once Steam has issued GetManifestRequestCode it still sends a CDN request
    // without an MRC, triggering 401 storms across its content-server pool.
    // Wait within kTotalRecvWait for either ManifestDeX or a proactive manifest
    // fallback so a non-zero MRC succeeds inline or the manifest lands in
    // depotcache before AccessDenied passes through for Steam's retry.
    const auto recvStart = std::chrono::steady_clock::now();
    const auto recvDeadline = recvStart + kTotalRecvWait;
    bool local = manifestfetch::HasLocalManifest(pending->gid, pending->depotId);
    std::optional<std::uint64_t> remoteMrc;
    bool waitedForProactive = false;
    if (!local) {
        remoteMrc = mrcfetch::TryServeWithWait(pending->gid, kTotalRecvWait);
        if (!remoteMrc) {
            const auto remaining =
                std::chrono::duration_cast<std::chrono::milliseconds>(recvDeadline - std::chrono::steady_clock::now());
            if (remaining.count() > 0 &&
                manifestfetch::WaitForProactiveManifest(pending->appId, pending->depotId, pending->gid, remaining)) {
                local = true;
                waitedForProactive = true;
                mrcfetch::Invalidate(pending->gid);
            }
        }
    }
    const auto waitedMs =
        std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::steady_clock::now() - recvStart).count();
    const manifestbridge::BridgeAction action = manifestbridge::Decide(true, local, remoteMrc, valveAlreadyAuthorized);
    if (action == manifestbridge::BridgeAction::PassThrough) {
        if (waitedForProactive) {
            AC_LOG_INFO(kModule,
                        "Manifest request code pass-through (AccessDenied) for job %llu: depot=%u gid=%llu ready in "
                        "depotcache after proactive manifest fallback (%lld ms).",
                        static_cast<unsigned long long>(jobIdTarget), pending->depotId,
                        static_cast<unsigned long long>(pending->gid), static_cast<long long>(waitedMs));
        } else if (local) {
            AC_LOG_INFO(kModule,
                        "Manifest request code pass-through (AccessDenied) for job %llu: depot=%u gid=%llu already "
                        "local in depotcache (waited_ms=%lld).",
                        static_cast<unsigned long long>(jobIdTarget), pending->depotId,
                        static_cast<unsigned long long>(pending->gid), static_cast<long long>(waitedMs));
        } else {
            AC_LOG_INFO(
                kModule,
                "Manifest request code pass-through (AccessDenied) for job %llu: depot=%u gid=%llu waited_ms=%lld.",
                static_cast<unsigned long long>(jobIdTarget), pending->depotId,
                static_cast<unsigned long long>(pending->gid), static_cast<long long>(waitedMs));
        }
        return kNoChange;
    }
    hdr.set_eresult(static_cast<std::int32_t>(constants::kEResultOk));
    const std::uint32_t headerSize = static_cast<std::uint32_t>(hdr.ByteSizeLong());
    if (headerSize > outHeaderCap || !hdr.SerializeToArray(outHeader, static_cast<int>(outHeaderCap)))
        return kNoChange;
    *outHeaderLen = static_cast<std::int32_t>(headerSize);

    CContentServerDirectory_GetManifestRequestCode_Response resp;
    resp.set_manifest_request_code(*remoteMrc);
    const std::uint32_t bodySize = static_cast<std::uint32_t>(resp.ByteSizeLong());
    if (bodySize > outCap || !resp.SerializeToArray(out, static_cast<int>(outCap))) {
        *outHeaderLen = kNoChange; // abort the header edit too
        return kNoChange;
    }
    AC_LOG_INFO(kModule, "Manifest request code (ManifestDeX) for job %llu: depot=%u gid=%llu waited_ms=%lld.",
                static_cast<unsigned long long>(jobIdTarget), pending->depotId,
                static_cast<unsigned long long>(pending->gid), static_cast<long long>(waitedMs));
    return static_cast<std::int32_t>(bodySize);
}

} // namespace ac::hooks::ManifestBridge
