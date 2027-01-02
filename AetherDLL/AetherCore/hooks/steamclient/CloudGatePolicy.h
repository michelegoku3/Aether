#pragma once

#include "core/SteamTypes.h"

#include <cstddef>
#include <cstdint>
#include <cstring>
#include <unordered_map>

// ---------------------------------------------------------------------------
// Cloud-gate policy and transition tracker: pure logic with no logger, no
// LuaData, no shared state, and no Windows calls, so the unit suite exercises
// the exact rules used by both steamclient and SteamUI hooks.
// ---------------------------------------------------------------------------
namespace ac::hooks::cloud {

// Valve's ERemoteStorageSyncState enum (matched against steamclient's string
// table). Synchronized (2) tells Steam "up to date, no wait, not out of date".
enum class ERemoteSyncState : std::int32_t {
    Disabled = 0,
    Unknown = 1,
    Synchronized = 2,
    InProgress = 3,
    ChangesInCloud = 4,
    ChangesLocally = 5,
    ChangesInCloudAndLocally = 6,
    ConflictingChanges = 7,
    NotInitialized = 8,
};

constexpr const char* RemoteSyncStateName(std::int32_t state) noexcept {
    switch (static_cast<ERemoteSyncState>(state)) {
    case ERemoteSyncState::Disabled:
        return "disabled";
    case ERemoteSyncState::Unknown:
        return "unknown";
    case ERemoteSyncState::Synchronized:
        return "synchronized";
    case ERemoteSyncState::InProgress:
        return "inprogress";
    case ERemoteSyncState::ChangesInCloud:
        return "changesincloud";
    case ERemoteSyncState::ChangesLocally:
        return "changeslocally";
    case ERemoteSyncState::ChangesInCloudAndLocally:
        return "changesincloudandlocally";
    case ERemoteSyncState::ConflictingChanges:
        return "conflictingchanges";
    case ERemoteSyncState::NotInitialized:
        return "notinitialized";
    }
    return "invalid";
}

enum class CloudGateStage : std::uint8_t {
    IsCloudEnabled = 0,
    GetSyncState = 1,
    GetLastKnownSyncState = 2,
    CloseAppCloud = 3,
    UiBulkIsCloudEnabled = 4,
    UiBulkGetLastKnownSyncState = 5,
};

constexpr const char* CloudGateStageName(CloudGateStage stage) noexcept {
    switch (stage) {
    case CloudGateStage::IsCloudEnabled:
        return "is_cloud_enabled";
    case CloudGateStage::GetSyncState:
        return "get_sync_state";
    case CloudGateStage::GetLastKnownSyncState:
        return "get_last_known_sync_state";
    case CloudGateStage::CloseAppCloud:
        return "close_app_cloud";
    case CloudGateStage::UiBulkIsCloudEnabled:
        return "ui_bulk_is_cloud_enabled";
    case CloudGateStage::UiBulkGetLastKnownSyncState:
        return "ui_bulk_get_last_known_sync_state";
    }
    return "unknown";
}

enum class CloudEnabledAction : std::uint8_t {
    Passthrough = 0,
    Allow = 1,
    Block = 2,
};

enum class CloudSyncAction : std::uint8_t {
    Passthrough = 0,
    ForceSynchronized = 1,
};

enum class CloudCloseAction : std::uint8_t {
    Passthrough = 0,
    ImmediateSuccess = 1,
};

enum class CloudGateOutcome : std::uint8_t {
    Passthrough = 0,
    Allow = 1,
    Block = 2,
};

constexpr const char* CloudGateOutcomeName(CloudGateOutcome outcome) noexcept {
    switch (outcome) {
    case CloudGateOutcome::Passthrough:
        return "passthrough";
    case CloudGateOutcome::Allow:
        return "ALLOW";
    case CloudGateOutcome::Block:
        return "BLOCKED";
    }
    return "unknown";
}

struct CloudGateInputs {
    bool tracked = false;
    bool managed = false;
    bool owned = false;
    bool familyShared = false;

    constexpr bool IsInteresting() const noexcept { return tracked || managed || owned || familyShared; }
};

struct CloudGateDecision {
    const char* ownershipClass = "untracked";
    bool blocked = false;
    CloudEnabledAction cloudEnabled = CloudEnabledAction::Passthrough;
    CloudEnabledAction uiBulkCloudEnabled = CloudEnabledAction::Passthrough;
    CloudSyncAction syncState = CloudSyncAction::Passthrough;
    CloudCloseAction closeCloud = CloudCloseAction::Passthrough;
};

constexpr const char* ClassifyOwnership(const CloudGateInputs& in) noexcept {
    if (in.familyShared)
        return "family-shared";
    if (in.owned)
        return "steam-provided";
    if (in.managed)
        return "managed-unowned";
    if (in.tracked)
        return "lua-tracked";
    return "untracked";
}

// Evaluates the cloud-gate decision for one app across all hook stages.
// The decision keys strictly on the real license (never on Aether's cosmetic
// family banner): only managed-unowned apps are blocked, while genuinely owned
// and real family-shared apps retain Steam's own cloud behavior.
constexpr CloudGateDecision EvaluateCloudGate(const CloudGateInputs& in) noexcept {
    CloudGateDecision d{};
    d.ownershipClass = ClassifyOwnership(in);
    d.blocked = in.managed && !in.owned && !in.familyShared;

    if (in.tracked && in.familyShared) {
        d.cloudEnabled = CloudEnabledAction::Allow;
    } else if (d.blocked) {
        d.cloudEnabled = CloudEnabledAction::Block;
    } else {
        d.cloudEnabled = CloudEnabledAction::Passthrough;
    }

    // SteamUI's bulk cloud query passes real family-shared apps through so the
    // user's Steam Properties toggle is respected, while blocking managed-unowned.
    d.uiBulkCloudEnabled = d.blocked ? CloudEnabledAction::Block : CloudEnabledAction::Passthrough;
    d.syncState = d.blocked ? CloudSyncAction::ForceSynchronized : CloudSyncAction::Passthrough;
    d.closeCloud = d.blocked ? CloudCloseAction::ImmediateSuccess : CloudCloseAction::Passthrough;
    return d;
}

struct CloudGateLogTransition {
    bool shouldLog = false;
    bool isTransition = false;
    CloudGateOutcome previousOutcome = CloudGateOutcome::Passthrough;
    const char* previousClass = "untracked";
    bool capacityReached = false;
};

// Bounded per-(app, stage) log deduplicator that stays silent in steady state
// and emits a transition whenever the outcome or ownership class changes (for
// example when startup ownership resolves or a .lua is hot-added/removed).
// Not thread-safe: callers synchronize with g_state.cloudGate.logMutex.
class CloudGateLogTracker {
  public:
    static constexpr std::size_t kMaxTrackedEntries = 4096;

    CloudGateLogTransition Record(steam::AppId app, CloudGateStage stage, CloudGateOutcome outcome,
                                  const char* ownershipClass, std::size_t maxEntries = kMaxTrackedEntries) {
        const char* cls = ownershipClass ? ownershipClass : "unknown";
        const std::uint64_t key = MakeKey(app, stage);
        const auto it = entries_.find(key);
        if (it != entries_.end()) {
            const bool sameOutcome = it->second.outcome == outcome;
            const bool sameClass = std::strcmp(it->second.ownershipClass, cls) == 0;
            if (sameOutcome && sameClass)
                return {};
            CloudGateLogTransition tr{};
            tr.shouldLog = true;
            tr.isTransition = true;
            tr.previousOutcome = it->second.outcome;
            tr.previousClass = it->second.ownershipClass;
            it->second.outcome = outcome;
            it->second.ownershipClass = cls;
            return tr;
        }
        if (entries_.size() >= maxEntries) {
            CloudGateLogTransition tr{};
            tr.capacityReached = true;
            return tr;
        }
        entries_.emplace(key, Entry{outcome, cls});
        CloudGateLogTransition tr{};
        tr.shouldLog = true;
        return tr;
    }

    std::size_t Size() const noexcept { return entries_.size(); }
    void Clear() { entries_.clear(); }

  private:
    struct Entry {
        CloudGateOutcome outcome = CloudGateOutcome::Passthrough;
        const char* ownershipClass = "untracked";
    };

    static constexpr std::uint64_t MakeKey(steam::AppId app, CloudGateStage stage) noexcept {
        return (static_cast<std::uint64_t>(app) << 8) | static_cast<std::uint64_t>(stage);
    }

    std::unordered_map<std::uint64_t, Entry> entries_;
};

} // namespace ac::hooks::cloud
