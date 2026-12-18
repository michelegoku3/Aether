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
#include "hooks/wire/PacketRouter.h"
#include "hooks/wire/TicketWarmupPolicy.h"

namespace ac::hooks::TicketWarmup {
namespace {

namespace policy = ticketwarmup::policy;
constexpr const char* kModule = "Wire.TicketWarmup";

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
        credential::CacheConfigStoreAppOwnershipTicket(reply.appId, reply.ticket);
        {
            std::lock_guard<std::mutex> lock(g_state.ticketWarmup.mutex);
            policy::OnTicketObserved(g_state.ticketWarmup.machine);
        }
        g_state.ticketWarmup.done.store(true, std::memory_order_release);
        AC_LOG_INFO(kModule, "Cached AppOwnershipTicket from wire response for app %u (%zu bytes); warmup ready.",
                    reply.appId, reply.ticket.size());
        return;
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
