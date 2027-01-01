#include "cases.h"

#include <cstdint>
#include <string>

#include "hooks/wire/AchievementUiPolicy.h"

namespace {

ac::achieve::SchemaEntry Entry(std::uint32_t key, std::uint32_t groupid) {
    ac::achieve::SchemaEntry entry;
    entry.key = key;
    entry.groupid = groupid;
    return entry;
}

} // namespace

void AchievementPolicy() {
    using namespace ac::achieve;

    Input base;
    base.managed = true;
    base.schemaKnown = true;
    base.stateLoaded = true;
    base.entries = {Entry(256, 0), Entry(258, 0), Entry(259, 0)};
    base.groups = {0};
    base.unlocked = {{258, 1700000000u}};

    // --- guard order ---------------------------------------------------------
    {
        Input in = base;
        in.managed = false;
        auto d = Decide(in);
        CHECK(d.verdict == Verdict::Passthrough);
        CHECK(std::string(d.reason) == "not-managed");

        // No schema: the caller holds the reply until the schema arrives.
        in = base;
        in.schemaKnown = false;
        in.entries.clear();
        d = Decide(in);
        CHECK(d.verdict == Verdict::Hold);
        CHECK(std::string(d.reason) == "no-schema");

        // A captured schema with no achievements is the same cold case.
        in = base;
        in.entries.clear();
        d = Decide(in);
        CHECK(d.verdict == Verdict::Hold);
        CHECK(std::string(d.reason) == "no-schema");

        // The local .bin read has not finished yet.
        in = base;
        in.stateLoaded = false;
        d = Decide(in);
        CHECK(d.verdict == Verdict::Hold);
        CHECK(std::string(d.reason) == "no-state");
    }

    // --- partial progress: every schema achievement is answered --------------
    {
        const auto d = Decide(base);
        CHECK(d.verdict == Verdict::Rebuild);
        CHECK(std::string(d.reason) == "rebuilt");
        CHECK(d.reply.entries.size() == 3);
        CHECK(d.reply.entries[0].key == 256);
        CHECK(!d.reply.entries[0].unlocked);
        CHECK(d.reply.entries[1].key == 258);
        CHECK(d.reply.entries[1].unlocked);
        CHECK(d.reply.entries[1].unlockTime == 1700000000u);
        CHECK(d.reply.entries[2].key == 259);
        CHECK(!d.reply.entries[2].unlocked);
        CHECK(d.reply.groups.size() == 1);
        CHECK(d.reply.groups[0].groupid == 0);
    }

    // --- no local unlock still lists every achievement ------------------------
    // The client draws the game page's list from this reply; Valve's own reply
    // for an app the account does not own is empty. A reply that skipped the
    // locked entries would leave the section with nothing to show, so an empty
    // or absent stats file answers "0 of N", never "nothing".
    {
        Input in = base;
        in.unlocked.clear();
        const auto d = Decide(in);
        CHECK(d.verdict == Verdict::Rebuild);
        CHECK(d.reply.entries.size() == 3);
        CHECK(!d.reply.entries[0].unlocked);
        CHECK(!d.reply.entries[1].unlocked);
        CHECK(!d.reply.entries[2].unlocked);
        CHECK(d.reply.groups.size() == 1);
        CHECK(d.reply.groups[0].groupid == 0);
    }

    // --- the counter travels with the entry it belongs to --------------------
    {
        Input in = base;
        in.progress = {{258, 17.0f}, {999, 40.0f}};
        const auto d = Decide(in);
        CHECK(d.reply.entries.size() == 3);
        CHECK(d.reply.entries[0].progress == 0.0f); // no counter for this one
        CHECK(d.reply.entries[1].progress == 17.0f);
        CHECK(d.reply.entries[1].unlocked); // unlocked entries keep their counter
        CHECK(d.reply.entries[2].progress == 0.0f);
    }

    // --- order is the schema order, not the bit order nor the map order ------
    {
        Input in = base;
        in.entries = {Entry(768, 3), Entry(256, 0), Entry(512, 1)};
        in.groups = {3, 0, 1};
        in.unlocked = {{768, 30u}, {256, 10u}, {512, 20u}};
        const auto d = Decide(in);
        CHECK(d.reply.entries.size() == 3);
        CHECK(d.reply.entries[0].key == 768);
        CHECK(d.reply.entries[1].key == 256);
        CHECK(d.reply.entries[2].key == 512);
        CHECK(d.reply.groups.size() == 3);
        CHECK(d.reply.groups[0].groupid == 3);
        CHECK(d.reply.groups[1].groupid == 0);
        CHECK(d.reply.groups[2].groupid == 1);
    }

    // --- internal_key 0 is a real key: bucket 0, bit 0 ------------------------
    {
        Input in = base;
        in.entries = {Entry(0, 0), Entry(1, 0)};
        in.groups = {0};
        in.unlocked = {{0, 1234u}};
        const auto d = Decide(in);
        CHECK(d.verdict == Verdict::Rebuild);
        CHECK(d.reply.entries.size() == 2);
        CHECK(d.reply.entries[0].key == 0);
        CHECK(d.reply.entries[0].unlocked);
        CHECK(d.reply.entries[0].unlockTime == 1234u);
        CHECK(!d.reply.entries[1].unlocked);
    }

    // --- an unlock with no schema entry is never emitted ----------------------
    {
        Input in = base;
        in.entries = {Entry(256, 0)};
        in.unlocked = {{999, 5u}, {256, 7u}};
        const auto d = Decide(in);
        CHECK(d.reply.entries.size() == 1);
        CHECK(d.reply.entries[0].key == 256);
        CHECK(d.reply.entries[0].unlocked);
    }

    // --- a schema without groups emits none (the client reads its own) -------
    {
        Input in = base;
        in.groups.clear();
        const auto d = Decide(in);
        CHECK(d.verdict == Verdict::Rebuild);
        CHECK(d.reply.groups.empty());
    }

    // --- on-demand schema fetch gate: dedup, timeout, failure, empty ---------
    {
        SchemaFetchGate gate;
        CHECK(!gate.TryBegin(0, 1000));
        CHECK(gate.TryBegin(976730, 1000));
        CHECK(gate.IsInFlight(976730, 1000));
        // Duplicate while still in flight is suppressed.
        CHECK(!gate.TryBegin(976730, 5000));
        CHECK(!gate.TryBegin(976730, 10999));
        // Past the in-flight timeout, a dropped request may be retried.
        CHECK(!gate.IsInFlight(976730, 11000));
        CHECK(gate.TryBegin(976730, 11000));
        // A send failure releases the slot immediately for a retry.
        gate.MarkFailed(976730);
        CHECK(!gate.IsInFlight(976730, 11001));
        CHECK(gate.TryBegin(976730, 11001));
        // Receiving an empty CM answer suppresses further fetches this session.
        gate.MarkEmpty(976730);
        CHECK(gate.IsKnownEmpty(976730));
        CHECK(!gate.IsInFlight(976730, 11002));
        CHECK(!gate.TryBegin(976730, 50000));
        // A later real schema capture clears both in-flight and known-empty.
        gate.MarkResolved(976730);
        CHECK(!gate.IsKnownEmpty(976730));
        CHECK(gate.TryBegin(976730, 50001));
    }

    // --- disk fallback schema keys feed Decide cleanly -----------------------
    {
        std::vector<SchemaEntry> entries;
        std::vector<std::uint32_t> groups;
        FallbackSchemaFromKeys({256, 258, 259}, entries, groups);
        CHECK_EQ(entries.size(), 3u);
        CHECK_EQ(entries[0].key, 256u);
        CHECK_EQ(entries[1].key, 258u);
        CHECK_EQ(entries[2].key, 259u);
        CHECK(groups == std::vector<std::uint32_t>{0});

        Input in;
        in.managed = true;
        in.schemaKnown = !entries.empty();
        in.stateLoaded = true;
        in.entries = entries;
        in.groups = groups;
        in.unlocked = {{258, 1700000000u}};
        const auto d = Decide(in);
        CHECK(d.verdict == Verdict::Rebuild);
        CHECK_EQ(d.reply.entries.size(), 3u);
        CHECK(d.reply.entries[1].unlocked);
        CHECK_EQ(d.reply.groups.size(), 1u);

        // Empty key list produces an empty fallback (Decide still holds/skips).
        std::vector<SchemaEntry> emptyEntries;
        std::vector<std::uint32_t> emptyGroups;
        FallbackSchemaFromKeys({}, emptyEntries, emptyGroups);
        CHECK(emptyEntries.empty());
        CHECK(emptyGroups.empty());
    }
}
