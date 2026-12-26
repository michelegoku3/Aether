#include "pch.h"
#include "hooks/wire/AchievementUserState.h"

#include <charconv>
#include <cstring>
#include <map>
#include <string>
#include <vector>

#include "utils/KeyValues.h"

namespace ac::achieve {
namespace {

constexpr std::uint8_t kTypeFloat = 0x03;

// UserGameStats_<account>_<appid>.bin (KV1):
//
//   "cache" {
//       <bucket> { "data" <value or bitfield> "pendingbits" <bitfield>
//                  "AchievementTimes" { <bit> <time> } }
//       ...
//   }
//
// `data` is the unlock bitfield of an achievement bucket and the current value
// of a stat bucket: the schema reply decides which is which, because only its
// internal keys are ever looked up. Type 0x02 stores an integer, 0x03 a float.
//
// `pendingbits` holds the bits the server has not answered for yet; for an app
// the account does not own nothing is ever confirmed, so the unlock is the
// union of the two masks. An `AchievementTimes` entry is a third source: a
// dated bit counts as unlocked even when both masks are clear.
struct Walker final : kv1::Visitor {
    explicit Walker(UserState& state) : out(state) {}

    UserState& out;
    bool inCache = false;
    std::uint32_t bucket = 0;
    bool haveBucket = false;
    std::uint32_t dataMask = 0;
    std::uint32_t pendingMask = 0;
    bool haveMask = false;
    float dataValue = 0.0f;
    bool haveValue = false;
    bool isFloatValue = false;
    bool inTimes = false;
    std::unordered_map<std::uint32_t, std::uint32_t> times; // bit -> unix time

    static bool ParseId(const std::string& text, std::uint32_t& value) {
        const auto [end, error] = std::from_chars(text.data(), text.data() + text.size(), value);
        return error == std::errc{} && end == text.data() + text.size();
    }

    static float FromBits(std::uint32_t bits) {
        float value = 0.0f;
        std::memcpy(&value, &bits, sizeof(value));
        return value;
    }

    // Publishes the bucket collected so far. Called on the closing 0x08 and once
    // more at end of stream, so a truncated final bucket still counts.
    void FlushBucket() {
        if (haveBucket) {
            if (haveMask) {
                const std::uint32_t mask = dataMask | pendingMask;
                for (std::uint32_t bit = 0; bit < 32; ++bit) {
                    if ((mask & (1u << bit)) == 0)
                        continue;
                    const auto it = times.find(bit);
                    out.unlocked[bucket * 256u + bit] = it == times.end() ? 0u : it->second;
                }
            }
            for (const auto& [bit, time] : times) {
                const std::uint32_t key = bucket * 256u + bit;
                if (!out.unlocked.contains(key))
                    out.unlocked[key] = time;
            }
            if (haveValue) {
                out.values[bucket] = dataValue;
                if (isFloatValue)
                    out.floatStats.insert(bucket);
            }
        }
        bucket = 0;
        haveBucket = false;
        dataMask = 0;
        pendingMask = 0;
        haveMask = false;
        dataValue = 0.0f;
        haveValue = false;
        isFloatValue = false;
        inTimes = false;
        times.clear();
    }

    void OnDictBegin(const std::string& name, int depth) override {
        if (depth == 0) {
            inCache = name == "cache";
            return;
        }
        if (!inCache)
            return;
        if (depth == 1) {
            std::uint32_t id = 0;
            haveBucket = ParseId(name, id);
            bucket = id;
        } else if (depth == 2 && name == "AchievementTimes") {
            inTimes = true;
        }
    }

    void OnDictEnd(int depth) override {
        if (depth == 1)
            FlushBucket();
        else if (depth == 2)
            inTimes = false;
        else if (depth == 0)
            inCache = false;
    }

    void OnInt32(const std::string& key, std::uint8_t type, std::int32_t value, int depth) override {
        if (!inCache)
            return;
        if (depth == 2 && key == "data") {
            dataMask = static_cast<std::uint32_t>(value);
            haveMask = true;
            isFloatValue = type == kTypeFloat;
            dataValue = isFloatValue ? FromBits(static_cast<std::uint32_t>(value)) : static_cast<float>(value);
            haveValue = true;
        } else if (depth == 2 && key == "pendingbits") {
            pendingMask = static_cast<std::uint32_t>(value);
            haveMask = true;
        } else if (depth == 3 && inTimes) {
            std::uint32_t bit = 0;
            if (ParseId(key, bit) && bit < 32 && value > 0)
                times[bit] = static_cast<std::uint32_t>(value);
        }
    }
};

} // namespace

bool ParseUserState(const std::uint8_t* data, std::size_t size, UserState& out) {
    if (!data || size == 0)
        return false;
    Walker walker(out);
    const bool wellFormed = kv1::WalkBinary(data, size, walker);
    walker.FlushBucket();
    return wellFormed;
}

void MergeUserState(UserState& into, const UserState& from) {
    for (const auto& [key, time] : from.unlocked) {
        const auto it = into.unlocked.find(key);
        if (it == into.unlocked.end()) {
            into.unlocked.emplace(key, time);
            continue;
        }
        // The earliest observation of a bit is the true one: a later read can
        // repeat the date or lose it, never make it older. A bit set with no
        // date (0) is weaker than any recorded date and never replaces one.
        if (time != 0 && (it->second == 0 || time < it->second))
            it->second = time;
    }
    // A stat's value is a snapshot, not an observation: the file being read
    // keeps the value it has, and the other copy only fills the gaps.
    for (const auto& [stat, value] : from.values) {
        if (into.values.emplace(stat, value).second && from.floatStats.contains(stat))
            into.floatStats.insert(stat);
    }
}

namespace {

void WriteCStr(std::vector<std::uint8_t>& out, const std::string& text) {
    out.insert(out.end(), text.begin(), text.end());
    out.push_back(0x00);
}

void WriteDictBegin(std::vector<std::uint8_t>& out, const std::string& name) {
    out.push_back(0x00);
    WriteCStr(out, name);
}

void WriteInt32(std::vector<std::uint8_t>& out, const std::string& key, std::uint32_t value) {
    out.push_back(0x02);
    WriteCStr(out, key);
    for (int i = 0; i < 4; ++i)
        out.push_back(static_cast<std::uint8_t>((value >> (8 * i)) & 0xFFu));
}

void WriteFloat32(std::vector<std::uint8_t>& out, const std::string& key, float value) {
    std::uint32_t bits = 0;
    std::memcpy(&bits, &value, sizeof(bits));
    out.push_back(kTypeFloat);
    WriteCStr(out, key);
    for (int i = 0; i < 4; ++i)
        out.push_back(static_cast<std::uint8_t>((bits >> (8 * i)) & 0xFFu));
}

void WriteDictEnd(std::vector<std::uint8_t>& out) { out.push_back(0x08); }

} // namespace

std::vector<std::uint8_t> SerializeUserState(const UserState& state) {
    struct BucketData {
        std::uint32_t mask = 0;
        std::map<std::uint32_t, std::uint32_t> times;
    };
    std::map<std::uint32_t, BucketData> achBuckets;
    for (const auto& [key, time] : state.unlocked) {
        const std::uint32_t bucket = key / 256u;
        const std::uint32_t bit = key % 256u;
        if (bit >= 32u)
            continue;
        auto& b = achBuckets[bucket];
        b.mask |= (1u << bit);
        if (time != 0u)
            b.times[bit] = time;
    }

    std::map<std::uint32_t, float> statBuckets;
    for (const auto& [statId, value] : state.values) {
        if (!achBuckets.contains(statId))
            statBuckets[statId] = value;
    }

    std::vector<std::uint8_t> out;
    out.reserve(64u + achBuckets.size() * 64u + statBuckets.size() * 16u);

    WriteDictBegin(out, "cache");
    WriteInt32(out, "crc", 0u);
    WriteInt32(out, "PendingChanges", 1u);

    for (const auto& [bucket, b] : achBuckets) {
        WriteDictBegin(out, std::to_string(bucket));
        WriteInt32(out, "data", b.mask);
        WriteInt32(out, "state", 2u);
        WriteInt32(out, "pendingbits", b.mask);
        if (!b.times.empty()) {
            WriteDictBegin(out, "AchievementTimes");
            for (const auto& [bit, time] : b.times)
                WriteInt32(out, std::to_string(bit), time);
            WriteDictEnd(out);
        }
        WriteDictEnd(out);
    }

    for (const auto& [statId, value] : statBuckets) {
        WriteDictBegin(out, std::to_string(statId));
        if (state.floatStats.contains(statId)) {
            WriteFloat32(out, "data", value);
        } else {
            WriteInt32(out, "data", static_cast<std::uint32_t>(static_cast<std::int32_t>(value)));
        }
        WriteInt32(out, "state", 2u);
        WriteDictEnd(out);
    }

    WriteDictEnd(out); // cache
    WriteDictEnd(out); // stream
    return out;
}

bool HasUnlockMissingFrom(const UserState& snapshot, const UserState& live) {
    for (const auto& [key, time] : snapshot.unlocked) {
        if (!live.unlocked.contains(key))
            return true;
    }
    return false;
}

} // namespace ac::achieve
