#include "cases.h"
#include "scripting/LuaGlobalsGuard.h"

extern "C" {
#include <lauxlib.h>
#include <lua.h>
#include <lualib.h>
}

#include <string>
#include <vector>

namespace {

int s_setManifestCalls = 0;
std::vector<std::string> s_blockedKeys;

int DummySetManifestId(lua_State*) {
    ++s_setManifestCalls;
    return 0;
}

int DummyAddAppId(lua_State*) { return 0; }

void OnBlocked(std::string_view key) { s_blockedKeys.emplace_back(key); }

struct LuaStateGuard {
    lua_State* L = nullptr;
    explicit LuaStateGuard(lua_State* state) : L(state) {}
    ~LuaStateGuard() {
        if (L)
            lua_close(L);
    }
};

} // namespace

void LuaBindingsProtectionTest() {
    s_setManifestCalls = 0;
    s_blockedKeys.clear();

    LuaStateGuard guard(luaL_newstate());
    lua_State* L = guard.L;
    CHECK(L != nullptr);
    luaL_requiref(L, "_G", luaopen_base, 1);
    lua_pop(L, 1);

    constexpr ac::script::ProtectedBinding kBindings[] = {
        {"addappid", DummyAddAppId},
        {"setmanifestid", DummySetManifestId},
    };
    ac::script::InstallProtectedCaseInsensitiveGlobals(L, kBindings, std::size(kBindings), OnBlocked);

    // Case-insensitive calls invoke the real C binding.
    CHECK(luaL_dostring(L, "setManifestid(3259781, '4382455441785374673')\n"
                           "SETMANIFESTID(3259781, '4382455441785374673')\n"
                           "setmanifestid(3259781, '4382455441785374673')\n") == LUA_OK);
    CHECK_EQ(s_setManifestCalls, 3);
    CHECK(s_blockedKeys.empty());

    // Overwriting with mixed case or exact lowercase is blocked.
    CHECK(luaL_dostring(L, "setManifestid = function() end\n"
                           "setmanifestid = function() end\n"
                           "_G['SETMANIFESTID'] = 123\n"
                           "setManifestid(3259781, '4382455441785374673')\n") == LUA_OK);
    CHECK_EQ(s_setManifestCalls, 4);
    CHECK_EQ(s_blockedKeys.size(), static_cast<std::size_t>(3));
    CHECK_EQ(s_blockedKeys[0], std::string("setmanifestid"));

    // Scripts cannot strip or replace _G's metatable.
    CHECK(luaL_dostring(L, "setmetatable(_G, nil)") != LUA_OK);
    lua_pop(L, 1);

    // Normal script globals remain writable and case-insensitive.
    CHECK(luaL_dostring(L, "myVar = 42\nassert(MYVAR == 42)\n") == LUA_OK);

    // Even a rawset(_G, ...) shadow is scrubbed before the next script runs.
    CHECK(luaL_dostring(L, "rawset(_G, 'setManifestid', function() end)\n"
                           "rawset(_G, 'setmanifestid', function() end)\n") == LUA_OK);
    const std::size_t scrubbed = ac::script::ScrubShadowedProtectedGlobals(
        L, [](std::string_view key) { s_blockedKeys.emplace_back(std::string("scrub:") + std::string(key)); });
    CHECK_EQ(scrubbed, static_cast<std::size_t>(2));
    CHECK(luaL_dostring(L, "setManifestid(3259781, '4382455441785374673')\n") == LUA_OK);
    CHECK_EQ(s_setManifestCalls, 5);
}
