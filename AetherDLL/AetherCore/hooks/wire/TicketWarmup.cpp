#include "pch.h"
#include "hooks/wire/TicketWarmup.h"

#include <chrono>
#include <mutex>
#include <string>
#include <vector>

#include "core/AetherCoreState.h"
#include "core/Constants.h"
#include "core/Logger.h"
#include "core/Workers.h"
#include "credentials/CredentialStore.h"
#include "credentials/SteamId.h"
#include "credentials/Ticket.h"
#include "credentials/TicketForgePolicy.h"
#include "hooks/wire/PacketRouter.h"
#include "hooks/wire/TicketWarmupPolicy.h"

namespace ac::hooks::TicketWarmup {
namespace {

namespace policy = ticketwarmup::policy;
constexpr const char* kModule = "Wire.TicketWarmup";

std::uint64_t CurrentUnixEpoch() {
    const auto now = std::chrono::system_clock::now().time_since_epoch();
    const auto secs = std::chrono::duration_cast<std::chrono::seconds>(now).count();
    return secs > 0 ? static_cast<std::uint64_t>(secs) : 0;
}

} // namespace

void MarkReady() {
    if (g_state.ticketWarmup.done.load(std::memory_order_acquire))
        return;
    {
        std::lock_guard<std::mutex> lock(g_state.ticketWarmup.mutex);
        policy::OnTicketObserved(g_state.ticketWarmup.machine);
    }
    g_state.ticketWarmup.done.store(true, std::memory_order_release);
    AC_LOG_DEBUG_ONCE(kModule, "Ownership ticket forge source already available locally; warmup marked ready.");
}

void RequestWarmup(const char* reason) {
    if (g_state.ticketWarmup.done.load(std::memory_order_acquire) ||
        g_state.shuttingDown.load(std::memory_order_acquire)) {
        return;
    }

    steam::AppId targetAppId = 0;
    std::uint32_t attemptNum = 0;
    {
        std::lock_guard<std::mutex> lock(g_state.ticketWarmup.mutex);
        const auto now = std::chrono::steady_clock::now();
        if (!policy::BeginSchedule(g_state.ticketWarmup.machine, now, targetAppId)) {
            if (policy::IsTerminal(g_state.ticketWarmup.machine)) {
                g_state.ticketWarmup.done.store(true, std::memory_order_release);
            }
            return;
        }
        attemptNum = g_state.ticketWarmup.machine.attempts;
    }

    const std::string reasonCopy = reason ? reason : "unknown";
    const bool submitted = workers::Submit([targetAppId, attemptNum, reasonCopy] {
        if (g_state.shuttingDown.load(std::memory_order_acquire) ||
            g_state.ticketWarmup.done.load(std::memory_order_acquire)) {
            std::lock_guard<std::mutex> lock(g_state.ticketWarmup.mutex);
            policy::OnSendFinished(g_state.ticketWarmup.machine, false);
            return;
        }

        const std::vector<std::uint8_t> body = policy::EncodeGetAppOwnershipTicketRequest(targetAppId);
        const bool sent = !body.empty() && SendClientFrame(constants::emsg::kClientGetAppOwnershipTicket, body.data(),
                                                           static_cast<std::uint32_t>(body.size()));

        bool exhausted = false;
        {
            std::lock_guard<std::mutex> lock(g_state.ticketWarmup.mutex);
            policy::OnSendFinished(g_state.ticketWarmup.machine, sent);
            if (policy::IsTerminal(g_state.ticketWarmup.machine)) {
                g_state.ticketWarmup.done.store(true, std::memory_order_release);
                exhausted = (g_state.ticketWarmup.machine.phase == policy::WarmupPhase::Exhausted);
            }
        }

        if (sent) {
            AC_LOG_INFO(kModule, "Requested ownership ticket warmup for app %u (reason=%s, attempt=%u/%u).",
                        targetAppId, reasonCopy.c_str(), attemptNum, policy::kMaxWarmupAttempts);
        } else if (exhausted) {
            AC_LOG_WARN(kModule, "Ownership ticket warmup exhausted after %u attempts (last app=%u, reason=%s).",
                        attemptNum, targetAppId, reasonCopy.c_str());
        } else {
            AC_LOG_DEBUG(kModule,
                         "Ownership ticket warmup send deferred for app %u (reason=%s, attempt=%u/%u, wire not ready).",
                         targetAppId, reasonCopy.c_str(), attemptNum, policy::kMaxWarmupAttempts);
        }
    });

    if (!submitted) {
        std::lock_guard<std::mutex> lock(g_state.ticketWarmup.mutex);
        policy::OnSendFinished(g_state.ticketWarmup.machine, false);
        AC_LOG_DEBUG(kModule, "Ownership ticket warmup skipped for app %u (workers shut down).", targetAppId);
    }
}

void OnRecvOwnershipTicketResponse(const WireFrame& frame) {
    policy::OwnershipTicketWireReply reply{};
    if (!policy::ParseGetAppOwnershipTicketResponse(frame.body, frame.bodyLen, reply)) {
        AC_LOG_WARN(kModule, "Failed to parse ClientGetAppOwnershipTicketResponse (len=%u).", frame.bodyLen);
        return;
    }

    if (reply.eresult == constants::kEResultOk && reply.appId != 0 && !reply.ticket.empty()) {
        const std::uint64_t activeSteamId = steamid::GetActiveSteamId64();
        const std::uint64_t nowEpoch = CurrentUnixEpoch();
        const ticket::AppTicketInspection insp =
            ticket::InspectAppOwnershipTicket(reply.ticket, reply.appId, activeSteamId, nowEpoch);

        if (insp.status == ticket::AppTicketStatus::OkStandard) {
            credential::CacheConfigStoreAppOwnershipTicket(reply.appId, reply.ticket);
            bool shouldPersist = false;
            {
                std::lock_guard<std::mutex> lock(g_state.ticketWarmup.mutex);
                shouldPersist = policy::OnValidTicketObserved(g_state.ticketWarmup.machine, reply.appId);
            }
            g_state.ticketWarmup.done.store(true, std::memory_order_release);

            const ticket::forge::TicketTimestamps ts =
                ticket::forge::ReadTicketTimestamps(reply.ticket, insp.signatureOffset);
            const std::int64_t ttlHours = ticket::forge::RemainingTtlHours(ts, nowEpoch);
            AC_LOG_INFO(kModule,
                        "Cached AppOwnershipTicket from wire response for app %u (%zu bytes, issue=%u, expire=%u, "
                        "ttl=%lldh, persist=%d); warmup ready.",
                        reply.appId, reply.ticket.size(), insp.issueTime, insp.expireTime,
                        static_cast<long long>(ttlHours), shouldPersist ? 1 : 0);

            if (shouldPersist && !g_state.shuttingDown.load(std::memory_order_acquire)) {
                const steam::AppId persistAppId = reply.appId;
                const std::uint32_t persistExpire = insp.expireTime;
                std::vector<std::uint8_t> persistBlob = std::move(reply.ticket);
                const bool queued = workers::Submit([persistAppId, persistExpire, blob = std::move(persistBlob)]() {
                    if (g_state.shuttingDown.load(std::memory_order_acquire))
                        return;
                    if (credential::WriteAppOwnershipTicket(persistAppId, blob)) {
                        AC_LOG_INFO(kModule,
                                    "Persisted warmup AppOwnershipTicket for app %u (%zu bytes, expire=%u) to "
                                    "registry.",
                                    persistAppId, blob.size(), persistExpire);
                    } else {
                        AC_LOG_WARN(kModule,
                                    "Failed to persist warmup AppOwnershipTicket for app %u (%zu bytes) to registry.",
                                    persistAppId, blob.size());
                    }
                });
                if (!queued) {
                    AC_LOG_DEBUG(kModule,
                                 "Skipped async persistence of warmup AppOwnershipTicket for app %u (workers shut "
                                 "down).",
                                 persistAppId);
                }
            }
            return;
        }

        AC_LOG_WARN(kModule,
                    "Rejected wire AppOwnershipTicket for app %u (%zu bytes, status=%s, expire=%u, now=%llu); not "
                    "caching.",
                    reply.appId, reply.ticket.size(), ticket::AppTicketStatusName(insp.status), insp.expireTime,
                    static_cast<unsigned long long>(nowEpoch));
    }

    bool exhausted = false;
    {
        std::lock_guard<std::mutex> lock(g_state.ticketWarmup.mutex);
        policy::OnReplyFailed(g_state.ticketWarmup.machine, reply.appId);
        if (policy::IsTerminal(g_state.ticketWarmup.machine)) {
            g_state.ticketWarmup.done.store(true, std::memory_order_release);
            exhausted = (g_state.ticketWarmup.machine.phase == policy::WarmupPhase::Exhausted);
        }
    }
    AC_LOG_WARN(kModule, "AppOwnershipTicketResponse for app %u failed (eresult=%u, ticketBytes=%zu, exhausted=%d).",
                reply.appId, reply.eresult, reply.ticket.size(), exhausted ? 1 : 0);
}

} // namespace ac::hooks::TicketWarmup
