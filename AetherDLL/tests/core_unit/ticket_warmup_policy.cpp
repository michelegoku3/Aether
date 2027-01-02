#include "cases.h"

#include <chrono>
#include <cstdint>
#include <vector>

#include "hooks/wire/TicketWarmupPolicy.h"

void TicketWarmupPolicyTest() {
    using namespace ac::hooks::ticketwarmup::policy;
    using Clock = std::chrono::steady_clock;

    // 1. EncodeGetAppOwnershipTicketRequest produces valid field-1 varint protobuf.
    {
        CHECK(EncodeGetAppOwnershipTicketRequest(0).empty());

        const auto enc7 = EncodeGetAppOwnershipTicketRequest(7);
        CHECK_EQ(enc7.size(), std::size_t{2});
        CHECK_EQ(enc7[0], std::uint8_t{0x08});
        CHECK_EQ(enc7[1], std::uint8_t{0x07});

        // 480 = 0x1E0 -> varint [0xE0, 0x03]
        const auto enc480 = EncodeGetAppOwnershipTicketRequest(480);
        CHECK_EQ(enc480.size(), std::size_t{3});
        CHECK_EQ(enc480[0], std::uint8_t{0x08});
        CHECK_EQ(enc480[1], std::uint8_t{0xE0});
        CHECK_EQ(enc480[2], std::uint8_t{0x03});
    }

    // 2. ParseGetAppOwnershipTicketResponse decodes fields 1, 2, 3 and skips unknown fields.
    {
        // Field 1 (eresult=1): 08 01
        // Field 2 (app_id=480): 10 E0 03
        // Unknown field 9 (varint 42): 48 2A
        // Field 3 (ticket=4 bytes AA BB CC DD): 1A 04 AA BB CC DD
        const std::vector<std::uint8_t> wire = {
            0x08, 0x01, 0x10, 0xE0, 0x03, 0x48, 0x2A, 0x1A, 0x04, 0xAA, 0xBB, 0xCC, 0xDD,
        };
        OwnershipTicketWireReply reply{};
        CHECK(ParseGetAppOwnershipTicketResponse(wire.data(), wire.size(), reply));
        CHECK(reply.hasEresult);
        CHECK_EQ(reply.eresult, 1u);
        CHECK(reply.hasAppId);
        CHECK_EQ(reply.appId, 480u);
        CHECK_EQ(reply.ticket.size(), std::size_t{4});
        CHECK_EQ(reply.ticket[0], std::uint8_t{0xAA});
        CHECK_EQ(reply.ticket[3], std::uint8_t{0xDD});

        // Truncated length-delimited field must fail.
        const std::vector<std::uint8_t> truncated = {0x08, 0x01, 0x1A, 0x10, 0xAA, 0xBB};
        OwnershipTicketWireReply bad{};
        CHECK(!ParseGetAppOwnershipTicketResponse(truncated.data(), truncated.size(), bad));

        // Null pointer with non-zero length must fail.
        CHECK(!ParseGetAppOwnershipTicketResponse(nullptr, 4, bad));
    }

    // 3. State machine happy path + duplicate schedule prevention.
    {
        WarmupMachine m{};
        const auto t0 = Clock::time_point{std::chrono::seconds{100}};
        ac::steam::AppId target = 0;

        CHECK(BeginSchedule(m, t0, target));
        CHECK_EQ(target, 480u);
        CHECK(m.phase == WarmupPhase::Scheduled);

        // Concurrent trigger while Scheduled must be rejected.
        CHECK(!BeginSchedule(m, t0 + std::chrono::seconds{20}, target));

        OnSendFinished(m, true);
        CHECK(m.phase == WarmupPhase::WaitingReply);

        // Trigger during cooldown must be rejected.
        CHECK(!BeginSchedule(m, t0 + std::chrono::seconds{5}, target));

        OnTicketObserved(m);
        CHECK(m.phase == WarmupPhase::Ready);
        CHECK(IsTerminal(m));

        // Once Ready, no further warmup is ever scheduled.
        CHECK(!BeginSchedule(m, t0 + std::chrono::seconds{60}, target));
    }

    // 4. Race condition: ticket response arrives before OnSendFinished completes.
    {
        WarmupMachine m{};
        const auto t0 = Clock::time_point{std::chrono::seconds{100}};
        ac::steam::AppId target = 0;

        CHECK(BeginSchedule(m, t0, target));
        OnTicketObserved(m);
        CHECK(m.phase == WarmupPhase::Ready);

        // Late OnSendFinished(true) or (false) must NOT regress Ready.
        OnSendFinished(m, true);
        CHECK(m.phase == WarmupPhase::Ready);
        OnSendFinished(m, false);
        CHECK(m.phase == WarmupPhase::Ready);
    }

    // 5. Fallback candidate rotation on non-OK reply and attempt exhaustion.
    {
        WarmupMachine m{};
        auto t = Clock::time_point{std::chrono::seconds{100}};
        ac::steam::AppId target = 0;

        CHECK(BeginSchedule(m, t, target));
        CHECK_EQ(target, 480u);
        OnSendFinished(m, true);

        // Unrelated appId failure does not advance candidate.
        OnReplyFailed(m, 99999);
        CHECK(m.phase == WarmupPhase::WaitingReply);

        // Failure for in-flight 480 advances candidate to 7.
        OnReplyFailed(m, 480);
        CHECK(m.phase == WarmupPhase::Idle);

        t += kWarmupCooldown;
        CHECK(BeginSchedule(m, t, target));
        CHECK_EQ(target, 7u);
        OnSendFinished(m, false);

        // Exhaust remaining attempts.
        for (std::uint32_t i = m.attempts; i < kMaxWarmupAttempts; ++i) {
            t += kWarmupCooldown;
            CHECK(BeginSchedule(m, t, target));
            OnSendFinished(m, false);
        }
        CHECK(m.phase == WarmupPhase::Exhausted);
        CHECK(IsTerminal(m));
        t += kWarmupCooldown;
        CHECK(!BeginSchedule(m, t, target));
    }

    // 6. OnValidTicketObserved: persists once per session, upgrades once to warmup candidate.
    {
        CHECK(IsWarmupCandidate(480u));
        CHECK(IsWarmupCandidate(7u));
        CHECK(!IsWarmupCandidate(730u));

        WarmupMachine m{};
        // First valid ticket (even non-warmup owned app) persists and marks Ready.
        CHECK(OnValidTicketObserved(m, 730u));
        CHECK(m.phase == WarmupPhase::Ready);
        CHECK_EQ(m.persistedAppId, 730u);

        // Second non-warmup ticket does not spam persistence.
        CHECK(!OnValidTicketObserved(m, 570u));
        CHECK_EQ(m.persistedAppId, 730u);

        // Universal warmup candidate (480) upgrades persistence once.
        CHECK(OnValidTicketObserved(m, 480u));
        CHECK_EQ(m.persistedAppId, 480u);

        // Subsequent warmup candidate does not re-persist.
        CHECK(!OnValidTicketObserved(m, 480u));
        CHECK(!OnValidTicketObserved(m, 7u));
    }
}
