#pragma once

#include <algorithm>
#include <charconv>
#include <chrono>
#include <cstddef>
#include <cstdint>
#include <deque>
#include <optional>
#include <string_view>
#include <unordered_map>

// ---------------------------------------------------------------------------
// Manifest Request Code (MRC) in-memory state machine.
//
// Tracks remote ManifestDeX MRC lookups keyed by manifest GID so the network
// hook (ManifestBridge) stays strictly non-blocking and self-healing:
//   * Fetching: an async HTTP lookup is already in flight (single-flight).
//   * Ready:    a valid non-zero MRC is cached until kReadyTtl expires.
//   * Served:   the MRC was returned to Steam; if Steam comes back asking for
//               the exact same GID within kServedRejectionWindow before the
//               manifest lands in depotcache, the CDN rejected the MRC so the
//               cache records `rejectedMrc`, invalidates it and escalates
//               immediately to the manifest-staging fallback.
//   * Failed:   negative cooldown (kNegativeTtl) to avoid hammering the
//               provider on 404s or outages while escalating to fallback.
//
// Also guards against ManifestDeX returning the exact same previously rejected
// MRC after cooldown, and opens a temporary session circuit breaker after
// kCircuitBreakerThreshold consecutive CDN rejections when a fallback provider
// is available.
//
// Kept header-only and free of WinHTTP/Steam state so every transition is
// unit-testable with a deterministic clock.
// ---------------------------------------------------------------------------
namespace ac::mrccache {

// Parses a plain decimal uint64 MRC from an HTTP body after trimming ASCII
// whitespace. Rejects empty bodies, zero, non-digits and overflow.
inline std::optional<std::uint64_t> ParseMrcResponse(std::string_view body) {
    auto isSpace = [](char ch) { return ch == ' ' || ch == '\t' || ch == '\r' || ch == '\n'; };
    while (!body.empty() && isSpace(body.front()))
        body.remove_prefix(1);
    while (!body.empty() && isSpace(body.back()))
        body.remove_suffix(1);
    if (body.empty())
        return std::nullopt;

    std::uint64_t value = 0;
    const char* begin = body.data();
    const char* end = body.data() + body.size();
    const auto [ptr, ec] = std::from_chars(begin, end, value, 10);
    if (ec != std::errc{} || ptr != end || value == 0)
        return std::nullopt;
    return value;
}

enum class SendDecision {
    StartFetch,       // no active lookup: start an async ManifestDeX request
    WaitInFlight,     // lookup already in flight for this GID
    AlreadyReady,     // valid MRC is already cached and ready for HandleRecv
    EscalateFallback, // negative cooldown, rejected MRC, or circuit open: use manifest fallback
};

enum class EscalationReason {
    None,
    InvalidGid,
    NegativeCooldown,
    RejectedMrc,
    CircuitOpen,
};

struct SendResult {
    SendDecision decision = SendDecision::StartFetch;
    EscalationReason reason = EscalationReason::None;
    std::uint64_t rejectedMrc = 0;
    bool circuitJustOpened = false;
    int consecutiveRejections = 0;
    std::chrono::seconds circuitRemaining{0};
};

enum class CompleteOutcome {
    Ready,
    RejectedDuplicate,
    Invalid,
};

struct CompleteRejectedResult {
    bool circuitJustOpened = false;
    int consecutiveRejections = 0;
    std::chrono::seconds circuitRemaining{0};
};

class MrcCache {
  public:
    using Clock = std::chrono::steady_clock;
    using TimePoint = Clock::time_point;

    static constexpr std::size_t kMaxEntries = 512;
    static constexpr auto kReadyTtl = std::chrono::seconds(180);
    static constexpr auto kPositiveTtl = kReadyTtl;
    static constexpr auto kServedRejectionWindow = std::chrono::seconds(1800);
    static constexpr auto kNegativeTtl = std::chrono::seconds(60);
    static constexpr int kCircuitBreakerThreshold = 2;
    static constexpr auto kCircuitBreakerCooldown = std::chrono::seconds(180);

    SendResult EvaluateSend(std::uint64_t gid, TimePoint now, bool fallbackAvailable = true) {
        if (gid == 0)
            return SendResult{SendDecision::EscalateFallback, EscalationReason::InvalidGid};

        std::uint64_t preservedRejectedMrc = 0;
        auto it = entries_.find(gid);
        if (it != entries_.end()) {
            Entry& entry = it->second;
            preservedRejectedMrc = entry.rejectedMrc;
            switch (entry.state) {
            case State::Fetching:
                return SendResult{SendDecision::WaitInFlight};
            case State::Ready:
                if (now < entry.mrcDeadline)
                    return SendResult{SendDecision::AlreadyReady};
                break;
            case State::Served:
                if (now < entry.rejectionDeadline) {
                    // Steam asked for an MRC for the same GID again without
                    // saving the manifest locally: treat the served MRC as rejected.
                    const std::uint64_t rejected = entry.mrc;
                    entry.rejectedMrc = rejected;
                    entry.state = State::Failed;
                    entry.mrc = 0;
                    entry.negativeDeadline = now + kNegativeTtl;
                    bool circuitJustOpened = false;
                    if (fallbackAvailable) {
                        RecordRejection(now, circuitJustOpened);
                    }
                    return SendResult{
                        SendDecision::EscalateFallback, EscalationReason::RejectedMrc, rejected, circuitJustOpened,
                        consecutiveRejections_,         CircuitRemaining(now)};
                }
                break;
            case State::Failed:
                if (now < entry.negativeDeadline)
                    return SendResult{SendDecision::EscalateFallback, EscalationReason::NegativeCooldown,
                                      entry.rejectedMrc};
                break;
            }
        }

        if (fallbackAvailable && now < circuitOpenUntil_) {
            Entry next{};
            next.state = State::Failed;
            next.rejectedMrc = preservedRejectedMrc;
            next.negativeDeadline = std::min(circuitOpenUntil_, now + kNegativeTtl);
            InsertOrAssign(gid, next);
            return SendResult{SendDecision::EscalateFallback, EscalationReason::CircuitOpen,
                              preservedRejectedMrc,           false,
                              consecutiveRejections_,         CircuitRemaining(now)};
        }

        Entry next{};
        next.state = State::Fetching;
        next.rejectedMrc = preservedRejectedMrc;
        InsertOrAssign(gid, next);
        return SendResult{SendDecision::StartFetch};
    }

    SendDecision OnSend(std::uint64_t gid, TimePoint now, bool fallbackAvailable = true) {
        return EvaluateSend(gid, now, fallbackAvailable).decision;
    }

    CompleteOutcome CompleteSuccess(std::uint64_t gid, std::uint64_t mrc, TimePoint now,
                                    bool fallbackAvailable = true) {
        if (gid == 0)
            return CompleteOutcome::Invalid;
        if (mrc == 0) {
            CompleteFailure(gid, now);
            return CompleteOutcome::Invalid;
        }
        if (auto it = entries_.find(gid);
            it != entries_.end() && it->second.rejectedMrc != 0 && it->second.rejectedMrc == mrc) {
            it->second.state = State::Failed;
            it->second.mrc = 0;
            it->second.negativeDeadline = now + kNegativeTtl;
            if (fallbackAvailable) {
                bool dummy = false;
                RecordRejection(now, dummy);
            }
            return CompleteOutcome::RejectedDuplicate;
        }
        Entry next{};
        next.state = State::Ready;
        next.mrc = mrc;
        next.mrcDeadline = now + kReadyTtl;
        InsertOrAssign(gid, next);
        return CompleteOutcome::Ready;
    }

    void CompleteFailure(std::uint64_t gid, TimePoint now) {
        if (gid == 0)
            return;
        std::uint64_t preservedRejectedMrc = 0;
        if (auto it = entries_.find(gid); it != entries_.end())
            preservedRejectedMrc = it->second.rejectedMrc;
        Entry next{};
        next.state = State::Failed;
        next.rejectedMrc = preservedRejectedMrc;
        next.negativeDeadline = now + kNegativeTtl;
        InsertOrAssign(gid, next);
    }

    CompleteRejectedResult CompleteRejected(std::uint64_t gid, std::uint64_t rejectedMrc, TimePoint now,
                                            bool fallbackAvailable = true) {
        CompleteRejectedResult result{};
        if (gid == 0)
            return result;
        Entry next{};
        next.state = State::Failed;
        next.mrc = 0;
        next.rejectedMrc = rejectedMrc;
        next.negativeDeadline = now + kNegativeTtl;
        InsertOrAssign(gid, next);
        if (fallbackAvailable) {
            RecordRejection(now, result.circuitJustOpened);
            result.consecutiveRejections = consecutiveRejections_;
            result.circuitRemaining = CircuitRemaining(now);
        }
        return result;
    }

    bool IsRejectedMrc(std::uint64_t gid, std::uint64_t mrc) const {
        if (mrc == 0)
            return false;
        const auto it = entries_.find(gid);
        return it != entries_.end() && it->second.rejectedMrc == mrc;
    }

    std::optional<std::uint64_t> TryServe(std::uint64_t gid, TimePoint now) {
        const auto it = entries_.find(gid);
        if (it == entries_.end())
            return std::nullopt;

        Entry& entry = it->second;
        if ((entry.state == State::Ready || entry.state == State::Served) && now < entry.mrcDeadline &&
            entry.mrc != 0) {
            if (entry.state == State::Ready) {
                entry.state = State::Served;
                entry.rejectionDeadline = now + kServedRejectionWindow;
            }
            return entry.mrc;
        }
        return std::nullopt;
    }

    bool IsFetching(std::uint64_t gid) const {
        const auto it = entries_.find(gid);
        return it != entries_.end() && it->second.state == State::Fetching;
    }

    // Returns true when a Served entry was cleared (meaning the manifest landed
    // locally after ManifestDeX served an MRC, so the rejection streak resets).
    bool Invalidate(std::uint64_t gid) {
        const auto it = entries_.find(gid);
        if (it == entries_.end())
            return false;
        const bool wasServed = it->second.state == State::Served;
        if (wasServed)
            consecutiveRejections_ = 0;
        entries_.erase(it);
        return wasServed;
    }

    void Clear() {
        entries_.clear();
        order_.clear();
        consecutiveRejections_ = 0;
        circuitOpenUntil_ = {};
    }

    std::size_t Size() const { return entries_.size(); }

  private:
    enum class State {
        Fetching,
        Ready,
        Served,
        Failed,
    };

    struct Entry {
        State state = State::Fetching;
        std::uint64_t mrc = 0;
        std::uint64_t rejectedMrc = 0;
        TimePoint mrcDeadline{};
        TimePoint rejectionDeadline{};
        TimePoint negativeDeadline{};
    };

    void RecordRejection(TimePoint now, bool& outCircuitJustOpened) {
        outCircuitJustOpened = false;
        consecutiveRejections_ += 1;
        if (consecutiveRejections_ >= kCircuitBreakerThreshold) {
            circuitOpenUntil_ = now + kCircuitBreakerCooldown;
            consecutiveRejections_ = 0;
            outCircuitJustOpened = true;
        }
    }

    std::chrono::seconds CircuitRemaining(TimePoint now) const {
        if (now >= circuitOpenUntil_)
            return std::chrono::seconds{0};
        return std::chrono::duration_cast<std::chrono::seconds>(circuitOpenUntil_ - now);
    }

    void Insert(std::uint64_t gid, const Entry& entry) {
        while (entries_.size() >= kMaxEntries && !order_.empty()) {
            entries_.erase(order_.front());
            order_.pop_front();
        }
        entries_.emplace(gid, entry);
        order_.push_back(gid);
    }

    void InsertOrAssign(std::uint64_t gid, const Entry& entry) {
        auto it = entries_.find(gid);
        if (it != entries_.end()) {
            it->second = entry;
            return;
        }
        Insert(gid, entry);
    }

    std::unordered_map<std::uint64_t, Entry> entries_;
    std::deque<std::uint64_t> order_;
    int consecutiveRejections_ = 0;
    TimePoint circuitOpenUntil_{};
};

} // namespace ac::mrccache
