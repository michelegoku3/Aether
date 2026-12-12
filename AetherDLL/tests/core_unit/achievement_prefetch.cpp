#include "cases.h"

#include <cstdint>
#include <string>

#include "hooks/wire/AchievementPrefetchPolicy.h"

void AchievementPrefetchPolicyTest() {
    namespace pf = ac::hooks::wire::prefetch;

    // The marker file is a hint, never a contract: "<appid> <unix>" lines, one
    // per app whose reply listed no achievement. Malformed lines are dropped and
    // a later line for the same app wins, so a hand-edited file stays usable.
    const std::string text = "4809710 1794804374\n"
                             "105600 1794800000\r\n" // CRLF from a Windows editor
                             "bad line\n"
                             "0 1794800000\n"       // app 0 does not exist
                             "4809710 1794900000\n" // later line wins
                             "105600\n"
                             "3618390 not-a-number\n"
                             "  \n";
    const pf::Markers markers = pf::ParseMarkers(text);
    CHECK_EQ(markers.size(), static_cast<std::size_t>(2));
    CHECK_EQ(markers.at(4809710u), 1794900000ull);
    CHECK_EQ(markers.at(105600u), 1794800000ull);

    // Sorted output: a stable, diffable file for a support bundle.
    CHECK_EQ(pf::EncodeMarkers(markers), std::string("105600 1794800000\n4809710 1794900000\n"));
    CHECK_EQ(pf::ParseMarkers(pf::EncodeMarkers(markers)), markers);
    CHECK(pf::ParseMarkers("").empty());
    CHECK(pf::EncodeMarkers({}).empty());

    // An empty answer is trusted for a week: within that window Aether does not
    // ask again, after it it does (an update can add achievements).
    constexpr std::uint64_t now = 1795000000ull;
    CHECK(pf::IsAnswerFresh(now - 1, now));
    CHECK(pf::IsAnswerFresh(now - (pf::kEmptyAnswerTtlSeconds - 1), now));
    CHECK(!pf::IsAnswerFresh(now - pf::kEmptyAnswerTtlSeconds, now));
    CHECK(!pf::IsAnswerFresh(now - (pf::kEmptyAnswerTtlSeconds + 1), now));
    CHECK(!pf::IsAnswerFresh(0, now));        // no answer recorded
    CHECK(!pf::IsAnswerFresh(now + 60, now)); // clock moved backwards: ask

    // The decision: ask only for what has no schema file and no fresh empty
    // answer. A schema file on disk is proof the catalog was obtained (Steam's
    // download or an earlier transcription).
    CHECK(pf::ShouldAsk(false, false));
    CHECK(!pf::ShouldAsk(true, false));
    CHECK(!pf::ShouldAsk(false, true));
    CHECK(!pf::ShouldAsk(true, true));

    // Queue state machine: deduplicates across repeated triggers (startup +
    // hot-reload), schedules at most one retry pass, and never lets a waiting
    // retry delay a newly hot-reloaded app.
    pf::PrefetchQueue queue;
    CHECK(queue.Empty());
    CHECK(!queue.Enqueue(0));
    CHECK(queue.Enqueue(4809710));
    CHECK(!queue.Enqueue(4809710)); // duplicate while pending
    CHECK(queue.Enqueue(1817070));
    CHECK_EQ(queue.PendingCount(), static_cast<std::size_t>(2));

    std::uint32_t appId = 0;
    std::uint8_t attempt = 0;
    std::uint64_t waitMs = 999;

    // Pass 1 pops in FIFO order.
    CHECK(queue.NextDue(1000, appId, attempt, waitMs));
    CHECK_EQ(appId, 4809710u);
    CHECK_EQ(attempt, static_cast<std::uint8_t>(0));
    CHECK_EQ(waitMs, 0ull);
    CHECK(queue.ScheduleRetry(4809710, attempt, 1000, 8000));

    // Second app is still immediately due.
    CHECK(queue.NextDue(1150, appId, attempt, waitMs));
    CHECK_EQ(appId, 1817070u);
    CHECK_EQ(attempt, static_cast<std::uint8_t>(0));

    // Race case: reply arrives and resolves 1817070 before ScheduleRetry runs.
    queue.MarkResolved(1817070);
    CHECK(!queue.ScheduleRetry(1817070, attempt, 1150, 8000));

    // Only 4809710's retry remains, due at 9000 ms (7850 ms from now).
    CHECK(!queue.NextDue(1150, appId, attempt, waitMs));
    CHECK_EQ(waitMs, 7850ull);

    // Hot-reload adds a new app while 4809710 is waiting on its 8 s retry:
    // the new app must jump ahead immediately without waiting.
    CHECK(queue.Enqueue(2371090));
    CHECK(queue.NextDue(1400, appId, attempt, waitMs));
    CHECK_EQ(appId, 2371090u);
    CHECK_EQ(attempt, static_cast<std::uint8_t>(0));
    CHECK(queue.ScheduleRetry(2371090, attempt, 1400, 8000));

    // Resolving a waiting retry drops it immediately.
    queue.MarkResolved(2371090);
    CHECK_EQ(queue.PendingCount(), static_cast<std::size_t>(1));

    // At 9000 ms, 4809710's retry (pass 2) becomes due; after pass 2 no further
    // retry is scheduled.
    CHECK(queue.NextDue(9000, appId, attempt, waitMs));
    CHECK_EQ(appId, 4809710u);
    CHECK_EQ(attempt, static_cast<std::uint8_t>(1));
    CHECK(!queue.ScheduleRetry(4809710, attempt, 9000, 8000));
    CHECK(queue.Empty());
    CHECK(!queue.NextDue(9000, appId, attempt, waitMs));
    CHECK_EQ(waitMs, 0ull);

    // Once attempted in this session, a later unrelated reload does not re-ask.
    CHECK(!queue.Enqueue(4809710));
    CHECK(!queue.Enqueue(1817070));
    CHECK(!queue.Enqueue(2371090));

    // If the send path never became usable, AbandonPending releases unsent apps
    // so a later reload (after login completes) can enqueue them again.
    CHECK(queue.Enqueue(999001));
    queue.AbandonPending();
    CHECK(queue.Empty());
    CHECK(queue.Enqueue(999001));
}
