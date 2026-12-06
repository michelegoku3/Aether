#pragma once

// ---------------------------------------------------------------------------
// Persistent store and ACF-driven lifecycle for retired depot decryption keys.
//
// When a .lua is removed (or drops a DLC depot) on a genuinely owned game,
// Steam reconfigures the app to uninstall those depots and needs each removed
// depot's decryption key to read its local manifest. Retaining those keys
// across restarts in `<AetherData>\state\retired_depot_keys.json` lets Steam
// finish Reconfiguring cleanly instead of looping on "CONTENT STILL ENCRYPTED".
//
// Shared contract: `docs/shared_contracts.md`.
// ---------------------------------------------------------------------------
namespace ac::retiredkeys {

// Loads `<AetherData>\state\retired_depot_keys.json`, seeds LuaData's
// retiredDepotKeys (skipping active depots), and prunes entries no longer
// referenced by any installed `appmanifest_*.acf`.
void LoadAndPruneAtStartup();

// Merges LuaData's current in-memory retiredDepotKeys into
// `<AetherData>\state\retired_depot_keys.json` under the sibling `.lock`.
// No-op when memory holds no retired keys.
void PersistFromMemory();

// Prunes retired keys whose depot id is no longer present in InstalledDepots
// or MountedDepots of any installed `appmanifest_*.acf`, and updates the
// persisted file if any keys were dropped. Aborts without pruning if any ACF
// cannot be read (e.g. Steam is mid-write).
void PruneAgainstInstalledAcfs();

} // namespace ac::retiredkeys
