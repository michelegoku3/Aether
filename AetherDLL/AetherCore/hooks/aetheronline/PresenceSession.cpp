#include "pch.h"
#include "hooks/aetheronline/PresenceSession.h"

#include <atomic>
#include <mutex>

#include "core/Logger.h"
#include "core/PayloadConfig.h"

namespace ac::presence {
namespace {

constexpr const char* kModule = "Presence";

// One atomic word per field keeps the hot path to a bare load, while Publish()
// stores the fields as a group in a fixed order; the snapshot is the
// authoritative source for readers that need a consistent view of more than
// one field.
std::atomic<steam::AppId> s_realAppId{0};
std::atomic<steam::AppId> s_spoofedRealAppId{0};
std::atomic<steam::AppId> s_showOnlineAppId{0};
std::atomic<steam::AppId> s_spawnedAppId{0};
std::atomic<steam::AppId> s_payloadAppId{0};
std::atomic<std::uint32_t> s_payloadFeatures{0};
std::atomic<bool> s_spacewarSpoofExpected{false};

std::mutex s_mutex;
std::shared_ptr<const SessionSnapshot> s_snapshot = std::make_shared<const SessionSnapshot>();

void PublishLocked(SessionSnapshot next) {
    if (next.spoofedRealAppId == 0 && next.realAppId != 0)
        next.spoofedRealAppId = next.realAppId;
    if (next.realAppId != 0 && next.payloadFeatures == 0)
        next.payloadFeatures = payloadcfg::kFeatureEos;
    if (next.payloadFeatures != 0 && next.payloadAppId == 0)
        next.payloadAppId = next.realAppId != 0 ? next.realAppId : next.spawnedAppId;
    s_realAppId.store(next.realAppId, std::memory_order_release);
    s_spoofedRealAppId.store(next.spoofedRealAppId, std::memory_order_release);
    s_showOnlineAppId.store(next.showOnlineAppId, std::memory_order_release);
    s_spawnedAppId.store(next.spawnedAppId, std::memory_order_release);
    s_payloadAppId.store(next.payloadAppId, std::memory_order_release);
    s_payloadFeatures.store(next.payloadFeatures, std::memory_order_release);
    s_spacewarSpoofExpected.store(next.spacewarSpoofExpected, std::memory_order_release);
    s_snapshot = std::make_shared<const SessionSnapshot>(next);
}

} // namespace

void Publish(SessionSnapshot next) {
    std::lock_guard<std::mutex> lock(s_mutex);
    const auto prev = s_snapshot;
    PublishLocked(next);
    AC_LOG_INFO(kModule,
                "Session published: mode=%s real=%u spoofed_real=%u showonline=%u spawned=%u spoof_expected=%d "
                "(was: mode=%s real=%u spoofed_real=%u showonline=%u spawned=%u).",
                next.ModeText(), next.realAppId, s_snapshot->spoofedRealAppId, next.showOnlineAppId, next.spawnedAppId,
                next.spacewarSpoofExpected ? 1 : 0, prev->ModeText(), prev->realAppId, prev->spoofedRealAppId,
                prev->showOnlineAppId, prev->spawnedAppId);
}

void ClearShowOnline() {
    std::lock_guard<std::mutex> lock(s_mutex);
    if (s_snapshot->showOnlineAppId == 0)
        return;
    SessionSnapshot next = *s_snapshot;
    next.showOnlineAppId = 0;
    PublishLocked(next);
    AC_LOG_INFO(kModule,
                "ShowOnline cleared: a foreign Spacewar spoof owns the session "
                "(real=%u unchanged).",
                next.realAppId);
}

void EndSession() {
    std::lock_guard<std::mutex> lock(s_mutex);
    if (s_snapshot->realAppId == 0 && s_snapshot->spoofedRealAppId == 0 && s_snapshot->showOnlineAppId == 0 &&
        s_snapshot->spawnedAppId == 0 && s_snapshot->payloadFeatures == 0 && !s_snapshot->spacewarSpoofExpected) {
        return; // nothing was active; GamesPlayed empties arrive periodically
    }
    const steam::AppId prevSpawned = s_snapshot->spawnedAppId;
    SessionSnapshot next; // all zero/empty
    PublishLocked(next);
    AC_LOG_INFO(kModule, "Session ended: no running games reported; presence state reset (was spawned=%u).",
                prevSpawned);
}

std::shared_ptr<const SessionSnapshot> Current() {
    std::lock_guard<std::mutex> lock(s_mutex);
    return s_snapshot;
}

steam::AppId RealAppId() { return s_realAppId.load(std::memory_order_acquire); }
steam::AppId SpoofedRealAppId() { return s_spoofedRealAppId.load(std::memory_order_acquire); }
steam::AppId ShowOnlineAppId() { return s_showOnlineAppId.load(std::memory_order_acquire); }
steam::AppId SpawnedAppId() { return s_spawnedAppId.load(std::memory_order_acquire); }
steam::AppId PayloadAppId() { return s_payloadAppId.load(std::memory_order_acquire); }
std::uint32_t PayloadFeatures() { return s_payloadFeatures.load(std::memory_order_acquire); }
bool SpacewarSpoofExpected() { return s_spacewarSpoofExpected.load(std::memory_order_acquire); }

} // namespace ac::presence
