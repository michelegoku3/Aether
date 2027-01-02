#pragma once

// ---------------------------------------------------------------------------
// Protected case-insensitive Lua globals.
//
// Core Aether bindings (addappid, setmanifestid, ...) live in a private table
// backed by _G's metatable rather than directly in _G. Every read and write
// normalises ASCII case, writes targeting a protected binding name are
// ignored and reported, _G's metatable is locked against tampering, and any
// key injected directly via rawset(_G, ...) can be scrubbed between files.
// ---------------------------------------------------------------------------

extern "C" {
#include <lauxlib.h>
#include <lua.h>
}

#include <cstddef>
#include <cstring>
#include <string>
#include <string_view>
#include <vector>

namespace ac::script {

struct ProtectedBinding {
    const char* name;
    lua_CFunction fn;
};

using OverrideBlockedCallback = void (*)(std::string_view key);

namespace detail {

inline char kProtectedTableRegistryKey = 0;

inline std::string LowerAsciiString(std::string_view s) {
    std::string out(s);
    for (char& c : out) {
        if (c >= 'A' && c <= 'Z')
            c = static_cast<char>(c - 'A' + 'a');
    }
    return out;
}

inline int ProtectedGlobalsIndex(lua_State* L) {
    if (lua_type(L, 2) != LUA_TSTRING) {
        lua_pushvalue(L, 2);
        lua_rawget(L, 1);
        return 1;
    }
    std::size_t len = 0;
    const char* rawKey = lua_tolstring(L, 2, &len);
    const std::string lower = LowerAsciiString({rawKey, len});

    // Upvalue 1 is the private protected bindings table.
    lua_pushlstring(L, lower.data(), lower.size());
    lua_rawget(L, lua_upvalueindex(1));
    if (!lua_isnil(L, -1))
        return 1;
    lua_pop(L, 1);

    lua_pushlstring(L, lower.data(), lower.size());
    lua_rawget(L, 1);
    return 1;
}

inline int ProtectedGlobalsNewIndex(lua_State* L) {
    if (lua_type(L, 2) != LUA_TSTRING) {
        lua_pushvalue(L, 2);
        lua_pushvalue(L, 3);
        lua_rawset(L, 1);
        return 0;
    }
    std::size_t len = 0;
    const char* rawKey = lua_tolstring(L, 2, &len);
    const std::string lower = LowerAsciiString({rawKey, len});

    // Reject writes targeting any protected binding name.
    lua_pushlstring(L, lower.data(), lower.size());
    lua_rawget(L, lua_upvalueindex(1));
    const bool isProtected = !lua_isnil(L, -1);
    lua_pop(L, 1);
    if (isProtected) {
        if (const void* ud = lua_touserdata(L, lua_upvalueindex(2))) {
            OverrideBlockedCallback cb = nullptr;
            std::memcpy(&cb, ud, sizeof(cb));
            if (cb)
                cb(lower);
        }
        return 0;
    }

    lua_pushlstring(L, lower.data(), lower.size());
    lua_pushvalue(L, 3);
    lua_rawset(L, 1);
    return 0;
}

} // namespace detail

// Installs the protected bindings table and locks _G's metatable.
inline void InstallProtectedCaseInsensitiveGlobals(lua_State* L, const ProtectedBinding* bindings, std::size_t count,
                                                   OverrideBlockedCallback onBlocked = nullptr) {
    lua_rawgeti(L, LUA_REGISTRYINDEX, LUA_RIDX_GLOBALS); // [G]

    // Create the private bindings table and remove any direct keys from _G so
    // exact-lowercase writes also pass through __newindex.
    lua_createtable(L, 0, static_cast<int>(count)); // [G, protected]
    for (std::size_t i = 0; i < count; ++i) {
        const std::string lower = detail::LowerAsciiString(bindings[i].name);
        lua_pushlstring(L, lower.data(), lower.size());
        lua_pushcfunction(L, bindings[i].fn);
        lua_rawset(L, -3);

        lua_pushlstring(L, lower.data(), lower.size());
        lua_pushnil(L);
        lua_rawset(L, -4);
    }

    // Save the protected table in the registry for ScrubShadowedProtectedGlobals.
    lua_pushlightuserdata(L, &detail::kProtectedTableRegistryKey);
    lua_pushvalue(L, -2);
    lua_rawset(L, LUA_REGISTRYINDEX);

    // Build _G's metatable: __index, __newindex, and locked __metatable.
    lua_newtable(L); // [G, protected, mt]

    lua_pushvalue(L, -2); // upvalue 1: protected
    lua_pushcclosure(L, detail::ProtectedGlobalsIndex, 1);
    lua_setfield(L, -2, "__index");

    lua_pushvalue(L, -2); // upvalue 1: protected
    void* cbSlot = lua_newuserdatauv(L, sizeof(OverrideBlockedCallback), 0);
    std::memcpy(cbSlot, &onBlocked, sizeof(onBlocked));
    lua_pushcclosure(L, detail::ProtectedGlobalsNewIndex, 2);
    lua_setfield(L, -2, "__newindex");

    lua_pushliteral(L, "protected");
    lua_setfield(L, -2, "__metatable");

    lua_setmetatable(L, -3); // [G, protected]
    lua_pop(L, 2);           // []
}

// Removes any keys inserted directly into _G (e.g. via rawset) whose ASCII
// lowercase matches a protected binding name. Call before parsing each script
// so one script cannot shadow core bindings for subsequent scripts.
inline std::size_t ScrubShadowedProtectedGlobals(lua_State* L, OverrideBlockedCallback onShadowed = nullptr) {
    lua_pushlightuserdata(L, &detail::kProtectedTableRegistryKey);
    lua_rawget(L, LUA_REGISTRYINDEX); // [protected]
    if (!lua_istable(L, -1)) {
        lua_pop(L, 1);
        return 0;
    }

    lua_rawgeti(L, LUA_REGISTRYINDEX, LUA_RIDX_GLOBALS); // [protected, G]
    std::vector<std::string> shadowed;

    lua_pushnil(L);
    while (lua_next(L, -2) != 0) {
        // Stack: [protected, G, key, value]
        if (lua_type(L, -2) == LUA_TSTRING) {
            std::size_t len = 0;
            const char* rawKey = lua_tolstring(L, -2, &len);
            const std::string lower = detail::LowerAsciiString({rawKey, len});
            lua_pushlstring(L, lower.data(), lower.size());
            lua_rawget(L, -5); // lookup in protected
            const bool collides = !lua_isnil(L, -1);
            lua_pop(L, 1);
            if (collides) {
                shadowed.emplace_back(rawKey, len);
            }
        }
        lua_pop(L, 1); // pop value, keep key
    }

    for (const std::string& key : shadowed) {
        lua_pushlstring(L, key.data(), key.size());
        lua_pushnil(L);
        lua_rawset(L, -3);
        if (onShadowed)
            onShadowed(key);
    }

    lua_pop(L, 2); // pop G and protected
    return shadowed.size();
}

} // namespace ac::script
