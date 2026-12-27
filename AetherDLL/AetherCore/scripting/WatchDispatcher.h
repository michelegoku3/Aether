#pragma once

#include "framework.h"

#include <filesystem>
#include <memory>
#include <string>
#include <unordered_map>
#include <vector>

#include "core/Settings.h"

// Domain event dispatcher for DirWatch. Keeps the Win32 ReadDirectoryChangesW
// transport free of dependencies on Steam, UI, Lua, and backup subsystems.
namespace ac::dirwatch::dispatch {

bool IsLuaPath(const std::filesystem::path& path);
bool IsAppManifestPath(const std::filesystem::path& path);
bool IsWorkshopManifestPath(const std::filesystem::path& path);

void PrefetchWorkshopAcf(const std::string& path);
void ApplyChanges(const std::unordered_map<std::string, DWORD>& acc, const std::vector<std::string>& order);
void OnSettingsReloaded(const std::shared_ptr<const Settings>& previousSettings,
                        const std::shared_ptr<const Settings>& currentSettings);

} // namespace ac::dirwatch::dispatch
