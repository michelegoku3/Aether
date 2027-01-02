# ============================================================================
# AetherDLL - Professional Multi-Project Build Configuration
#
# Structure (clean professional layout):
#   - AetherCore/         : Main core DLL (AetherCore.dll)
#   - AetherPayload/      : Online/EOS payload DLL (AetherPayload.dll)
#   - AetherXInput/       : Steam proxy injector (xinput1_4.dll)
#
# Dependencies fetched via FetchContent (no manual vendoring required).
# Professional separation: each project is a self-contained subproject.
#
# Only Release builds are allowed.
#
# Build instructions:
#   cmake --preset x64-Release
#   cmake --build --preset x64-Release
# ============================================================================

cmake_minimum_required(VERSION 3.20)

# Policy for older FetchContent dependencies
set(CMAKE_POLICY_VERSION_MINIMUM 3.5 CACHE STRING "Floor for old dependency CMakeLists")

if(POLICY CMP0091)
    cmake_policy(SET CMP0091 NEW)
endif()
if(POLICY CMP0135)
    cmake_policy(SET CMP0135 NEW)
endif()

# Link the static MSVC runtime (/MT) across every DLL and third-party static
# library so AetherDLL loads on clean Windows installs without VC++ Redist.
set(CMAKE_MSVC_RUNTIME_LIBRARY "MultiThreaded")

# ============================================================================
# VERSION — SINGLE SOURCE OF TRUTH
# This version is embedded INSIDE every built DLL as a Windows version resource
# (VS_VERSION_INFO). AetherDesk reads the installed version directly from the
# .dll files in the Steam folder: NO sidecar .txt/.json version files involved.
# Bump this at each release (keep it aligned with the "dll-x.y.z" git tag).
# ============================================================================
project(AetherDLL LANGUAGES C CXX RC VERSION 1.1.1)

if(NOT WIN32)
    message(FATAL_ERROR "AetherDLL targets Windows only.")
endif()
if(NOT CMAKE_SIZEOF_VOID_P EQUAL 8)
    message(FATAL_ERROR "AetherDLL is x64-only. Select the x64 architecture/preset.")
endif()

include(cmake/CheckSources.cmake)
include(cmake/Quality.cmake)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

# ============================================================================
# Shared version resource generator
# Produces a per-target .rc from common/version.rc.in using PROJECT_VERSION above.
# ============================================================================
set(AETHER_PRODUCT_VERSION "${PROJECT_VERSION}")
# FILEVERSION needs the 4-part comma form: "x.y.z" -> "x,y,z,0"
string(REPLACE "." "," AETHER_FILEVERSION_COMMA "${PROJECT_VERSION}.0")

# attach_version_resource(<target> <internal-name> <original-filename> <description>)
function(attach_version_resource TARGET_NAME INTERNAL_NAME ORIGINAL_FILENAME DESCRIPTION)
    set(AETHER_RC_INTERNAL_NAME "${INTERNAL_NAME}")
    set(AETHER_RC_ORIGINAL_FILENAME "${ORIGINAL_FILENAME}")
    set(AETHER_RC_FILEDESCRIPTION "${DESCRIPTION}")
    set(_aether_version_rc "${CMAKE_CURRENT_BINARY_DIR}/${TARGET_NAME}_version.rc")
    configure_file("${CMAKE_SOURCE_DIR}/common/version.rc.in" "${_aether_version_rc}" @ONLY)
    target_sources(${TARGET_NAME} PRIVATE "${_aether_version_rc}")
    message(STATUS "[AetherDLL] ${TARGET_NAME}: version resource ${_aether_version_rc} (version ${AETHER_PRODUCT_VERSION})")

    # Hard gate (same script the CI release job runs): if the linked DLL lacks the
    # version resource, FAIL THE BUILD here instead of shipping a "mute" binary that
    # AetherDesk could never version-check. Never silently skip.
    add_custom_command(TARGET ${TARGET_NAME} POST_BUILD
        COMMAND powershell -NoProfile -ExecutionPolicy Bypass -File
                "${CMAKE_SOURCE_DIR}/../Tools/verify_version.ps1"
                -TargetFile "$<TARGET_FILE:${TARGET_NAME}>"
                -ExpectedVersion "${AETHER_PRODUCT_VERSION}"
        COMMAND powershell -NoProfile -ExecutionPolicy Bypass -File
                "${CMAKE_SOURCE_DIR}/../Tools/verify_static_crt.ps1"
                -TargetFile "$<TARGET_FILE:${TARGET_NAME}>"
        VERBATIM)
endfunction()

# Default build type
# Force Release only (no Debug builds allowed)
if(NOT CMAKE_BUILD_TYPE)
    set(CMAKE_BUILD_TYPE Release CACHE STRING "" FORCE)
endif()
set(CMAKE_CONFIGURATION_TYPES "Release" CACHE STRING "" FORCE)

# Prevent accidental Debug configuration
if(CMAKE_BUILD_TYPE STREQUAL "Debug")
    message(FATAL_ERROR "Only Release builds are allowed for AetherDLL. Use the x64-Release preset.")
endif()

# ============================================================================
# Optional compiler cache (ccache / sccache) — speeds up even full rebuilds
# ----------------------------------------------------------------------------
# A compiler launcher caches every object keyed by (preprocessed source +
# flags), so even "Rebuild All" recompiles abseil/protobuf/lua from cache in
# a fraction of the time (this is the standard CI/dev trick for C++).
#   AUTO (default) : auto-detect sccache/ccache in PATH; no-op if not found
#   OFF            : disable
#   <path>         : force a specific binary, e.g. C:/Tools/ccache.exe
# MSVC + PCH note: with ccache set  CCACHE_SLOPPINESS=pch_defines,time_macros
# ============================================================================
set(AETHER_COMPILER_CACHE "AUTO" CACHE STRING "Compiler cache launcher: AUTO | OFF | <path to ccache/sccache>")
if(NOT AETHER_COMPILER_CACHE STREQUAL "OFF")
    if(AETHER_COMPILER_CACHE STREQUAL "AUTO")
        find_program(AETHER_CCL_EXE NAMES sccache ccache)
    else()
        set(AETHER_CCL_EXE "${AETHER_COMPILER_CACHE}")
    endif()
    if(AETHER_CCL_EXE)
        set(CMAKE_C_COMPILER_LAUNCHER "${AETHER_CCL_EXE}")
        set(CMAKE_CXX_COMPILER_LAUNCHER "${AETHER_CCL_EXE}")
        message(STATUS "[AetherDLL] Compiler cache enabled: ${AETHER_CCL_EXE}")
    endif()
endif()

# ============================================================================
# Shared Dependencies (fetched once, used by all subprojects)
# ============================================================================

# Skip third-party test-support targets (abseil test utils etc.)
set(BUILD_TESTING OFF CACHE BOOL "" FORCE)

include(FetchContent)

# toml++
FetchContent_Declare(tomlplusplus
    GIT_REPOSITORY https://github.com/marzer/tomlplusplus.git
    GIT_TAG v3.4.0)
FetchContent_MakeAvailable(tomlplusplus)

# MinHook
FetchContent_Declare(minhook
    GIT_REPOSITORY https://github.com/TsudaKageyu/minhook.git
    GIT_TAG v1.3.4)
FetchContent_MakeAvailable(minhook)

# Lua 5.5
FetchContent_Declare(lua
    URL https://www.lua.org/ftp/lua-5.5.0.tar.gz)
FetchContent_MakeAvailable(lua)
file(GLOB LUA_SOURCES "${lua_SOURCE_DIR}/src/*.c")
list(REMOVE_ITEM LUA_SOURCES
    "${lua_SOURCE_DIR}/src/lua.c"
    "${lua_SOURCE_DIR}/src/luac.c")
add_library(lua_static STATIC ${LUA_SOURCES})
target_include_directories(lua_static PUBLIC "${lua_SOURCE_DIR}/src")

# ----------------------------------------------------------------------------
# PROTO CODEGEN STRATEGY
# steam_messages.pb.{h,cc} are PRE-GENERATED with protoc 25.3 and checked
# into proto/generated/. Building protoc+libprotoc costs ~120 compile steps
# per full rebuild for code that only changes when the .proto changes, so by
# default we skip them entirely.
#   AETHER_PROTO_PREGEN=ON  (default) use checked-in pb files, no protoc build
#   AETHER_PROTO_PREGEN=OFF           build protoc and regenerate at build time
# After editing proto/steam_messages.proto, refresh the checked-in files with
# Tools/regen_proto.cmd (or configure once with -DAETHER_PROTO_PREGEN=OFF).
# ----------------------------------------------------------------------------
option(AETHER_PROTO_PREGEN "Use checked-in pre-generated protobuf sources (skips building protoc)" ON)

set(AC_PROTO_PREGEN_DIR "${CMAKE_CURRENT_SOURCE_DIR}/proto/generated")
set(AC_PROTO_PREGEN_SRC "${AC_PROTO_PREGEN_DIR}/steam_messages.pb.cc")
set(AC_PROTO_PREGEN_HDR "${AC_PROTO_PREGEN_DIR}/steam_messages.pb.h")

if(AETHER_PROTO_PREGEN AND EXISTS "${AC_PROTO_PREGEN_SRC}" AND EXISTS "${AC_PROTO_PREGEN_HDR}")
    set(AC_PROTO_MODE "pregen")
    set(protobuf_BUILD_PROTOC_BINARIES OFF CACHE BOOL "" FORCE)
else()
    if(AETHER_PROTO_PREGEN)
        message(WARNING "[AetherDLL] AETHER_PROTO_PREGEN=ON but ${AC_PROTO_PREGEN_SRC} is missing - falling back to building protoc.")
    endif()
    set(AC_PROTO_MODE "protoc")
    set(protobuf_BUILD_PROTOC_BINARIES ON CACHE BOOL "" FORCE)
endif()

# Protobuf (v25.3 - stable for FetchContent on MSVC)
set(protobuf_BUILD_TESTS OFF CACHE BOOL "" FORCE)
set(protobuf_BUILD_CONFORMANCE OFF CACHE BOOL "" FORCE)
set(protobuf_BUILD_EXAMPLES OFF CACHE BOOL "" FORCE)
set(protobuf_BUILD_LIBUPB OFF CACHE BOOL "" FORCE)
set(protobuf_WITH_ZLIB OFF CACHE BOOL "" FORCE)
set(protobuf_MSVC_STATIC_RUNTIME ON CACHE BOOL "" FORCE)
set(ABSL_PROPAGATE_CXX_STD ON CACHE BOOL "" FORCE)
set(ABSL_ENABLE_INSTALL ON CACHE BOOL "" FORCE)

# EXCLUDE_FROM_ALL (CMake >= 3.28) keeps third-party targets out of "all":
# ninja then builds ONLY what AetherDLL actually links (libprotobuf-lite),
# skipping the full libprotobuf runtime (~70 more objects per full rebuild).
if(CMAKE_VERSION VERSION_GREATER_EQUAL 3.28)
    set(_aether_pb_fc_args EXCLUDE_FROM_ALL)
else()
    set(_aether_pb_fc_args "")
endif()

FetchContent_Declare(protobuf
    GIT_REPOSITORY https://github.com/protocolbuffers/protobuf.git
    GIT_TAG v25.3
    ${_aether_pb_fc_args})
FetchContent_MakeAvailable(protobuf)

# Google code (protoc/libprotobuf) compiles on MSVC with a cascade of harmless,
# unactionable-by-us warnings: C4141 ('inline' specified more than once),
# C4715 in protoc's objectivec generators, C4723 (possible division by 0),
# C4805 (bool/int mix). Silence them on the protobuf targets so the build
# console shows only warnings from OUR code.
if(MSVC)
    foreach(_pb_target protoc libprotoc libprotobuf libprotobuf-lite)
        if(TARGET ${_pb_target})
            target_compile_options(${_pb_target} PRIVATE /w)
        endif()
    endforeach()
endif()

set(AC_PROTOBUF_LITE_TARGET protobuf::libprotobuf-lite)
if(NOT TARGET protobuf::libprotobuf-lite AND TARGET libprotobuf-lite)
    set(AC_PROTOBUF_LITE_TARGET libprotobuf-lite)
endif()

# Proto sources location (shared):
#   pregen mode -> checked-in files in proto/generated (nothing to generate)
#   protoc mode -> generated into ${CMAKE_BINARY_DIR}/generated at build time
if(AC_PROTO_MODE STREQUAL "pregen")
    set(AC_PROTO_DIR "${AC_PROTO_PREGEN_DIR}")
    # Keep the target name stable for add_dependencies() in subprojects.
    add_custom_target(generate_protos)
else()
    set(AC_PROTO_DIR "${CMAKE_BINARY_DIR}/generated")
    file(MAKE_DIRECTORY "${AC_PROTO_DIR}")
    set(AC_PROTO_SRC "${AC_PROTO_DIR}/steam_messages.pb.cc")
    set(AC_PROTO_HDR "${AC_PROTO_DIR}/steam_messages.pb.h")

    add_custom_command(
        OUTPUT "${AC_PROTO_SRC}" "${AC_PROTO_HDR}"
        COMMAND $<TARGET_FILE:protobuf::protoc>
                "--cpp_out=lite:${AC_PROTO_DIR}"
                -I "${CMAKE_CURRENT_SOURCE_DIR}/proto"
                "${CMAKE_CURRENT_SOURCE_DIR}/proto/steam_messages.proto"
        DEPENDS "${CMAKE_CURRENT_SOURCE_DIR}/proto/steam_messages.proto" protobuf::protoc
        COMMENT "Generating steam_messages.pb.{h,cc}"
    )

    # Make proto sources available to subprojects
    add_custom_target(generate_protos DEPENDS "${AC_PROTO_SRC}" "${AC_PROTO_HDR}")
endif()

# ----------------------------------------------------------------------------
# aether_proto: protoc-generated sources live in their own target. This keeps
# AetherCore at /W4 (+/WX when requested) without forcing /W0 per file — which
# on MSVC emits warning D9025 "override of /W4 with /W0" and, with the PCH, is
# not even reliable. This target does NOT go through aether_apply_quality():
# Google code, not ours.
# ----------------------------------------------------------------------------
add_library(aether_proto STATIC "${AC_PROTO_DIR}/steam_messages.pb.cc")
add_dependencies(aether_proto generate_protos)
target_include_directories(aether_proto PUBLIC "${AC_PROTO_DIR}")
target_link_libraries(aether_proto PUBLIC ${AC_PROTOBUF_LITE_TARGET})
target_compile_definitions(aether_proto PRIVATE WIN32_LEAN_AND_MEAN NOMINMAX _WIN32_WINNT=0x0A00)
set_target_properties(aether_proto PROPERTIES FOLDER "ThirdParty" SKIP_LINTING ON)
if(MSVC)
    target_compile_options(aether_proto PRIVATE /w /WX-)
else()
    target_compile_options(aether_proto PRIVATE -w)
endif()

# ============================================================================
# Subprojects
# ============================================================================

add_subdirectory(AetherCore)
add_subdirectory(AetherPayload)
add_subdirectory(AetherXInput)

# Install only built targets, never arbitrary or stale DLLs in the output tree.
install(TARGETS AetherCore AetherPayload AetherXInput
    RUNTIME DESTINATION bin COMPONENT Runtime)

# ============================================================================
# Unit tests as part of the normal build
# ----------------------------------------------------------------------------
# The tests in tests/ (core_unit_tests, backup_lifecycle_tests,
# wire_contract_tests, source inventory) already run in CI at tag time. From
# here they also run locally on every "Build All": the aether_run_tests
# target is in ALL, so a red test fails the build exactly like a compile error.
#   -DAETHER_BUILD_TESTS=OFF   to skip them (e.g. pure packaging builds)
# ============================================================================
option(AETHER_BUILD_TESTS "Build and run the AetherDLL unit tests as part of ALL" ON)
if(AETHER_BUILD_TESTS)
    enable_testing()
    add_subdirectory(tests)
    add_custom_target(aether_run_tests ALL
        COMMAND ${CMAKE_COMMAND}
            -DCTEST=${CMAKE_CTEST_COMMAND}
            -DCONFIG=$<CONFIG>
            -DBINARY_DIR=${CMAKE_BINARY_DIR}
            -P ${CMAKE_CURRENT_SOURCE_DIR}/cmake/RunTestsQuiet.cmake
        WORKING_DIRECTORY "${CMAKE_BINARY_DIR}"
        DEPENDS core_unit_tests backup_lifecycle_tests wire_contract_tests
        COMMENT "[AetherDLL] Running unit tests (ctest)"
        VERBATIM)
    message(STATUS "[AetherDLL] Unit tests enabled: ctest runs on every build (AETHER_BUILD_TESTS=OFF to skip)")
endif()
