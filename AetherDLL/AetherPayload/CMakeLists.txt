# ============================================================================
# AetherPayload - Payload Library (AetherPayload.dll)
#
# Online/EOS bridge payload.
# Injected into -aetheronline game processes by the main DLL.
# Hooks minimal EOS surface and self-propagates to child processes.
# ============================================================================

project(AetherPayload LANGUAGES CXX)

add_library(AetherPayload SHARED
    dllmain.cpp
    pch.cpp
    log/PayloadLog.cpp
    propagate/PayloadPropagator.cpp
    eos/EpicOnlineBridge.cpp
    achieve/SteamUserStatsHook.cpp
    util/RemoteDeploy.cpp
)

# AetherCore dir for core/Constants.h only (single tunable file; the payload
# links nothing from AetherCore).
target_include_directories(AetherPayload PRIVATE
    ${CMAKE_CURRENT_SOURCE_DIR}
    ${CMAKE_SOURCE_DIR}/AetherCore
    ${CMAKE_SOURCE_DIR}/common
)

# Enable Precompiled Headers
target_precompile_headers(AetherPayload PRIVATE
    $<$<COMPILE_LANGUAGE:CXX>:${CMAKE_SOURCE_DIR}/common/pch.h>
)

target_link_libraries(AetherPayload PRIVATE
    minhook
    Psapi
)

target_compile_definitions(AetherPayload PRIVATE
    WIN32_LEAN_AND_MEAN
    NOMINMAX
    _WIN32_WINNT=0x0A00
)

if(MSVC)
    target_compile_options(AetherPayload PRIVATE /utf-8 /EHsc)
endif()

set_target_properties(AetherPayload PROPERTIES
    OUTPUT_NAME "AetherPayload"
    RUNTIME_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/out"
    RUNTIME_OUTPUT_DIRECTORY_RELEASE "${CMAKE_BINARY_DIR}/out/Release"
)

# Embed the Windows version resource (version comes from the root project VERSION)
attach_version_resource(AetherPayload "AetherPayload" "AetherPayload.dll" "AetherDLL Online/EOS Payload")

aether_check_sources(AetherPayload)
aether_check_headers(AetherPayload)
aether_apply_quality(AetherPayload)
