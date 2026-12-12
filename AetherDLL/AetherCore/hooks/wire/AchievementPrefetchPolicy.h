#pragma once

#include <algorithm>
#include <charconv>
#include <cstdint>
#include <deque>
#include <limits>
#include <map>
#include <string>
#include <string_view>
#include <unordered_set>

// ============================================================================
// AchievementPrefetch — when Aether asks the CM for a game's achievement
// catalog on its own.
//
// The client fixes an app's schema before its first GetUserStats request of a
// session and does not re-read the file afterwards, so a catalog written later
// in that session only helps the next start. Asking for the catalog at startup
// closes the gap: the file is there before the client looks.
//
// Two reasons not to ask: the schema file already exists (a Steam download or an
// earlier transcription), or the CM already answered "no achievements" for this
// app recently. That answer is remembered in a hint file and retried after
// kEmptyAnswerTtlSeconds, because an update can add achievements to a game that
// had none.
// ============================================================================
namespace ac::hooks::wire::prefetch {

// How long a "no achievements" answer is trusted before asking again.
inline constexpr std::uint64_t kEmptyAnswerTtlSeconds = 7ull * 24ull * 60ull * 60ull;

// "<appid> <unix>" per app, sorted by id.
using Markers = std::map<std::uint32_t, std::uint64_t>;

// Reads the hint file. Unknown or malformed lines are dropped: the file is
// user-visible and editable, so one bad line must never hide the rest.
inline Markers ParseMarkers(const std::string& text) {
    Markers out;
    std::size_t start = 0;
    while (start < text.size()) {
        std::size_t end = text.find('\n', start);
        if (end == std::string::npos)
            end = text.size();
        std::string_view line(text.data() + start, end - start);
        start = end + 1;
        if (!line.empty() && line.back() == '\r')
            line.remove_suffix(1);
        const std::size_t space = line.find(' ');
        if (space == std::string_view::npos)
            continue;
        std::uint32_t appId = 0;
        std::uint64_t at = 0;
        const auto [appEnd, appError] = std::from_chars(line.data(), line.data() + space, appId);
        if (appError != std::errc{} || appEnd != line.data() + space || appId == 0)
            continue;
        const auto [atEnd, atError] = std::from_chars(line.data() + space + 1, line.data() + line.size(), at);
        if (atError != std::errc{} || atEnd != line.data() + line.size() || at == 0)
            continue;
        out[appId] = at; // a later line for the same app wins
    }
    return out;
}

// Sorted output: the file is meant to be read and diffed by a human.
inline std::string EncodeMarkers(const Markers& markers) {
    std::string out;
    for (const auto& [appId, at] : markers) {
        out += std::to_string(appId);
        out.push_back(' ');
        out += std::to_string(at);
        out.push_back('\n');
    }
    return out;
}

// True while a recorded empty answer is still trusted. A clock that moved
// backwards (at > now) is not trusted: asking again is always safe.
inline bool IsAnswerFresh(std::uint64_t at, std::uint64_t now) {
    if (at == 0 || now < at)
        return false;
    return now - at < kEmptyAnswerTtlSeconds;
}

// Ask only what no schema file covers and no fresh empty answer explains.
inline bool ShouldAsk(bool schemaFileExists, bool answerFresh) { return !schemaFileExists && !answerFresh; }

// One pass covers the normal case; one retry pass covers requests sent while
// the CM session was still logging on.
inline constexpr std::uint8_t kMaxPrefetchPasses = 2;

// Pure scheduling state machine for startup + hot-reload schema prefetch.
//
// Invariants:
// - Each app is attempted at most once per session (unless AbandonPending
//   releases unsent apps when the send path never became usable).
// - Newly enqueued apps (readyAtMs == 0) are popped ahead of apps waiting on
//   their retry gap, so a hot-reloaded .lua never stalls behind an earlier
//   app's retry timer.
// - MarkResolved prevents a late ScheduleRetry from re-queuing an app whose
//   reply already landed on the network thread while the worker was returning
//   from the send call.
class PrefetchQueue {
  public:
    struct Item {
        std::uint32_t appId = 0;
        std::uint8_t attempt = 0;
        std::uint64_t readyAtMs = 0;
    };

    bool Enqueue(std::uint32_t appId) {
        if (appId == 0 || attempted_.contains(appId))
            return false;
        attempted_.insert(appId);
        pending_.push_back(Item{appId, 0, 0});
        return true;
    }

    void MarkResolved(std::uint32_t appId) {
        if (appId == 0)
            return;
        resolved_.insert(appId);
        std::erase_if(pending_, [appId](const Item& item) { return item.appId == appId; });
    }

    bool ScheduleRetry(std::uint32_t appId, std::uint8_t previousAttempt, std::uint64_t nowMs,
                       std::uint64_t retryGapMs) {
        if (appId == 0 || resolved_.contains(appId))
            return false;
        const std::uint8_t nextAttempt = static_cast<std::uint8_t>(previousAttempt + 1);
        if (nextAttempt >= kMaxPrefetchPasses)
            return false;
        pending_.push_back(Item{appId, nextAttempt, nowMs + retryGapMs});
        return true;
    }

    // Pops the first due item (readyAtMs <= nowMs) and sets outWaitMs = 0.
    // Otherwise returns false and sets outWaitMs to the earliest wait (0 if empty).
    bool NextDue(std::uint64_t nowMs, std::uint32_t& outAppId, std::uint8_t& outAttempt, std::uint64_t& outWaitMs) {
        outWaitMs = 0;
        if (pending_.empty())
            return false;
        std::uint64_t earliestWait = std::numeric_limits<std::uint64_t>::max();
        for (auto it = pending_.begin(); it != pending_.end(); ++it) {
            if (it->readyAtMs <= nowMs) {
                outAppId = it->appId;
                outAttempt = it->attempt;
                pending_.erase(it);
                return true;
            }
            earliestWait = std::min(earliestWait, it->readyAtMs - nowMs);
        }
        outWaitMs = earliestWait;
        return false;
    }

    // Releases still-pending items when the send path never became usable, so a
    // later hot-reload once logged on can enqueue them again.
    void AbandonPending() {
        for (const Item& item : pending_) {
            if (item.attempt == 0)
                attempted_.erase(item.appId);
        }
        pending_.clear();
    }

    bool Empty() const { return pending_.empty(); }
    std::size_t PendingCount() const { return pending_.size(); }
    std::size_t AttemptedCount() const { return attempted_.size(); }

  private:
    std::deque<Item> pending_;
    std::unordered_set<std::uint32_t> attempted_;
    std::unordered_set<std::uint32_t> resolved_;
};

} // namespace ac::hooks::wire::prefetch
