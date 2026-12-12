#pragma once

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
//   * Ready:    a valid non-zero MRC is cached until kPositiveTtl expires.
//   * Served:   the MRC was returned to Steam; if Steam comes back asking for
//               the exact same GID before the manifest lands in depotcache,
//               the CDN rejected the MRC so the cache invalidates it and
//               escalates immediately to the manifest-staging fallback.
//   * Failed:   negative cooldown (kNegativeTtl) to avoid hammering the
//               provider on 404s or outages while escalating to fallback.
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
    EscalateFallback, // negative cooldown or rejected MRC: use manifest fallback
};

class MrcCache {
  public:
    using Clock = std::chrono::steady_clock;
    using TimePoint = Clock::time_point;

    static constexpr std::size_t kMaxEntries = 512;
    static constexpr auto kPositiveTtl = std::chrono::seconds(240);
    static constexpr auto kNegativeTtl = std::chrono::seconds(60);

    SendDecision OnSend(std::uint64_t gid, TimePoint now) {
        if (gid == 0)
            return SendDecision::EscalateFallback;

        auto it = entries_.find(gid);
        if (it == entries_.end()) {
            Insert(gid, Entry{State::Fetching, 0, {}});
            return SendDecision::StartFetch;
        }

        Entry& entry = it->second;
        switch (entry.state) {
        case State::Fetching:
            return SendDecision::WaitInFlight;
        case State::Ready:
            if (now < entry.deadline)
                return SendDecision::AlreadyReady;
            entry = Entry{State::Fetching, 0, {}};
            return SendDecision::StartFetch;
        case State::Served:
            if (now < entry.deadline) {
                // Steam asked for an MRC for the same GID again without saving
                // the manifest locally: treat the served MRC as rejected.
                entry = Entry{State::Failed, 0, now + kNegativeTtl};
                return SendDecision::EscalateFallback;
            }
            entry = Entry{State::Fetching, 0, {}};
            return SendDecision::StartFetch;
        case State::Failed:
            if (now < entry.deadline)
                return SendDecision::EscalateFallback;
            entry = Entry{State::Fetching, 0, {}};
            return SendDecision::StartFetch;
        }
        return SendDecision::EscalateFallback;
    }

    void CompleteSuccess(std::uint64_t gid, std::uint64_t mrc, TimePoint now) {
        if (gid == 0)
            return;
        if (mrc == 0) {
            CompleteFailure(gid, now);
            return;
        }
        InsertOrAssign(gid, Entry{State::Ready, mrc, now + kPositiveTtl});
    }

    void CompleteFailure(std::uint64_t gid, TimePoint now) {
        if (gid == 0)
            return;
        InsertOrAssign(gid, Entry{State::Failed, 0, now + kNegativeTtl});
    }

    std::optional<std::uint64_t> TryServe(std::uint64_t gid, TimePoint now) {
        const auto it = entries_.find(gid);
        if (it == entries_.end())
            return std::nullopt;

        Entry& entry = it->second;
        if ((entry.state == State::Ready || entry.state == State::Served) && now < entry.deadline && entry.mrc != 0) {
            entry.state = State::Served;
            return entry.mrc;
        }
        return std::nullopt;
    }

    bool IsFetching(std::uint64_t gid) const {
        const auto it = entries_.find(gid);
        return it != entries_.end() && it->second.state == State::Fetching;
    }

    void Invalidate(std::uint64_t gid) { entries_.erase(gid); }

    void Clear() {
        entries_.clear();
        order_.clear();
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
        TimePoint deadline{};
    };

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
};

} // namespace ac::mrccache
