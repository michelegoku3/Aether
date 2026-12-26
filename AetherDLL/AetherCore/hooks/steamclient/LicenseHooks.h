#pragma once

#include "framework.h"
#include "hooks/steamclient/CloudGatePolicy.h"

namespace ac::hooks {

// Registers the license/controller/cloud compatibility hooks on steamclient:
//   * OptedInMask               — redirect controller opt-in queries from 480 to real app id.
//   * RequiresLegacyCDKey       — suppress legacy CD-key prompt for tracked apps.
//   * IsCloudEnabledForApp      — block Steam Cloud for managed-unowned apps, protecting local saves.
//   * GetRemoteStorageSyncState — return Synchronized for blocked apps, avoiding the cloud wait dialog.
//   * GetLastKnownSyncState     — return Synchronized for blocked apps, hiding stale localconfig changeslocally.
//   * CloseAppCloud             — immediately close cloud session for blocked apps, preventing shutdown wait.
// All are optional: a missing pattern is recorded as a miss, not fatal.
void RegisterLicenseHooks(HMODULE steamclient);

// Stops and joins the legacy-CD-key summary debounce thread. Safe to call
// when the hooks were never installed. Called from dllmain::Shutdown.
void ShutdownLicenseHooks();

// Shared cloud-gate helpers used by both steamclient (LicenseHooks) and
// SteamUI (SteamUICloudHooks). ReadCloudGateInputs queries LuaData without
// holding the cloud-gate log mutex; LogCloudGateTransition logs once per
// steady state and again whenever the outcome or ownership class changes.
cloud::CloudGateInputs ReadCloudGateInputs(steam::AppId appId);
void LogCloudGateTransition(steam::AppId appId, cloud::CloudGateStage stage, cloud::CloudGateOutcome outcome,
                            const char* ownershipClass, const char* detail = nullptr, const char* diagTag = nullptr);

} // namespace ac::hooks
