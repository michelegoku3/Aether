# ============================================================================
# AetherCore - Core Library (AetherCore.dll)
# Main hooking and logic core.
# ============================================================================

project(AetherCore LANGUAGES CXX)

add_library(AetherCore SHARED
    # Core
    core/dllmain.cpp
    core/BootSteps.cpp
    core/AetherCoreState.cpp
    core/Logger.cpp
    core/Settings.cpp
    core/Workers.cpp
    core/HookManager.cpp
    core/HookBootstrap.cpp
    core/AbiSentinel.cpp
    core/NetPacketAbi.cpp
    core/StructGuard.cpp
    core/SteamVersion.cpp
    core/SteamBetaNotice.cpp
    core/DeskBridgeNotice.cpp
    core/AppManifestOwner.cpp
    core/InstalledDepotRepair.cpp

    # Family
    family/FamilyLenders.cpp

    # Scripting
    scripting/ScriptEngine.cpp
    scripting/LuaSandbox.cpp
    scripting/LuaBindings.cpp
    scripting/LuaData.cpp
    scripting/RetiredDepotKeys.cpp
    scripting/DirWatch.cpp
    scripting/WatchDispatcher.cpp

    # Network
    network/RuntimeHttp.cpp
    network/ManifestFetch.cpp
    network/LocalManifestLookup.cpp
    network/ManifestInstaller.cpp
    network/MirrorClient.cpp
    network/HubcapManifestClient.cpp
    network/MrcFetch.cpp
    network/ManifestIndex.cpp
    network/DepotCachePublisher.cpp
    network/ManifestIdentity.cpp
    network/HubcapQuota.cpp
    network/EticketFetcher.cpp

    # Credentials
    security/ProviderCredentials.cpp
    security/HubcapKeyCheck.cpp
    credentials/CredentialStore.cpp
    credentials/Ticket.cpp
    credentials/SteamId.cpp
    credentials/HexCodec.cpp

    # Utils
    utils/Hasher.cpp
    utils/Memory.cpp
    utils/EnvReader.cpp
    utils/KeyValues.cpp
    utils/PatternEngine.cpp
    utils/PatternCache.cpp
    utils/PatternState.cpp
    utils/PatternStateParse.cpp
    utils/PatternSidecar.cpp
    utils/PatternResolver.cpp
    utils/PatternSource.cpp
    utils/PatternDownloader.cpp
    utils/SmartIdLog.cpp
    utils/IpcSpec.cpp
    utils/IpcSpecParse.cpp
    utils/GameNameResolver.cpp

    # Inject
    inject/ModuleAttach.cpp
    inject/SteamclientAttach.cpp
    inject/SteamuiAttach.cpp

    # Diagnostics
    diagnostics/StatusWriter.cpp

    # Hooks
    hooks/steamui/SteamUIStylePatch.cpp
    hooks/steamui/CdpDiscovery.cpp
    hooks/steamui/DeskSidecarClient.cpp
    hooks/steamui/StoreUiBridge.cpp
    hooks/steamui/AppOverviewHooks.cpp
    hooks/steamui/AppRecheckPolicy.cpp
    hooks/steamui/SteamUICloudHooks.cpp
    hooks/steamclient/AetherOnlineHooks.cpp
    hooks/steamclient/OwnershipHooks.cpp
    hooks/steamclient/CallbackCopy.cpp
    hooks/steamclient/DepotHooks.cpp
    hooks/steamclient/DecryptionKeyHook.cpp
    hooks/steamclient/LicenseHooks.cpp
    hooks/license/LicenseManager.cpp
    hooks/ipc/IPCBus.cpp
    hooks/ipc/IpcReply.cpp
    hooks/ipc/CmdUser.cpp
    hooks/ipc/CmdUtils.cpp
    hooks/ipc/SteamCapture.cpp
    hooks/ipc/PipeWatch.cpp
    hooks/wire/PacketRouter.cpp
    hooks/wire/ServiceJobTracker.cpp
    hooks/wire/WireDiag.cpp
    hooks/wire/FrameOrigin.cpp
    hooks/wire/AchievementModule.cpp
    hooks/wire/AchievementBackup.cpp
    hooks/wire/AchievementUserState.cpp
    hooks/wire/AchievementStatsSchema.cpp
    hooks/wire/AchievementUi.cpp
    hooks/wire/AchievementUiState.cpp
    hooks/wire/AchievementPrefetch.cpp
    hooks/wire/DonorPool.cpp
    hooks/wire/DonorProbe.cpp
    hooks/wire/SchemaCache.cpp
    hooks/wire/GamesPlayedFormat.cpp
    hooks/wire/GamesPlayedRewriter.cpp
    hooks/wire/BackupIo.cpp
    hooks/wire/UserStatsSnapshot.cpp
    hooks/wire/SteamStatsCache.cpp
    hooks/wire/PlaytimeMirror.cpp
    hooks/wire/CloudSyncTrigger.cpp
    hooks/wire/AccessTokenModule.cpp
    hooks/wire/EticketModule.cpp
    hooks/wire/GamesPlayedModule.cpp
    hooks/wire/PersonaInject.cpp
    hooks/wire/ManifestRestore.cpp
    hooks/wire/UninstallCleanup.cpp
    hooks/wire/ManifestBridge.cpp
    hooks/wire/ProductInfoRequest.cpp
    hooks/wire/TicketWarmup.cpp
    hooks/wire/RichPresenceModule.cpp
    hooks/aetheronline/OnlinePayload.cpp
    hooks/aetheronline/PayloadAttest.cpp
    hooks/aetheronline/PresenceSession.cpp
    hooks/aetheronline/CreateProcessHooks.cpp

    # Precompiled header source
    pch.cpp
)

target_include_directories(AetherCore PRIVATE
    ${CMAKE_CURRENT_SOURCE_DIR}
    ${CMAKE_CURRENT_SOURCE_DIR}/..
    ${CMAKE_SOURCE_DIR}/common
)

# Enable Precompiled Headers
target_precompile_headers(AetherCore PRIVATE
    $<$<COMPILE_LANGUAGE:CXX>:${CMAKE_SOURCE_DIR}/common/pch.h>
)

target_link_libraries(AetherCore PRIVATE
    lua_static
    minhook
    tomlplusplus::tomlplusplus
    aether_proto   # steam_messages.pb.cc + protobuf-lite (PUBLIC)
    bcrypt
    winhttp
    shlwapi
    advapi32
    Psapi
    user32
)

target_compile_definitions(AetherCore PRIVATE
    WIN32_LEAN_AND_MEAN
    NOMINMAX
    _WIN32_WINNT=0x0A00
    AETHERCORE_RELEASE
)

if(MSVC)
    target_compile_options(AetherCore PRIVATE /bigobj /Zc:__cplusplus /utf-8 /EHsc)
endif()

set_target_properties(AetherCore PROPERTIES
    OUTPUT_NAME "AetherCore"
    RUNTIME_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/out"
    RUNTIME_OUTPUT_DIRECTORY_RELEASE "${CMAKE_BINARY_DIR}/out/Release"
)

# Embed the Windows version resource (version comes from the root project VERSION)
attach_version_resource(AetherCore "AetherCore" "AetherCore.dll" "AetherDLL Core")

aether_check_sources(AetherCore)
aether_check_headers(AetherCore)
aether_apply_quality(AetherCore)
