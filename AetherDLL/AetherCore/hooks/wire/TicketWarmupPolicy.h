#pragma once

#include <array>
#include <chrono>
#include <cstddef>
#include <cstdint>
#include <vector>

#include "core/Constants.h"
#include "core/SteamTypes.h"

// ---------------------------------------------------------------------------
// TicketWarmupPolicy — pure wire codec and state machine for active
// AppOwnershipTicket warmup (EMsg 857 / 858).
//
// Keeps protobuf encoding/decoding and retry/cooldown/fallback transitions
// free of Win32 and PacketRouter dependencies so they are unit-tested
// deterministically without a live Steam session.
// ---------------------------------------------------------------------------
namespace ac::hooks::ticketwarmup::policy {

inline constexpr std::array<steam::AppId, 2> kWarmupCandidates = {constants::kSpacewarAppId, 7};
inline constexpr std::uint32_t kMaxWarmupAttempts = 6;
inline constexpr std::chrono::seconds kWarmupCooldown{10};
inline constexpr std::size_t kMaxWireTicketBytes = 64u * 1024u;

enum class WarmupPhase {
    Idle,
    Scheduled,
    WaitingReply,
    Ready,
    Exhausted,
};

struct WarmupMachine {
    WarmupPhase phase = WarmupPhase::Idle;
    std::size_t candidateIndex = 0;
    std::uint32_t attempts = 0;
    steam::AppId inFlightAppId = 0;
    steam::AppId persistedAppId = 0;
    std::chrono::steady_clock::time_point lastAttemptAt{};
    bool hasLastAttempt = false;
};

inline bool IsWarmupCandidate(steam::AppId appId) {
    for (steam::AppId candidate : kWarmupCandidates) {
        if (candidate == appId)
            return true;
    }
    return false;
}

struct OwnershipTicketWireReply {
    std::uint32_t eresult = 2; // k_EResultFail default per Steam proto
    steam::AppId appId = 0;
    std::vector<std::uint8_t> ticket;
    bool hasEresult = false;
    bool hasAppId = false;
};

inline bool IsTerminal(const WarmupMachine& m) {
    return m.phase == WarmupPhase::Ready || m.phase == WarmupPhase::Exhausted;
}

inline bool BeginSchedule(WarmupMachine& m, std::chrono::steady_clock::time_point now, steam::AppId& appIdOut) {
    appIdOut = 0;
    if (IsTerminal(m) || m.phase == WarmupPhase::Scheduled)
        return false;
    if (m.attempts >= kMaxWarmupAttempts) {
        m.phase = WarmupPhase::Exhausted;
        return false;
    }
    if (m.hasLastAttempt && (now - m.lastAttemptAt) < kWarmupCooldown)
        return false;

    m.phase = WarmupPhase::Scheduled;
    m.lastAttemptAt = now;
    m.hasLastAttempt = true;
    ++m.attempts;
    appIdOut = kWarmupCandidates[m.candidateIndex % kWarmupCandidates.size()];
    m.inFlightAppId = appIdOut;
    return true;
}

inline void OnSendFinished(WarmupMachine& m, bool sentOk) {
    if (IsTerminal(m))
        return;
    if (sentOk) {
        m.phase = WarmupPhase::WaitingReply;
        return;
    }
    m.inFlightAppId = 0;
    m.phase = (m.attempts >= kMaxWarmupAttempts) ? WarmupPhase::Exhausted : WarmupPhase::Idle;
}

inline void OnTicketObserved(WarmupMachine& m) {
    m.phase = WarmupPhase::Ready;
    m.inFlightAppId = 0;
}

// Marks warmup Ready when a validated wire ticket arrives and returns true when
// this session should persist the ticket to the registry for offline restarts:
//   - Always persists the first validated wire ticket of the session.
//   - Upgrades once to a universal warmup candidate (480/7) if an arbitrary
//     owned app was persisted first.
//   - Never spams repeated registry writes once persisted.
inline bool OnValidTicketObserved(WarmupMachine& m, steam::AppId appId) {
    OnTicketObserved(m);
    if (appId == 0)
        return false;
    if (m.persistedAppId == 0) {
        m.persistedAppId = appId;
        return true;
    }
    if (IsWarmupCandidate(appId) && !IsWarmupCandidate(m.persistedAppId)) {
        m.persistedAppId = appId;
        return true;
    }
    return false;
}

inline void OnReplyFailed(WarmupMachine& m, steam::AppId appId) {
    if (IsTerminal(m))
        return;
    if (appId == 0 || appId != m.inFlightAppId)
        return;
    m.candidateIndex = (m.candidateIndex + 1) % kWarmupCandidates.size();
    m.inFlightAppId = 0;
    m.phase = (m.attempts >= kMaxWarmupAttempts) ? WarmupPhase::Exhausted : WarmupPhase::Idle;
}

inline std::vector<std::uint8_t> EncodeGetAppOwnershipTicketRequest(steam::AppId appId) {
    if (appId == 0)
        return {};
    std::vector<std::uint8_t> out;
    out.reserve(6);
    out.push_back(0x08); // field 1 (app_id), wire type 0 (varint)
    std::uint32_t v = appId;
    while (v >= 0x80u) {
        out.push_back(static_cast<std::uint8_t>((v & 0x7Fu) | 0x80u));
        v >>= 7;
    }
    out.push_back(static_cast<std::uint8_t>(v));
    return out;
}

namespace detail {

inline bool ReadVarint(const std::uint8_t* data, std::size_t len, std::size_t& pos, std::uint64_t& valueOut) {
    valueOut = 0;
    unsigned shift = 0;
    while (pos < len && shift < 64) {
        const std::uint8_t byte = data[pos++];
        valueOut |= static_cast<std::uint64_t>(byte & 0x7Fu) << shift;
        if ((byte & 0x80u) == 0)
            return true;
        shift += 7;
    }
    return false;
}

} // namespace detail

inline bool ParseGetAppOwnershipTicketResponse(const std::uint8_t* body, std::size_t bodyLen,
                                               OwnershipTicketWireReply& out) {
    out = {};
    if (bodyLen > 0 && !body)
        return false;

    std::size_t pos = 0;
    while (pos < bodyLen) {
        std::uint64_t tag = 0;
        if (!detail::ReadVarint(body, bodyLen, pos, tag))
            return false;
        const std::uint32_t fieldNumber = static_cast<std::uint32_t>(tag >> 3);
        const std::uint32_t wireType = static_cast<std::uint32_t>(tag & 0x7u);

        if (wireType == 0) {
            std::uint64_t val = 0;
            if (!detail::ReadVarint(body, bodyLen, pos, val))
                return false;
            if (fieldNumber == 1) {
                out.eresult = static_cast<std::uint32_t>(val);
                out.hasEresult = true;
            } else if (fieldNumber == 2) {
                out.appId = static_cast<steam::AppId>(val);
                out.hasAppId = true;
            }
        } else if (wireType == 1) {
            if (bodyLen - pos < 8)
                return false;
            pos += 8;
        } else if (wireType == 2) {
            std::uint64_t segLen = 0;
            if (!detail::ReadVarint(body, bodyLen, pos, segLen))
                return false;
            if (segLen > bodyLen - pos)
                return false;
            if (fieldNumber == 3) {
                if (segLen > kMaxWireTicketBytes)
                    return false;
                out.ticket.assign(body + pos, body + pos + static_cast<std::size_t>(segLen));
            }
            pos += static_cast<std::size_t>(segLen);
        } else if (wireType == 5) {
            if (bodyLen - pos < 4)
                return false;
            pos += 4;
        } else {
            return false;
        }
    }
    return true;
}

} // namespace ac::hooks::ticketwarmup::policy
