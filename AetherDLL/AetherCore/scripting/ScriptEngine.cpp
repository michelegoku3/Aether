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
#include <fstream>
#include <mutex>
#include <string>

#include "core/AetherCoreState.h"
#include "core/Logger.h"
#include "hooks/wire/ProductInfoRequest.h"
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

// Parses one file inside a BeginFile/EndFile bracket. Caller holds s_luaMutex.
void ParseFileLocked(const fs::path& file) {
    const std::string path = file.string();
    // A re-parse first releases the file's old references.
    luadata::UnloadFile(path);

    bindings::ParseStats stats;
    bindings::SetActiveStats(&stats);
    luadata::BeginFile(path);
    AutoRegisterFromFilename(file);
    // Read via native UTF-16 path so non-ASCII folders work with Windows ACP.
    std::string source;
    bool loaded = false;
    {
        std::ifstream input(file, std::ios::binary);
        if (input) {
            source.assign((std::istreambuf_iterator<char>(input)), std::istreambuf_iterator<char>());
            loaded = true;
        }
    }
    const int luaStatus = loaded ? (luaL_loadbuffer(s_lua, source.data(), source.size(), path.c_str()) == LUA_OK
                                        ? lua_pcall(s_lua, 0, LUA_MULTRET, 0)
                                        : LUA_ERRSYNTAX)
                                 : LUA_ERRFILE;
    if (!loaded || luaStatus != LUA_OK) {
        const char* err = loaded ? lua_tostring(s_lua, -1) : "could not open file";
        AC_LOG_ERROR(kModule, "Error in %s: %s", path.c_str(), err ? err : "unknown");
        diag::Record("lua_parse_error", path);
        if (loaded)
            lua_pop(s_lua, 1);

        // Bindings validate arguments while Lua is executing. A bad
        // setmanifestid (or any later runtime error) can therefore
        // have recorded partial contributions before execution
        // aborts. Roll them back so an invalid file is never counted
        // as a usable configuration or left half-applied in memory.
        luadata::EndFile();
        bindings::SetActiveStats(nullptr);
        luadata::UnloadFile(path);
        return;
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
}

void ScanDirectory(const std::string& utf8Dir) {
    // UTF-8 in, native path at the boundary (DirWatch enumerates the same
    // roots recursively; startup and watcher must agree on encoding).
    const fs::path dir = winfile::ToPath(utf8Dir);
    std::error_code ec;
    if (!fs::is_directory(dir, ec))
        return;
    for (const auto& entry : fs::directory_iterator(dir, ec)) {
        if (entry.is_regular_file() && entry.path().extension() == ".lua") {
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

void ParseFile(const std::string& path) {
    std::lock_guard<std::mutex> lock(s_luaMutex);
    if (!s_lua)
        return;
    ParseFileLocked(winfile::ToPath(path));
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
