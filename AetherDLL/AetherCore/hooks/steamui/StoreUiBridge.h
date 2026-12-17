#pragma once

namespace ac::steamui::store {

// Starts the background CDP bridge worker (`steamui_store`) that injects the
// Steam Store "Add" button and handles click events via AetherDesk sidecar.
void StartBridge();

} // namespace ac::steamui::store
