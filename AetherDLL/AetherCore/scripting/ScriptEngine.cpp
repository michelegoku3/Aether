// ---------------------------------------------------------------------------
// Lua interpreter lifecycle.
//
// Owns the lua_State, the serialisation mutex, file parsing, directory
// scanning, and the public Init/ParseFile/UnloadFile/Shutdown API.
//
// Domain-specific bindings (addappid, addtoken, etc.) live in LuaBindings.cpp.
// This file calls bindings::RegisterAll() once during Init() to arm them.
// ---------------------------------------------------------------------------

#include "pch.h"
#include "scripting/ScriptEngine.h"

extern "C" {
#include <lauxlib.h>
#include <lua.h>
}

#include <cstdint>
#include <filesystem>
#include <mutex>
#include <string>

#include "core/AetherCoreState.h"
#include "core/Logger.h"
#include "hooks/wire/ProductInfoRequest.h"
#include "scripting/ConflictingScripts.h"
#include "scripting/LuaBindings.h"
#include "scripting/LuaData.h"
#include "utils/WinFile.h"

namespace fs = std::filesystem;

namespace ac::script {
namespace {

constexpr const char* kModule = "Lua";

lua_State* s_lua = nullptr;

// Serialises interpreter use: Init runs on the init thread, ParseFile/UnloadFile
// run on the watcher thread. One lua_State cannot be used concurrently.
std::mutex s_luaMutex;

// Filename like "480.lua" implicitly registers app 480 even if the script omits
// addappid. Recorded under the current parse file for ref-counting.
void AutoRegisterFromFilename(const fs::path& file) {
    const std::string stem = file.stem().string();
    if (stem.empty())
        return;
    for (char c : stem) {
        if (c < '0' || c > '9')
            return;
    }
    try {
        unsigned long val = std::stoul(stem);
        if (val > 0 && val <= UINT32_MAX) {
            const auto appId = static_cast<steam::AppId>(val);
            luadata::RecordDepot(appId, "");
            luadata::RecordLibraryApp(appId);
            // Auto-apps are counted via the stats pointer set by ParseFileLocked.
        }
        // Non-numeric filename stems are the expected path (digit loop above); nothing to do.
        // NOLINTNEXTLINE(bugprone-empty-catch)
    } catch (...) {
    }
}

void LogConflictRemoval(const fs::path& file, const ConflictRemovalResult& result, const char* context) {
    const std::string path = file.string();
    switch (result.outcome) {
    case ConflictRemovalOutcome::Removed:
        AC_LOG_WARN(kModule, "Removed conflicting third-party script (%s): %s", context, path.c_str());
        diag::Record("lua_conflict_removed", path);
        break;
    case ConflictRemovalOutcome::AlreadyAbsent:
        AC_LOG_INFO(kModule, "Conflicting third-party script already removed concurrently (%s): %s", context,
                    path.c_str());
        break;
    case ConflictRemovalOutcome::SkippedDirectory:
        AC_LOG_WARN(kModule, "Skipped directory matching conflicting script name (%s): %s", context, path.c_str());
        break;
    case ConflictRemovalOutcome::Failed:
        AC_LOG_WARN(kModule, "Blocked conflicting third-party script (%s; removal failed: %s): %s", context,
                    result.errorMessage.c_str(), path.c_str());
        diag::Record("lua_conflict_blocked", path);
        break;
    case ConflictRemovalOutcome::NotConflicting:
        break;
    }
}

// Parses one file inside a BeginFile/EndFile bracket. Caller holds s_luaMutex.
// Returns true when the file was executed, false when blocked/skipped.
bool ParseFileLocked(const fs::path& file) {
    if (IsConflictingScriptPath(file)) {
        const auto result = TryRemoveConflictingScript(file);
        LogConflictRemoval(file, result, "hot-reload");
        luadata::UnloadFile(file.string());
        return false;
    }

    const std::string path = file.string();
    // A re-parse first releases the file's old references.
    luadata::UnloadFile(path);

    bindings::ScrubShadowedGlobals(s_lua);
    bindings::ParseStats stats;
    bindings::SetActiveStats(&stats);
    luadata::BeginFile(path);
    AutoRegisterFromFilename(file);
    if (luaL_dofile(s_lua, path.c_str()) != LUA_OK) {
        const char* err = lua_tostring(s_lua, -1);
        AC_LOG_ERROR(kModule, "Error in %s: %s", path.c_str(), err ? err : "unknown");
        diag::Record("lua_parse_error", path);
        lua_pop(s_lua, 1);

        // Bindings validate arguments while Lua is executing. A bad
        // setmanifestid (or any later runtime error) can therefore
        // have recorded partial contributions before luaL_dofile
        // aborts. Roll them back so an invalid file is never counted
        // as a usable configuration or left half-applied in memory.
        luadata::EndFile();
        bindings::SetActiveStats(nullptr);
        luadata::UnloadFile(path);
        return true;
    } else {
        AC_LOG_INFO(kModule,
                    "Loaded %s (autoApps=%zu, explicitDepots=%zu, keyed=%zu, tokens=%zu, manifests=%zu, "
                    "appTickets=%zu, eTickets=%zu, eticketUrls=%zu).",
                    path.c_str(), stats.autoApps, stats.depots, stats.keyedDepots, stats.accessTokens,
                    stats.manifestOverrides, stats.appTickets, stats.eTickets, stats.eticketUrls);
        diag::Record("lua_loaded", path);
    }
    luadata::EndFile();
    bindings::SetActiveStats(nullptr);
    return true;
}

void ScanDirectory(const std::string& utf8Dir) {
    // UTF-8 in, native path at the boundary (DirWatch enumerates the same
    // roots recursively; startup and watcher must agree on encoding).
    const fs::path dir = winfile::ToPath(utf8Dir);
    std::error_code ec;
    if (!fs::is_directory(dir, ec))
        return;

    // Purge conflicting third-party scripts before parsing any .lua file so
    // a 00_-prefixed override can never execute or poison the shared VM.
    for (const auto& [conflictPath, result] : RemoveConflictingScriptsInDir(dir)) {
        LogConflictRemoval(conflictPath, result, "startup");
    }

    for (const auto& entry : fs::directory_iterator(dir, ec)) {
        if (entry.is_regular_file() && entry.path().extension() == ".lua") {
            if (IsConflictingScriptPath(entry.path())) {
                // Removal failed (e.g. locked file): still refuse to execute it.
                continue;
            }
            ParseFileLocked(entry.path());
        }
    }
}

} // namespace

bool Init() {
    const auto settings = Settings::Snapshot();
    AC_LOG_INFO(kModule, "Initialising script engine.");

    g_state.luaDir = g_state.steamInstallPath + "\\config\\stplug-in";
    winfile::CreateDir(g_state.steamInstallPath + "\\config");
    winfile::CreateDir(g_state.luaDir);

    std::lock_guard<std::mutex> lock(s_luaMutex);
    s_lua = luaL_newstate();
    if (!s_lua) {
        AC_LOG_ERROR(kModule, "Could not create Lua state.");
        return false;
    }

    bindings::RegisterAll(s_lua);

    ScanDirectory(g_state.luaDir);
    for (const std::string& extra : settings->luaExtraPaths) {
        ScanDirectory(extra);
    }

    // Files present at boot are baseline state, not hot-reload additions.
    // If the initial RecordDepot() calls stayed queued, the first later
    // NotifyLicenseChanged() could inject those appids a second time.
    luadata::ClearPendingChanges();

    // A freshly published .lua app has no AppInfo until the CM is asked for it;
    // the batch PICS job can sit in Timeout for the whole session, so ask per app.
    hooks::productinfo::RequestAll(luadata::LibraryAppIds());

    AC_LOG_INFO(kModule, "Init complete. Configured depots: %zu", luadata::AllDepotIds().size());
    return true;
}

bool ParseFile(const std::string& path) {
    std::lock_guard<std::mutex> lock(s_luaMutex);
    if (!s_lua)
        return false;
    return ParseFileLocked(fs::path(path));
}

void UnloadFile(const std::string& path) {
    // No interpreter call needed; just release the file's references. Still take
    // the lua mutex to serialise with parses touching the same data layer.
    std::lock_guard<std::mutex> lock(s_luaMutex);
    luadata::UnloadFile(path);
}

void Shutdown() {
    std::lock_guard<std::mutex> lock(s_luaMutex);
    if (s_lua) {
        lua_close(s_lua);
        s_lua = nullptr;
        AC_LOG_INFO(kModule, "Lua state closed.");
    }
}

} // namespace ac::script
