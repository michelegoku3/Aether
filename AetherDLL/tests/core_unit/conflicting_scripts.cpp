#include "cases.h"
#include "scripting/ConflictingScripts.h"

#include <filesystem>
#include <fstream>
#include <string>

namespace script = ac::script;

namespace {

void WriteFile(const fs::path& path, const std::string& content) {
    fs::create_directories(path.parent_path());
    std::ofstream out(path, std::ios::binary);
    out << content;
}

} // namespace

void ConflictingScriptsTest() {
    // Exact and mixed-case filename matching.
    CHECK(script::IsConflictingScriptFilename("00_LetUpdate_override.lua"));
    CHECK(script::IsConflictingScriptFilename("00_letupdate_override.lua"));
    CHECK(script::IsConflictingScriptFilename("00_LETUPDATE_OVERRIDE.LUA"));
    CHECK(!script::IsConflictingScriptFilename("3259780.lua"));
    CHECK(!script::IsConflictingScriptFilename("00_LetUpdate_override.lua.bak"));
    CHECK(!script::IsConflictingScriptFilename(""));

    // Path extraction checks only the filename component.
    CHECK(script::IsConflictingScriptPath(fs::path("G:/Steam/config/stplug-in/00_LetUpdate_override.lua")));
    CHECK(!script::IsConflictingScriptPath(fs::path("G:/Steam/config/stplug-in/3259780.lua")));

    Fixture fx;
    const fs::path pluginDir = fx.dir / "config" / "stplug-in";
    const fs::path normalLua = pluginDir / "3259780.lua";
    const fs::path conflictLua = pluginDir / "00_LetUpdate_override.lua";
    WriteFile(normalLua, "addappid(3259780)\nsetManifestid(3259781, \"4382455441785374673\", 0)\n");
    WriteFile(conflictLua, "setManifestid = function() end\n");

    // Non-conflicting scripts are untouched.
    const auto untouched = script::TryRemoveConflictingScript(normalLua);
    CHECK(untouched.outcome == script::ConflictRemovalOutcome::NotConflicting);
    CHECK(fs::exists(normalLua));

    // Directory scan removes only conflicting scripts and preserves valid ones.
    const auto results = script::RemoveConflictingScriptsInDir(pluginDir);
    CHECK_EQ(results.size(), static_cast<std::size_t>(1));
    CHECK(results[0].second.outcome == script::ConflictRemovalOutcome::Removed);
    CHECK(!fs::exists(conflictLua));
    CHECK(fs::exists(normalLua));

    // Concurrent removal race: an already-absent file reports AlreadyAbsent, not Failed.
    const auto absent = script::TryRemoveConflictingScript(conflictLua);
    CHECK(absent.outcome == script::ConflictRemovalOutcome::AlreadyAbsent);

    // Read-only conflicting file is still removed after clearing the attribute.
    WriteFile(conflictLua, "-- readonly\n");
    std::error_code ec;
    fs::permissions(conflictLua, fs::perms::owner_write | fs::perms::group_write | fs::perms::others_write,
                    fs::perm_options::remove, ec);
    const auto readOnlyRemoved = script::TryRemoveConflictingScript(conflictLua);
    CHECK(readOnlyRemoved.outcome == script::ConflictRemovalOutcome::Removed);
    CHECK(!fs::exists(conflictLua));

    // A directory with the same name is never deleted.
    const fs::path conflictDir = pluginDir / "00_LetUpdate_override.lua";
    fs::create_directories(conflictDir);
    const auto skippedDir = script::TryRemoveConflictingScript(conflictDir);
    CHECK(skippedDir.outcome == script::ConflictRemovalOutcome::SkippedDirectory);
    CHECK(fs::is_directory(conflictDir));
}
