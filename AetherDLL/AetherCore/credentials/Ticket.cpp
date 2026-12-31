#include "pch.h"
#include "credentials/Ticket.h"

#include <chrono>
#include <cstring>
#include <unordered_map>
#include <utility>
#include <vector>

#include "core/AetherCoreState.h"
#include "core/Logger.h"
#include "credentials/CredentialStore.h"
#include "credentials/SteamId.h"
#include "hooks/wire/TicketWarmup.h"
#include "scripting/LuaData.h"

namespace ac::ticket {
namespace {

constexpr const char* kModule = "Ticket";

std::uint64_t CurrentUnixEpoch() {
    const auto now = std::chrono::system_clock::now().time_since_epoch();
    const auto secs = std::chrono::duration_cast<std::chrono::seconds>(now).count();
    return secs > 0 ? static_cast<std::uint64_t>(secs) : 0;
}

template <typename T> bool ReadValue(const std::vector<std::uint8_t>& data, std::size_t offset, T& out) {
    if (offset > data.size() || sizeof(T) > data.size() - offset)
        return false;
    std::memcpy(&out, data.data() + offset, sizeof(T));
    return true;
}

bool IsStatusOk(AppTicketStatus status) {
    return status == AppTicketStatus::OkStandard || status == AppTicketStatus::OkForged;
}

void FillMetadata(OwnershipTicket& ticket, const AppTicketInspection& inspection) {
    ticket.steamIdOffset = kAppTicketSteamIdOffset;
    ticket.signatureSize = kAppTicketSignatureSize;
    if (inspection.status == AppTicketStatus::OkForged) {
        ticket.totalSize = static_cast<std::uint32_t>(ticket.data.size() - sizeof(steam::AppId));
        ticket.appIdOffset = inspection.forgedAppIdOffset;
        ticket.signatureOffset = ticket.appIdOffset + sizeof(steam::AppId);
        return;
    }
    ticket.totalSize = static_cast<std::uint32_t>(ticket.data.size());
    ticket.appIdOffset = kAppTicketAppIdOffset;
    ticket.signatureOffset = inspection.signatureOffset;
}

struct ForgeSearchStats {
    std::size_t liveChecked = 0;
    std::size_t regChecked = 0;
    std::size_t rejectedExpired = 0;
    std::size_t rejectedLuaSpoofed = 0;
    std::size_t rejectedSteamIdMismatch = 0;
    std::size_t rejectedInvalid = 0;
};

struct SelectedForgeSource {
    forge::ForgeCandidate candidate{};
    std::vector<std::uint8_t> blob;
    forge::TicketTimestamps timestamps{};
};

void RecordRejection(ForgeSearchStats& stats, AppTicketStatus status) {
    switch (status) {
    case AppTicketStatus::Expired:
        ++stats.rejectedExpired;
        break;
    case AppTicketStatus::SteamIdMismatch:
        ++stats.rejectedSteamIdMismatch;
        break;
    default:
        ++stats.rejectedInvalid;
        break;
    }
}

std::vector<std::uint8_t> ForgeFromValidatedBlob(const std::vector<std::uint8_t>& source, steam::AppId targetAppId) {
    if (source.size() < kAppTicketSignatureSize)
        return {};
    const std::size_t bodyLen = source.size() - kAppTicketSignatureSize;
    std::vector<std::uint8_t> ticket;
    ticket.reserve(source.size() + sizeof(steam::AppId));
    ticket.insert(ticket.end(), source.begin(), source.begin() + static_cast<std::ptrdiff_t>(bodyLen));
    auto* appIdBytes = reinterpret_cast<const std::uint8_t*>(&targetAppId);
    ticket.insert(ticket.end(), appIdBytes, appIdBytes + sizeof(steam::AppId));
    ticket.insert(ticket.end(), source.begin() + static_cast<std::ptrdiff_t>(bodyLen), source.end());
    return ticket;
}

bool FindBestForgeSource(steam::AppId targetAppId, std::uint64_t activeSteamId, std::uint64_t nowEpoch,
                         SelectedForgeSource& selectedOut, ForgeSearchStats& statsOut) {
    selectedOut = {};
    statsOut = {};
    if (activeSteamId == 0) {
        AC_LOG_DEBUG(kModule, "FindBestForgeSource: activeSteamId is 0, cannot find forge source for app %u.",
                     targetAppId);
        return false;
    }

    // 1. Snapshot live ConfigStore / wire warmup tickets without holding the
    //    cache lock during inspection or registry I/O.
    std::vector<std::pair<steam::AppId, std::vector<std::uint8_t>>> liveEntries;
    {
        std::lock_guard<std::mutex> lock(g_state.configStoreTicketMutex);
        liveEntries.reserve(g_state.configStoreAppTickets.size());
        for (const auto& [appId, blob] : g_state.configStoreAppTickets) {
            if (appId != targetAppId)
                liveEntries.emplace_back(appId, blob);
        }
    }

    std::vector<forge::ForgeCandidate> eligible;
    // Keyed by (origin, appId) encoded as (origin << 32) | appId so we keep
    // the exact validated blob and avoid TOCTOU re-reads.
    auto makeKey = [](forge::TicketOrigin origin, steam::AppId appId) -> std::uint64_t {
        return (static_cast<std::uint64_t>(origin == forge::TicketOrigin::LiveCache ? 1u : 0u) << 32) | appId;
    };
    struct StoredBlob {
        std::vector<std::uint8_t> blob;
        forge::TicketTimestamps timestamps{};
    };
    std::unordered_map<std::uint64_t, StoredBlob> validatedBlobs;

    for (auto& [appId, blob] : liveEntries) {
        ++statsOut.liveChecked;
        const AppTicketInspection insp = InspectAppOwnershipTicket(blob, appId, activeSteamId, nowEpoch);
        if (insp.status == AppTicketStatus::OkStandard) {
            const forge::TicketTimestamps ts = forge::ReadTicketTimestamps(blob, insp.signatureOffset);
            eligible.push_back({appId, forge::TicketOrigin::LiveCache, false, insp.expireTime});
            validatedBlobs.emplace(makeKey(forge::TicketOrigin::LiveCache, appId), StoredBlob{std::move(blob), ts});
        } else {
            RecordRejection(statsOut, insp.status);
            AC_LOG_DEBUG(
                kModule, "FindBestForgeSource: rejected live-cache candidate %u (status=%s, expire=%u, now=%llu).",
                appId, AppTicketStatusName(insp.status), insp.expireTime, static_cast<unsigned long long>(nowEpoch));
        }
    }

    // 2. Enumerate registry-persisted AppTickets under HKCU\...\Steam\Apps\*.
    std::vector<steam::AppId> regAppIds;
    HKEY root = nullptr;
    if (RegOpenKeyExA(HKEY_CURRENT_USER, "Software\\Valve\\Steam\\Apps", 0, KEY_ENUMERATE_SUB_KEYS, &root) ==
        ERROR_SUCCESS) {
        for (DWORD index = 0;; ++index) {
            char name[64] = {};
            DWORD nameLen = static_cast<DWORD>(sizeof(name));
            FILETIME ignored{};
            if (RegEnumKeyExA(root, index, name, &nameLen, nullptr, nullptr, nullptr, &ignored) == ERROR_NO_MORE_ITEMS)
                break;
            char* end = nullptr;
            unsigned long parsed = std::strtoul(name, &end, 10);
            if (!end || *end != '\0' || parsed == 0 || parsed > UINT32_MAX)
                continue;
            const auto appId = static_cast<steam::AppId>(parsed);
            if (appId != targetAppId)
                regAppIds.push_back(appId);
        }
        RegCloseKey(root);
    }

    for (steam::AppId appId : regAppIds) {
        // Untrusted Lua-managed / spoofed apps cannot carry a genuine Valve
        // ticket; skip before reading the registry value.
        if (luadata::HasDepot(appId) || luadata::IsSpoofed(appId)) {
            std::vector<std::uint8_t> probe = credential::ReadRegistryAppOwnershipTicket(appId);
            if (!probe.empty()) {
                ++statsOut.regChecked;
                ++statsOut.rejectedLuaSpoofed;
                AC_LOG_DEBUG(kModule,
                             "FindBestForgeSource: rejected registry candidate %u (%zu bytes, untrusted lua/spoofed).",
                             appId, probe.size());
            }
            continue;
        }

        std::vector<std::uint8_t> blob = credential::ReadRegistryAppOwnershipTicket(appId);
        if (blob.empty())
            continue;
        ++statsOut.regChecked;

        const AppTicketInspection insp = InspectAppOwnershipTicket(blob, appId, activeSteamId, nowEpoch);
        if (insp.status == AppTicketStatus::OkStandard) {
            const forge::TicketTimestamps ts = forge::ReadTicketTimestamps(blob, insp.signatureOffset);
            eligible.push_back({appId, forge::TicketOrigin::Registry, false, insp.expireTime});
            validatedBlobs.emplace(makeKey(forge::TicketOrigin::Registry, appId), StoredBlob{std::move(blob), ts});
        } else {
            RecordRejection(statsOut, insp.status);
            AC_LOG_DEBUG(kModule,
                         "FindBestForgeSource: rejected registry candidate %u (status=%s, expire=%u, now=%llu).", appId,
                         AppTicketStatusName(insp.status), insp.expireTime, static_cast<unsigned long long>(nowEpoch));
        }
    }

    forge::ForgeCandidate chosen{};
    if (!forge::SelectBestForgeSource(eligible, chosen))
        return false;

    auto it = validatedBlobs.find(makeKey(chosen.origin, chosen.appId));
    if (it == validatedBlobs.end())
        return false;

    selectedOut.candidate = chosen;
    selectedOut.blob = std::move(it->second.blob);
    selectedOut.timestamps = it->second.timestamps;
    AC_LOG_DEBUG(kModule,
                 "FindBestForgeSource: selected app %u (origin=%s, expire=%u, eligible=%zu, live=%zu, reg=%zu) for "
                 "target %u.",
                 chosen.appId, forge::OriginName(chosen.origin), chosen.expireTime, eligible.size(),
                 statsOut.liveChecked, statsOut.regChecked, targetAppId);
    return true;
}

} // namespace

const char* AppTicketStatusName(AppTicketStatus status) {
    switch (status) {
    case AppTicketStatus::Empty:
        return "Empty";
    case AppTicketStatus::TooSmall:
        return "TooSmall";
    case AppTicketStatus::InvalidLayout:
        return "InvalidLayout";
    case AppTicketStatus::SteamIdMismatch:
        return "SteamIdMismatch";
    case AppTicketStatus::AppIdMismatch:
        return "AppIdMismatch";
    case AppTicketStatus::Expired:
        return "Expired";
    case AppTicketStatus::OkStandard:
        return "OkStandard";
    case AppTicketStatus::OkForged:
        return "OkForged";
    }
    return "Unknown";
}

AppTicketInspection InspectAppOwnershipTicket(const std::vector<std::uint8_t>& data, steam::AppId appId,
                                              std::uint64_t expectedSteamId, std::uint64_t nowEpoch) {
    AppTicketInspection out{};
    if (data.empty()) {
        out.status = AppTicketStatus::Empty;
        return out;
    }
    if (appId == 0 || data.size() > kMaxAppTicketBytes || data.size() < kAppTicketAppIdOffset + sizeof(steam::AppId) ||
        data.size() < kAppTicketSteamIdOffset + sizeof(std::uint64_t) || data.size() < sizeof(std::uint32_t)) {
        out.status = AppTicketStatus::TooSmall;
        AC_LOG_DEBUG(kModule, "InspectTicket app %u: invalid size %zu.", appId, data.size());
        return out;
    }

    if (!ReadValue(data, 0, out.signatureOffset) || !ReadValue(data, kAppTicketSteamIdOffset, out.steamId) ||
        !ReadValue(data, kAppTicketAppIdOffset, out.standardAppId)) {
        out.status = AppTicketStatus::TooSmall;
        return out;
    }

    // A standard ticket ends exactly at the signature. The supported forged
    // layout has one AppID immediately before that same signature. Requiring
    // exact equality avoids accepting arbitrary trailing bytes or guessing
    // that a random tail field is a forged AppID.
    const std::size_t signatureOffset = out.signatureOffset;
    const bool standardLayout =
        signatureOffset <= data.size() && kAppTicketSignatureSize == data.size() - signatureOffset;
    const bool forgedLayout = signatureOffset <= data.size() &&
                              sizeof(steam::AppId) + kAppTicketSignatureSize == data.size() - signatureOffset;

    if (!standardLayout && !forgedLayout) {
        out.status = AppTicketStatus::InvalidLayout;
        AC_LOG_DEBUG(kModule, "InspectTicket app %u: unsupported layout size=%zu signatureOffset=%u.", appId,
                     data.size(), out.signatureOffset);
        return out;
    }

    const forge::TicketTimestamps ts = forge::ReadTicketTimestamps(data, out.signatureOffset);
    out.issueTime = ts.issueTime;
    out.expireTime = ts.expireTime;

    if (expectedSteamId != 0 && out.steamId != expectedSteamId) {
        out.status = AppTicketStatus::SteamIdMismatch;
        AC_LOG_DEBUG(kModule, "InspectTicket app %u: SteamID mismatch (ticket=%llu expected=%llu).", appId,
                     static_cast<unsigned long long>(out.steamId), static_cast<unsigned long long>(expectedSteamId));
        return out;
    }

    if (standardLayout) {
        out.forgedAppIdOffset = out.signatureOffset;
        out.forgedAppId = 0;
        if (out.standardAppId != appId) {
            out.status = AppTicketStatus::AppIdMismatch;
            AC_LOG_DEBUG(kModule, "InspectTicket app %u: standard AppId mismatch (ticket=%u).", appId,
                         out.standardAppId);
            return out;
        }
        if (forge::IsTicketExpired(ts, nowEpoch)) {
            out.status = AppTicketStatus::Expired;
            AC_LOG_DEBUG(kModule, "InspectTicket app %u: expired (issue=%u expire=%u now=%llu).", appId, ts.issueTime,
                         ts.expireTime, static_cast<unsigned long long>(nowEpoch));
            return out;
        }
        out.status = AppTicketStatus::OkStandard;
        return out;
    }

    out.forgedAppIdOffset = out.signatureOffset;
    if (!ReadValue(data, out.forgedAppIdOffset, out.forgedAppId)) {
        out.status = AppTicketStatus::InvalidLayout;
        return out;
    }
    if (out.forgedAppId != appId) {
        out.status = AppTicketStatus::AppIdMismatch;
        AC_LOG_DEBUG(kModule, "InspectTicket app %u: forged AppId mismatch (forged=%u standard=%u).", appId,
                     out.forgedAppId, out.standardAppId);
        return out;
    }
    if (forge::IsTicketExpired(ts, nowEpoch)) {
        out.status = AppTicketStatus::Expired;
        AC_LOG_DEBUG(kModule, "InspectTicket app %u: forged ticket expired (issue=%u expire=%u now=%llu).", appId,
                     ts.issueTime, ts.expireTime, static_cast<unsigned long long>(nowEpoch));
        return out;
    }
    out.status = AppTicketStatus::OkForged;
    return out;
}

std::vector<std::uint8_t> ForgeAppOwnershipTicket(steam::AppId sourceAppId, steam::AppId targetAppId) {
    std::vector<std::uint8_t> source = credential::ReadAppOwnershipTicket(sourceAppId);
    if (source.empty()) {
        AC_LOG_WARN(kModule, "ForgeTicket: source ticket for AppId %u is empty.", sourceAppId);
        return {};
    }

    const std::uint64_t activeSteamId = steamid::GetActiveSteamId64();
    const AppTicketInspection insp = InspectAppOwnershipTicket(source, sourceAppId, activeSteamId, CurrentUnixEpoch());
    if (insp.status != AppTicketStatus::OkStandard) {
        AC_LOG_WARN(kModule, "ForgeTicket: source ticket for AppId %u failed inspection (status=%s).", sourceAppId,
                    AppTicketStatusName(insp.status));
        return {};
    }

    std::vector<std::uint8_t> ticket = ForgeFromValidatedBlob(source, targetAppId);
    if (ticket.empty()) {
        AC_LOG_WARN(kModule, "ForgeTicket: source ticket size %zu smaller than signature size.", source.size());
        return {};
    }
    AC_LOG_DEBUG(kModule, "ForgeTicket: forged ticket for target app %u using source app %u (new size %zu).",
                 targetAppId, sourceAppId, ticket.size());
    return ticket;
}

bool GetAppOwnershipTicket(steam::AppId appId, OwnershipTicket& ticketOut) {
    ticketOut = {};
    const std::uint64_t activeSteamId = steamid::GetActiveSteamId64();
    if (appId == 0 || activeSteamId == 0) {
        ++g_state.ticketForgeFailureCount;
        AC_LOG_WARN(kModule, "GetAppOwnershipTicket: missing app ID or active SteamID (app=%u).", appId);
        return false;
    }

    const std::uint64_t nowEpoch = CurrentUnixEpoch();

    ticketOut.data = credential::ReadAppOwnershipTicket(appId);
    AppTicketInspection inspection = InspectAppOwnershipTicket(ticketOut.data, appId, activeSteamId, nowEpoch);
    if (IsStatusOk(inspection.status)) {
        FillMetadata(ticketOut, inspection);
        const forge::TicketTimestamps ts = forge::ReadTicketTimestamps(ticketOut.data, inspection.signatureOffset);
        AC_LOG_DEBUG(kModule,
                     "GetAppOwnershipTicket: valid direct ticket for app %u (status=%s, expire=%u, ttl=%lldh).", appId,
                     AppTicketStatusName(inspection.status), inspection.expireTime,
                     static_cast<long long>(forge::RemainingTtlHours(ts, nowEpoch)));
        return true;
    }
    if (!ticketOut.data.empty()) {
        AC_LOG_INFO(kModule,
                    "GetAppOwnershipTicket: direct ticket for app %u rejected (status=%s, expire=%u, now=%llu); "
                    "falling back to forge.",
                    appId, AppTicketStatusName(inspection.status), inspection.expireTime,
                    static_cast<unsigned long long>(nowEpoch));
    }

    SelectedForgeSource selected{};
    ForgeSearchStats stats{};
    if (!FindBestForgeSource(appId, activeSteamId, nowEpoch, selected, stats)) {
        ++g_state.ticketForgeFailureCount;
        AC_LOG_WARN(kModule,
                    "No forge source available for app %u (checked live=%zu reg=%zu; rejected: expired=%zu, "
                    "lua_spoofed=%zu, steamid_mismatch=%zu, invalid=%zu); requesting active ticket warmup.",
                    appId, stats.liveChecked, stats.regChecked, stats.rejectedExpired, stats.rejectedLuaSpoofed,
                    stats.rejectedSteamIdMismatch, stats.rejectedInvalid);
        hooks::TicketWarmup::RequestWarmup("forge-miss");
        ticketOut = {};
        return false;
    }
    if (forge::ShouldMarkWarmupReady(selected.candidate.origin)) {
        hooks::TicketWarmup::MarkReady();
    }

    ticketOut.data = ForgeFromValidatedBlob(selected.blob, appId);
    inspection = InspectAppOwnershipTicket(ticketOut.data, appId, activeSteamId, nowEpoch);
    if (!IsStatusOk(inspection.status)) {
        ++g_state.ticketForgeFailureCount;
        AC_LOG_WARN(kModule, "Forged AppTicket invalid for app %u from source %u (origin=%s, status=%s).", appId,
                    selected.candidate.appId, forge::OriginName(selected.candidate.origin),
                    AppTicketStatusName(inspection.status));
        ticketOut = {};
        return false;
    }

    FillMetadata(ticketOut, inspection);
    ++g_state.ticketForgeSuccessCount;
    AC_LOG_INFO(kModule, "Forged AppTicket for app %u from source %u (origin=%s, %zu bytes, expire=%u, ttl=%lldh).",
                appId, selected.candidate.appId, forge::OriginName(selected.candidate.origin), ticketOut.data.size(),
                selected.candidate.expireTime,
                static_cast<long long>(forge::RemainingTtlHours(selected.timestamps, nowEpoch)));
    return true;
}

} // namespace ac::ticket
