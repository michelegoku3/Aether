#pragma once

#include <algorithm>
#include <cstdint>
#include <deque>
#include <string>
#include <unordered_map>
#include <unordered_set>
#include <vector>

// ---------------------------------------------------------------------------
// Pure decision + body model for the client achievement page.
//
// The client asks for the schema (Player.GetGameAchievements#1) and the user
// state (Player.GetUserAchievements#1) together, before either reply exists.
// For a managed app the server answers the state with an empty body, so the
// page shows nothing even though the local .bin holds the real unlocks.
//
// This header decides whether to answer from local state and builds the body
// model. It is free of logs, g_state and Windows so the decision table can be
// tested directly. `FillReply` writes the model into a response message; the
// message type is a template parameter so no protobuf type is declared here.
//
// The shape was verified against the client: one
// entry per schema achievement (locked ones included), `progress_float` always
// present, and one `is_achievable` group per group the schema lists. The page
// draws its rows from this reply, so a locked achievement with no entry, or a
// reply with no entries at all, leaves the section blank. `progress_float` is
// the row's counter: an entry without it, or with a stale 0, draws an empty bar
// even when the game recorded progress.
// ---------------------------------------------------------------------------
namespace ac::achieve {

// One achievement of the captured schema (GetGameAchievements reply).
//
// `key` and `groupid` drive the page rebuild; the remaining fields exist only
// for the schema file the overlay reads (AchievementSchemaExport.h), which is
// written when Steam itself refuses to send one.
struct SchemaEntry {
    std::uint32_t key = 0; // internal_key = bucket * 256 + bit
    std::uint32_t groupid = 0;
    std::string internalName; // the game's API name; empty when the reply had none
    std::string name;         // display name in the language the capture was made in
    std::string description;
    std::string icon;
    std::string iconGray;
    bool hidden = false;
};

struct ReplyEntry {
    std::uint32_t key = 0;
    bool unlocked = false;
    std::uint32_t unlockTime = 0; // 0 when the bit is set without a recorded date
    float progress = 0.0f;        // raw stat value; 0 when the game keeps none
};

struct ReplyGroup {
    std::uint32_t groupid = 0;
};

struct Reply {
    std::vector<ReplyEntry> entries; // schema order
    std::vector<ReplyGroup> groups;  // schema order
};

enum class Verdict {
    Passthrough, // leave Valve's frame untouched
    Hold,        // schema or local state not ready: answer this reply later
    Rebuild      // replace the two blocks this module owns
};

struct Input {
    bool managed = false;     // configured .lua app, not genuinely owned
    bool schemaKnown = false; // a GetGameAchievements reply was captured
    bool stateLoaded = false; // the local .bin read finished (the file may be absent)
    std::vector<SchemaEntry> entries;
    std::vector<std::uint32_t> groups;
    std::unordered_map<std::uint32_t, std::uint32_t> unlocked; // key -> time
    std::unordered_map<std::uint32_t, float> progress;         // key -> counter value
};

struct Decision {
    Verdict verdict = Verdict::Passthrough;
    const char* reason = "";
    Reply reply;
};

// Decision table, in the order the guards apply. Every "pass" leaves Valve's
// frame untouched; "hold" keeps the client's job pending until the data it
// needs exists (the caller delivers the rebuilt reply through its own outbox).
inline Decision Decide(const Input& in) {
    Decision decision;
    if (!in.managed) {
        decision.reason = "not-managed";
        return decision;
    }
    if (!in.schemaKnown || in.entries.empty()) {
        decision.verdict = Verdict::Hold;
        decision.reason = "no-schema";
        return decision;
    }
    if (!in.stateLoaded) {
        decision.verdict = Verdict::Hold;
        decision.reason = "no-state";
        return decision;
    }

    decision.reply.entries.reserve(in.entries.size());
    for (const SchemaEntry& entry : in.entries) {
        ReplyEntry out;
        out.key = entry.key;
        const auto it = in.unlocked.find(entry.key);
        if (it != in.unlocked.end()) {
            out.unlocked = true;
            out.unlockTime = it->second;
        }
        const auto progress = in.progress.find(entry.key);
        if (progress != in.progress.end())
            out.progress = progress->second;
        decision.reply.entries.push_back(out);
    }
    decision.reply.groups.reserve(in.groups.size());
    for (const std::uint32_t groupid : in.groups)
        decision.reply.groups.push_back(ReplyGroup{groupid});

    decision.verdict = Verdict::Rebuild;
    decision.reason = "rebuilt";
    return decision;
}

// Writes the decision's model into a response message: the two blocks Aether
// owns, and nothing else, so `schema_version`/`schema_hash` and every unknown
// field Valve sent are re-emitted. An entry is emitted for every achievement,
// locked or not, because the page reads its rows from this reply.
template <typename Response> void FillReply(Response& reply, const Decision& decision) {
    reply.clear_achievements();
    reply.clear_groups();
    for (const ReplyEntry& entry : decision.reply.entries) {
        auto* item = reply.add_achievements();
        item->set_internal_key(entry.key);
        if (entry.unlocked) {
            item->set_unlocked(true);
            item->set_unlock_time(entry.unlockTime);
        }
        // Presence matters more than the value: an entry without it leaves the
        // row blank on the page.
        item->set_progress_float(entry.progress);
    }
    for (const ReplyGroup& group : decision.reply.groups) {
        auto* item = reply.add_groups();
        item->set_groupid(group.groupid);
        item->set_is_achievable(true);
    }
}

// Pure deduplication and cooldown gate for on-demand Player.GetGameAchievements
// requests when the client asks for user achievements while its own catalog is
// already cached locally.
class SchemaFetchGate {
  public:
    static constexpr std::uint64_t kInFlightTimeoutMs = 10000;
    static constexpr std::size_t kMaxInFlight = 64;

    bool TryBegin(std::uint32_t appId, std::uint64_t nowMs) {
        if (appId == 0 || knownEmpty_.contains(appId))
            return false;
        const auto it = inFlight_.find(appId);
        if (it != inFlight_.end()) {
            if (nowMs >= it->second && (nowMs - it->second) < kInFlightTimeoutMs)
                return false;
            it->second = nowMs;
            return true;
        }
        while (inFlightOrder_.size() >= kMaxInFlight) {
            inFlight_.erase(inFlightOrder_.front());
            inFlightOrder_.pop_front();
        }
        inFlight_.emplace(appId, nowMs);
        inFlightOrder_.push_back(appId);
        return true;
    }

    void MarkFailed(std::uint32_t appId) { EraseInFlight(appId); }

    void MarkResolved(std::uint32_t appId) {
        EraseInFlight(appId);
        knownEmpty_.erase(appId);
    }

    void MarkEmpty(std::uint32_t appId) {
        EraseInFlight(appId);
        if (appId != 0)
            knownEmpty_.insert(appId);
    }

    bool IsKnownEmpty(std::uint32_t appId) const { return knownEmpty_.contains(appId); }

    bool IsInFlight(std::uint32_t appId, std::uint64_t nowMs) const {
        const auto it = inFlight_.find(appId);
        if (it == inFlight_.end())
            return false;
        return nowMs >= it->second && (nowMs - it->second) < kInFlightTimeoutMs;
    }

  private:
    void EraseInFlight(std::uint32_t appId) {
        if (inFlight_.erase(appId) == 0)
            return;
        const auto order = std::find(inFlightOrder_.begin(), inFlightOrder_.end(), appId);
        if (order != inFlightOrder_.end())
            inFlightOrder_.erase(order);
    }

    std::unordered_map<std::uint32_t, std::uint64_t> inFlight_;
    std::deque<std::uint32_t> inFlightOrder_;
    std::unordered_set<std::uint32_t> knownEmpty_;
};

// Synthesizes minimal schema entries and a default group from the keys parsed
// out of UserGameStatsSchema_<appid>.bin when the CM catalog never arrived.
inline void FallbackSchemaFromKeys(const std::vector<std::uint32_t>& keys, std::vector<SchemaEntry>& entries,
                                   std::vector<std::uint32_t>& groups) {
    entries.clear();
    groups.clear();
    if (keys.empty())
        return;
    entries.reserve(keys.size());
    for (const std::uint32_t key : keys) {
        SchemaEntry entry;
        entry.key = key;
        entry.groupid = 0;
        entries.push_back(std::move(entry));
    }
    groups.push_back(0);
}

} // namespace ac::achieve
