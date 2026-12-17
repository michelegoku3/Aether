#pragma once

namespace ac::steamui::store {

// Starts the background CDP bridge worker (`steamui_store`) that injects the
// Steam Store "Add" button and handles click events via AetherDesk sidecar.
void StartBridge();

// Reconciles cached Added states against LuaData and pushes updated Add/Added
// snapshots to every open Steam Store page session.
void OnLibraryChanged();

// Applies live `[steam_store] add_button` setting changes from DirWatch.
void OnSettingChanged(bool enabled);

} // namespace ac::steamui::store
