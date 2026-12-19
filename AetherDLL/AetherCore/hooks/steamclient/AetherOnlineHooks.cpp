#include "pch.h"
#include "hooks/steamclient/AetherOnlineHooks.h"

#include <algorithm>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <sstream>
#include <string>

#include "core/AetherCoreState.h"
#include "core/Constants.h"
#include "core/HookManager.h"
#include "core/Logger.h"
#include "core/SteamTypes.h"
#include "diagnostics/StatusWriter.h"
#include "hooks/aetheronline/PresenceSession.h"
#include "hooks/aetheronline/SpawnEnvPatch.h"
#include "hooks/ipc/SteamCapture.h"
#include "hooks/wire/BackupIo.h"
#include "scripting/LuaData.h"
#include "utils/SteamLibraryPaths.h"
#include "utils/VdfText.h"
#include "utils/WinFile.h"

// ---------------------------------------------------------------------------
// AetherOnline — Aether's OWN online mode (AetherDLL payload + 480 mask,
// "-aetheronline" token). It is NOT the online-fix.me crack (OFME): OFME files
// on disk are DETECTED by AetherDesk (online/foreign.rs), never launched or
// managed by this module. The two stacks never coexist in one process.
// ---------------------------------------------------------------------------

namespace ac::hooks {
namespace {

constexpr const char* kModule = "AetherOnline";
using namespace ac::steam;

// CUser::SpawnProcess: pGameID points at a uint64 CGameID whose low 24 bits
// hold the AppId. Forward all 11 arguments verbatim so ELaunchSource and outPid
// are never clobbered on the stack.
using SpawnProcess_t = std::int64_t (*)(void*, const char*, const char*, const char*, std::uint64_t*, const void*,
                                        std::uint32_t, std::uint32_t, std::int32_t, std::uint32_t, std::uint32_t*);
using GetAppIDForCurrentPipe_t = AppId (*)(void*);

SpawnProcess_t o_SpawnProcess = nullptr;
GetAppIDForCurrentPipe_t o_GetAppIDForCurrentPipe = nullptr;

// Checks whether cmdLine contains 'flag' as a whole argument
// (space-delimited), not as a substring. strstr() would match "-aetheronline2"
// or "--aetheronline" which is incorrect — only the exact argument triggers
// the special session modes.
static bool HasFlagArg(const char* cmdLine, const char* flag) {
    if (!cmdLine)
        return false;
    std::string cl(cmdLine);
    std::size_t pos = 0;
    while (pos < cl.size()) {
        while (pos < cl.size() && (cl[pos] == ' ' || cl[pos] == '\t'))
            ++pos;
        if (pos >= cl.size())
            break;
        std::size_t end = cl.find_first_of(" \t", pos); // whitespace-consistent with StripAetherFlagArgs
        if (end == std::string::npos)
            end = cl.size();
        if (cl.substr(pos, end - pos) == flag)
            return true;
        pos = end;
    }
    return false;
}

// AetherOnline token: "-aetheronline" — Aether's own masked-online mode,
// never confused with the online-fix.me (OFME) crack files.
static bool HasAetherOnlineFlag(const char* cmdLine) { return HasFlagArg(cmdLine, constants::kAetherOnlineFlag); }

static bool HasShowOnlineFlag(const char* cmdLine) { return HasFlagArg(cmdLine, constants::kShowOnlineFlag); }

static bool FileExists(const std::string& utf8Path) {
    std::ifstream f(winfile::ToPath(utf8Path));
    return f.good();
}

static std::string DirectoryOf(const char* path) {
    if (!path || !*path)
        return {};
    std::string s(path);
    if (!s.empty() && s.front() == '"') {
        s.erase(s.begin());
        if (!s.empty() && s.back() == '"')
            s.pop_back();
    }
    const auto slash = s.find_last_of("\\/");
    return (slash == std::string::npos) ? std::string{} : s.substr(0, slash);
}

// UCO2 (union-crax.ini) or OFME/SteamFix next to the exe: the process will
// spoof Spacewar. Show Online must not start — same default as Desk None.
static bool HasSpacewarSpoofOnDisk(const char* exe, const char* workDir) {
    std::string dirs[3];
    int n = 0;
    const std::string exeDir = DirectoryOf(exe);
    if (!exeDir.empty()) {
        dirs[n++] = exeDir;
        const std::string parent = DirectoryOf(exeDir.c_str());
        if (!parent.empty())
            dirs[n++] = parent;
    }
    if (workDir && *workDir)
        dirs[n++] = workDir;

    static constexpr const char* kMarkers[] = {
        "union-crax.ini", "OnlineFix64.dll", "OnlineFix.dll", "OnlineFix.ini",
        "OnlineFix.json", "SteamFix64.dll",  "SteamFix.dll",  "SteamFix.ini",
    };
    for (int i = 0; i < n; ++i) {
        for (const char* marker : kMarkers) {
            if (FileExists(dirs[i] + "\\" + marker) || FileExists(dirs[i] + "/" + marker)) {
                return true;
            }
        }
    }
    return false;
}

// Centralised per-app launch policy: is the launch a normal
// one, a -showonline presence session, or a -aetheronline masked session?
// The TOML arrays in [presence] are the source of truth; the legacy argv
// tokens keep working for unmigrated configs but are always stripped from
// the child command line below.
enum class LaunchMode : std::uint8_t { None, ShowOnline, AetherOnline };

static bool InAppList(const std::vector<std::uint32_t>& list, AppId app) {
    return std::find(list.begin(), list.end(), static_cast<std::uint32_t>(app)) != list.end();
}

// Precedence (documented): exclude > aetheronline > showonline > default_mode.
// exclude is a HARD opt-out: it beats even a forgotten legacy argv token.
static LaunchMode ResolveLaunchMode(AppId app, bool aetherOnlineToken, bool showOnlineToken, const char** sourceOut) {
    const auto settings = Settings::Snapshot();
    const auto& s = *settings;
    *sourceOut = "none";
    if (InAppList(s.presenceExcludeApps, app)) {
        *sourceOut = "exclude_apps (hard opt-out)";
        return LaunchMode::None;
    }
    if (InAppList(s.presenceAetherOnlineApps, app)) {
        *sourceOut = "aetheronline_apps";
        return LaunchMode::AetherOnline;
    }
    if (InAppList(s.presenceShowOnlineApps, app)) {
        *sourceOut = "showonline_apps";
        return LaunchMode::ShowOnline;
    }
    // Global custom presence name: when set, EVERY app without
    // an explicit entry behaves like a -showonline session — presence-only,
    // never the AetherOnline mask. The name itself already overrides the display
    // in BOTH pipelines via DisplayName() (GamesPlayedModule), so -aetheronline
    // games also show the custom name while keeping their mask.
    if (!s.presenceCustomGameName.empty()) {
        *sourceOut = "custom_game_name (global presence override)";
        return LaunchMode::ShowOnline;
    }
    if (aetherOnlineToken) {
        *sourceOut = "-aetheronline argv token";
        return LaunchMode::AetherOnline;
    }
    if (showOnlineToken) {
        *sourceOut = "legacy -showonline argv token";
        return LaunchMode::ShowOnline;
    }
    if (s.presenceDefaultShowOnline) {
        *sourceOut = "default_mode=showonline";
        return LaunchMode::ShowOnline;
    }
    return LaunchMode::None;
}

// Returns cmdLine minus every Aether control token (-aetheronline / -showonline).
// Same whitespace-tokenisation as HasFlagArg; outStripped tells whether at
// least one token was removed. Aether consumes those flags here, in
// SpawnProcess — the child process must NEVER see them in argv: Steam itself
// ignores unknown launch arguments, but some games (strict argv parsers)
// hard-crash on them.
static std::string StripAetherFlagArgs(const char* cmdLine, bool* outStripped) {
    std::string out;
    if (outStripped)
        *outStripped = false;
    if (!cmdLine)
        return out;
    const std::string cl(cmdLine);
    out.reserve(cl.size());
    std::size_t pos = 0;
    while (pos < cl.size()) {
        while (pos < cl.size() && (cl[pos] == ' ' || cl[pos] == '\t'))
            ++pos;
        if (pos >= cl.size())
            break;
        std::size_t end = cl.find_first_of(" \t", pos);
        if (end == std::string::npos)
            end = cl.size();
        const std::string tok = cl.substr(pos, end - pos);
        pos = end;
        if (tok == constants::kAetherOnlineFlag || tok == constants::kShowOnlineFlag) {
            if (outStripped)
                *outStripped = true;
            continue;
        }
        if (!out.empty())
            out.push_back(' ');
        out += tok;
    }
    return out;
}

// ---------------------------------------------------------------------------
// SyncLanguageToSpacewar — copies the "language" field from the real game's
// appmanifest ACF to the Spacewar (480) appmanifest ACF. When a game is masked
// as 480, Steam reads the language from appmanifest_480.acf, so without this
// sync a non-English game launches in the 480 ACF's language (usually English).
// ---------------------------------------------------------------------------
void SyncLanguageToSpacewar(AppId realAppId) {
    if (realAppId == 0 || realAppId == constants::kSpacewarAppId)
        return;

    const std::string steamPath = g_state.steamInstallPath;
    if (steamPath.empty())
        return;

    const std::string realAcfSuffix = "\\appmanifest_" + std::to_string(realAppId) + ".acf";
    const std::string swAcfSuffix = "\\appmanifest_" + std::to_string(constants::kSpacewarAppId) + ".acf";
    const auto steamAppsDirs = steamlibrary::SteamAppsDirs(steamPath);

    std::string realAcf;
    std::string swAcf;
    for (const std::string& dir : steamAppsDirs) {
        if (realAcf.empty()) {
            const std::string candidate = dir + realAcfSuffix;
            if (winfile::Exists(candidate))
                realAcf = candidate;
        }
        if (swAcf.empty()) {
            const std::string candidate = dir + swAcfSuffix;
            if (winfile::Exists(candidate))
                swAcf = candidate;
        }
    }
    if (realAcf.empty()) {
        AC_LOG_DEBUG(kModule, "SyncLanguage: appmanifest_%u.acf not found across %zu Steam library folder(s).",
                     realAppId, steamAppsDirs.size());
        return;
    }
    if (swAcf.empty()) {
        swAcf = steamPath + "\\steamapps" + swAcfSuffix;
    }

    // Language is read with the shared VDF codec (utils/VdfText.h): ACF files
    // are VDF text. Case-insensitive, unescapes `\\\\` pairs like Steam's own reader.
    std::string realContent;
    {
        std::ifstream realFile(winfile::ToPath(realAcf));
        if (!realFile.is_open()) {
            AC_LOG_DEBUG(kModule, "SyncLanguage: cannot open %s.", realAcf.c_str());
            return;
        }
        realContent.assign((std::istreambuf_iterator<char>(realFile)), std::istreambuf_iterator<char>());
    }
    const auto languages = vdf::ExtractQuotedValues(realContent, "language");
    if (languages.empty()) {
        AC_LOG_DEBUG(kModule, "SyncLanguage: no language field in appmanifest_%u.acf.", realAppId);
        return;
    }
    const std::string& language = languages.front();
    if (language.empty())
        return;
    // A value containing quotes/backslashes cannot round-trip through the
    // hand-written insert below: refuse instead of risking a malformed ACF.
    if (language.find_first_of("\"\\") != std::string::npos) {
        AC_LOG_WARN(kModule,
                    "SyncLanguage: language '%s' contains unsupported "
                    "characters; 480 ACF left untouched.",
                    language.c_str());
        return;
    }

    AC_LOG_INFO(kModule, "SyncLanguage: app %u language='%s'.", realAppId, language.c_str());

    std::string swContent;
    {
        std::ifstream swFile(winfile::ToPath(swAcf));
        if (swFile.is_open()) {
            swContent.assign((std::istreambuf_iterator<char>(swFile)), std::istreambuf_iterator<char>());
        }
    }

    if (swContent.empty()) {
        // No 480 ACF exists yet — create a minimal one with just the language.
        std::ostringstream oss;
        oss << "\"AppState\"\n{\n"
            << "\t\"appid\"\t\t\"" << constants::kSpacewarAppId << "\"\n"
            << "\t\"UserConfig\"\n\t{\n"
            << "\t\t\"language\"\t\t\"" << language << "\"\n"
            << "\t}\n}\n";
        swContent = oss.str();
    } else if (!vdf::ExtractQuotedValues(swContent, "language").empty()) {
        // Replace the value of the first "language" "<value>" pair.
        // Local scan instead of regex: find the quoted key (case-insensitive),
        // then the quoted value after it, and swap only the value span.
        const std::string needle = "\"language\"";
        std::size_t keyPos = std::string::npos;
        for (std::size_t pos = 0; pos + needle.size() <= swContent.size(); ++pos) {
            bool same = true;
            for (std::size_t i = 0; same && i < needle.size(); ++i) {
                const char a = swContent[pos + i], b = needle[i];
                same = (a == b) || (a >= 'A' && a <= 'Z' && static_cast<char>(a - 'A' + 'a') == b);
            }
            if (same) {
                keyPos = pos;
                break;
            }
        }
        const std::size_t vStart =
            keyPos == std::string::npos ? std::string::npos : swContent.find('"', keyPos + needle.size());
        const std::size_t vEnd = vStart == std::string::npos ? std::string::npos : swContent.find('"', vStart + 1);
        if (vStart != std::string::npos && vEnd != std::string::npos) {
            swContent.replace(vStart + 1, vEnd - vStart - 1, language);
        } else {
            AC_LOG_WARN(kModule, "SyncLanguage: malformed language field in the 480 ACF; file left untouched.");
            return;
        }
    } else {
        // Language field missing — insert it inside UserConfig when present,
        // else just before the last closing brace.
        const std::string line = "\n\t\t\"language\"\t\t\"" + language + "\"";
        const auto ucPos = swContent.find("\"UserConfig\"");
        if (ucPos != std::string::npos) {
            const auto bracePos = swContent.find('{', ucPos);
            if (bracePos != std::string::npos) {
                swContent.insert(bracePos + 1, line);
            }
        } else {
            const auto lastBrace = swContent.rfind('}');
            if (lastBrace != std::string::npos) {
                std::ostringstream oss;
                oss << "\t\"UserConfig\"\n\t{\n"
                    << "\t\t\"language\"\t\t\"" << language << "\"\n"
                    << "\t}\n";
                swContent.insert(lastBrace, oss.str());
            }
        }
    }

    if (!winfile::WriteTextAtomically(swAcf, swContent)) {
        AC_LOG_WARN(kModule, "SyncLanguage: cannot atomically replace appmanifest_480.acf.");
        return;
    }
    AC_LOG_INFO(kModule, "SyncLanguage: wrote language='%s' to appmanifest_480.acf (atomic).", language.c_str());
}

// ---------------------------------------------------------------------------
// h_SpawnProcess delegates to three helpers: ResolveLaunchDecision (chooses the
// launch mode, does not log), PrepareChildCommandLine (strips Aether tokens) and
// ApplyLaunchMask (mask/session + language sync).
// ---------------------------------------------------------------------------

// Everything the spawn hook must know BEFORE touching gameId/session: real
// appid, launch mode (TOML > argv token), on-disk UCO2/OFME spoof and the
// 480-mask decision.
struct LaunchDecision {
    AppId realApp = 0;
    LaunchMode mode = LaunchMode::None;
    const char* modeSource = nullptr;
    bool spoofOnDisk = false;
    bool spacewarMask = false;
    bool hasAetherOnlineToken = false;
    bool hasShowOnlineToken = false;
};

static LaunchDecision ResolveLaunchDecision(std::uint64_t gameId, const char* cmdLine, const char* exe,
                                            const char* workDir) {
    LaunchDecision d;
    d.realApp = static_cast<AppId>(gameId & constants::kGameIdAppIdMask);
    d.hasAetherOnlineToken = HasAetherOnlineFlag(cmdLine);
    d.hasShowOnlineToken = HasShowOnlineFlag(cmdLine);
    d.mode = ResolveLaunchMode(d.realApp, d.hasAetherOnlineToken, d.hasShowOnlineToken, &d.modeSource);
    d.spoofOnDisk = HasSpacewarSpoofOnDisk(exe, workDir);
    if (d.mode == LaunchMode::ShowOnline && d.spoofOnDisk) {
        d.mode = LaunchMode::None;
        d.modeSource = "UCO2/OFME on disk; skip showonline";
    }
    // UCO2/OFME launched FROM THE LIBRARY: the client already registered this
    // process under its real appid, and a foreign crack cannot re-key it
    // afterwards — UCO2's Spacewar spoof only applies to the process-originated
    // Launch (direct exe / steam_appid.txt), which a library launch never
    // performs. UCO2 would then announce the real identity on the wire, which
    // breaks the Spacewar-based invite system (lobbies and invites are keyed
    // on 480). Apply the same 480 process mask AetherOnline uses, WITHOUT any
    // Online Aether state: the foreign crack owns the process and the
    // networking (UCO2's AppId=480 ini matches the mask; ogAppId keeps
    // DLC/tickets/stats on the real app), Aether only supplies the Spacewar
    // identity.
    d.spacewarMask =
        d.spoofOnDisk && d.mode != LaunchMode::AetherOnline && d.realApp != 0 && d.realApp != constants::kSpacewarAppId;
    if (d.spacewarMask)
        d.modeSource = "UCO2/OFME on disk; Spacewar mask";
    return d;
}

// Hands the child process a clean argv whenever an Aether token was present
// (see StripAetherFlagArgs). Returns the command line the child must receive
// (never null; may point into outStorage).
static const char* PrepareChildCommandLine(const char* cmdLine, const LaunchDecision& d, std::string& outStorage) {
    if (d.hasAetherOnlineToken || d.hasShowOnlineToken) {
        bool stripped = false;
        outStorage = StripAetherFlagArgs(cmdLine, &stripped);
        if (stripped) {
            AC_LOG_INFO(kModule,
                        "Stripped Aether launch flags from child cmdline "
                        "(app %u, was '%s').",
                        d.realApp, cmdLine ? cmdLine : "");
            return outStorage.c_str();
        }
    }
    return cmdLine;
}

// Applies the launch decision: 480 process mask (AetherOnline / UCO2-OFME) or
// ShowOnline session, plus the 480 ACF language sync. `session` is expected
// freshly constructed by the caller; spacewarSpoofExpected is always set.
static void ApplyLaunchMask(const LaunchDecision& d, std::uint64_t* gameId, presence::SessionSnapshot& session) {
    session.spacewarSpoofExpected = d.spoofOnDisk;
    if (d.mode == LaunchMode::AetherOnline && luadata::HasDepot(d.realApp)) {
        // AetherOnline: full 480 process mask — a strict superset of what
        // -showonline needs (server presence + friend notification), and the
        // mask is what real multiplayer through a crack requires.
        session.realAppId = d.realApp;
        session.spoofedRealAppId = d.realApp;
        *gameId = (*gameId & ~constants::kGameIdAppIdMask) | constants::kSpacewarAppId;
        AC_LOG_INFO(kModule, "Masked AppId %u as Spacewar (%u) for AetherOnline (source: %s).", d.realApp,
                    constants::kSpacewarAppId, d.modeSource);
        // Synchronise the game's language to the 480 ACF so the game starts
        // in the correct language instead of defaulting to English.
        SyncLanguageToSpacewar(d.realApp);
    } else if (d.mode == LaunchMode::ShowOnline && luadata::HasDepot(d.realApp)) {
        // ShowOnline session: NO process mask. The game stays registered under
        // its real appid, so achievements, DLC, cloud, overlay, screenshots
        // and the community hub behave exactly like a flag-less launch. Only
        // the outgoing presence frames are rewritten to Spacewar/480 on the
        // wire (GamesPlayedModule), so friends still get the "now playing"
        // broadcast.
        session.showOnlineAppId = d.realApp;
        AC_LOG_INFO(kModule,
                    "ShowOnline session for app %u: process NOT masked; "
                    "wire-level presence rewrite only (source: %s).",
                    d.realApp, d.modeSource);
    } else if (d.spacewarMask) {
        // UCO2/OFME library launch: same 480 registration as AetherOnline, but
        // realAppId stays 0 so OnlinePayload/CreateProcessHooks never inject
        // AetherPayload.dll into a process the foreign crack already owns, and
        // BuildSpawnEnvBlock keeps SteamOverlayGameId on 480 so Shift+Tab
        // invites match the Spacewar lobby. spoofedRealAppId still gives
        // stats-scope GetAppIDForCurrentPipe, CallbackCopy and AchievementModule
        // the real identity without touching 480's stats cache.
        session.spoofedRealAppId = d.realApp;
        *gameId = (*gameId & ~constants::kGameIdAppIdMask) | constants::kSpacewarAppId;
        AC_LOG_INFO(kModule,
                    "Masked AppId %u as Spacewar (%u) for UCO2/OFME launch "
                    "(source: %s).",
                    d.realApp, constants::kSpacewarAppId, d.modeSource);
        // Same language fix as AetherOnline: the client reads the 480 ACF.
        SyncLanguageToSpacewar(d.realApp);
    }
}

std::int64_t h_SpawnProcess(void* user, const char* exe, const char* cmdLine, const char* workDir,
                            std::uint64_t* gameId, const void* a6, std::uint32_t a7, std::uint32_t a8,
                            std::int32_t launchSource, std::uint32_t a10, std::uint32_t* outPid) {
    g_state.hookTelemetry.RecordCall(telemetry::HookId::SpawnProcess);
    if (const char* reason = telemetry::ValidateSpawnProcessArgs(exe, gameId)) {
        AC_LOG_WARN_ONCE("ABI", "SpawnProcess: unexpected args (%s) — check hook signature.", reason);
        g_state.hookTelemetry.RecordAnomaly(telemetry::HookId::SpawnProcess, reason);
        diag::Record("abi_anomaly", std::string("SpawnProcess: ") + reason);
        status::Write();
    }
    // Thin orchestrator; the logic lives in the helpers above
    // (ResolveLaunchDecision / PrepareChildCommandLine / ApplyLaunchMask).
    std::string childCmdStorage;
    const char* childCmd = cmdLine;
    if (gameId) {
        // ResolveLaunchMode retains the latest published snapshot. File polling
        // belongs to DirWatch, never to this process-creation hook.
        const LaunchDecision d = ResolveLaunchDecision(*gameId, cmdLine, exe, workDir);

        if (d.realApp != 0 && d.realApp != constants::kSpacewarAppId) {
            g_state.lastSpawnedAppId.store(d.realApp);
        } else if (d.realApp == constants::kSpacewarAppId) {
            // A 480 launch is the foreign-crack (UCO2/OFME) signature — or the
            // user playing Spacewar itself. A real appid left over from an
            // earlier launch must not be attributed to it: the spoofed
            // session is named from its live pipe image instead
            // (GamesPlayed::RealAppForSpoofedSession).
            g_state.lastSpawnedAppId.store(0);
        }
        // Verdict line for EVERY launch (including mode None / depot misses,
        // which the mask branches leave silent): with the build stamp this
        // tells you exactly what the DLL decided and why — marker read vs
        // argv token vs default — instead of guessing after the fact.
        AC_LOG_INFO(kModule,
                    "Presence resolve: app %u -> %s (source: %s; argv aetheronline=%d showonline=%d; depot=%d).",
                    d.realApp,
                    d.mode == LaunchMode::AetherOnline ? "aetheronline"
                    : d.mode == LaunchMode::ShowOnline ? "showonline"
                                                       : "none",
                    d.modeSource ? d.modeSource : "unknown", d.hasAetherOnlineToken ? 1 : 0,
                    d.hasShowOnlineToken ? 1 : 0, luadata::HasDepot(d.realApp) ? 1 : 0);

        // Clean argv for the child whenever an Aether token was present.
        // Never null; empty string only when the token was the whole line.
        childCmd = PrepareChildCommandLine(cmdLine, d, childCmdStorage);

        presence::SessionSnapshot session;
        ApplyLaunchMask(d, gameId, session);
        if (session.spoofedRealAppId != 0 || session.showOnlineAppId != 0) {
            g_state.hookTelemetry.RecordEffective(telemetry::HookId::SpawnProcess);
        }
        // Single atomic publication of every field: readers can never observe
        // intermediate states.
        presence::Publish(session);
    }
    return o_SpawnProcess(user, exe, childCmd, workDir, gameId, a6, a7, a8, launchSource, a10, outPid);
}

AppId h_GetAppIDForCurrentPipe(void* engine) {
    g_state.hookTelemetry.RecordCall(telemetry::HookId::GetAppIDForCurrentPipe);
    void* prev = nullptr;
    if (g_state.steamEngine.compare_exchange_strong(prev, engine)) {
        AC_LOG_INFO(kModule, "Captured steamEngine pointer 0x%p.", engine);
    }

    AppId appId = o_GetAppIDForCurrentPipe(engine);

    // Scoped AetherOnline stats override (see capture::EnterStatsScope).
    //
    // AetherOnline masks the process as Spacewar/480 for multiplayer routing. The
    // real app identity for DLC and overlay queries comes from
    // SteamOverlayGameId, patched by h_BuildSpawnEnvBlock below, and the
    // friends/UI presence is handled by the wire pipeline (GamesPlayed
    // extra_info + PersonaInject), never by GetAppID.
    //
    // The one exception: while an IClientUserStats IPC call is being dispatched
    // (stats scope active on this thread), the client's stats subsystem reads
    // the "current game" through GetAppIDForCurrentPipe to store/read stats.
    // Without the override it would write under app 480, so the overlay and
    // library would never see unlocks and nothing would persist for the real
    // game. Within the scope only, translate 480 → real (mirrors LumaCore's
    // g_userStatsAppIdOverrideDepth). Every other call path keeps the engine's
    // value untouched, so the scope stays active exclusively on IClientUserStats
    // dispatches and the real identity never leaks into multiplayer routing or
    // friends presence.
    if (capture::IsStatsScopeActive()) {
        const AppId realAppId = presence::SpoofedRealAppId();
        if (realAppId != 0 && realAppId != constants::kSpacewarAppId && appId == constants::kSpacewarAppId) {
            // Hot path: the game calls GetAppIDForCurrentPipe constantly;
            // one line per game session is enough (DEBUG_ONCE).
            g_state.hookTelemetry.RecordEffective(telemetry::HookId::GetAppIDForCurrentPipe);
            AC_LOG_DEBUG_ONCE(kModule, "GetAppIDForCurrentPipe: stats-scope override %u -> %u.", appId, realAppId);
            return realAppId;
        }
    }

    return appId;
}

// -----------------------------------------------------------------------
// BuildSpawnEnvBlock — patches the overlay CGameID from 480 to the real
// app id so internal Steam queries (DLC enumeration, depot metadata,
// overlay identity) see the real app while the process-tracking CGameID
// stays on 480 for multiplayer routing.
//
// This is the mechanism LumaCore uses to make both DLC and online
// multiplayer work simultaneously. Without it, one breaks the other.
// -----------------------------------------------------------------------
using BuildSpawnEnvBlock_t = std::int64_t (*)(void*, presence::SpawnEnvParams*, void*, void*, char*, char*);

BuildSpawnEnvBlock_t o_BuildSpawnEnvBlock = nullptr;

std::int64_t h_BuildSpawnEnvBlock(void* pThis, presence::SpawnEnvParams* params, void* env, void* a4, char* outBool1,
                                  char* outBool2) {
    g_state.hookTelemetry.RecordCall(telemetry::HookId::BuildSpawnEnvBlock);
    const auto session = presence::Current();
    const AppId overlayTarget = presence::OverlayPatchTarget(*session);

    if (const char* reason = telemetry::ValidateBuildSpawnEnvParams(params, overlayTarget)) {
        const auto gameId = params ? static_cast<unsigned long long>(params->gameId) : 0ull;
        const auto overlayId = params ? static_cast<unsigned long long>(params->overlayGameId) : 0ull;
        AC_LOG_WARN_ONCE("ABI",
                         "BuildSpawnEnvBlock: unexpected params layout (%s; target=%u game=%llu overlay=%llu) — "
                         "check hook signature/struct offsets.",
                         reason, overlayTarget, gameId, overlayId);
        g_state.hookTelemetry.RecordAnomaly(telemetry::HookId::BuildSpawnEnvBlock, reason);
        diag::Record("abi_anomaly", std::string("BuildSpawnEnvBlock: ") + reason);
        status::Write();
    }

    if (presence::PatchSpawnEnvOverlay(params, overlayTarget)) {
        g_state.hookTelemetry.RecordEffective(telemetry::HookId::BuildSpawnEnvBlock);
        AC_LOG_INFO(kModule, "BuildSpawnEnvBlock: overlay %u -> %u (mode=%s).", constants::kSpacewarAppId,
                    overlayTarget, session->ModeText());
        status::Write();
    } else if (session->spacewarSpoofExpected && session->spoofedRealAppId != 0 && params) {
        const AppId overlayAppId = static_cast<AppId>(params->overlayGameId & constants::kGameIdAppIdMask);
        AC_LOG_INFO(kModule,
                    "BuildSpawnEnvBlock: keeping overlay=%u for UCO2/OFME session (real=%u, game=%llu) so Shift+Tab "
                    "invites match Spacewar.",
                    overlayAppId, session->spoofedRealAppId, static_cast<unsigned long long>(params->gameId));
    } else if (overlayTarget != 0 && params) {
        const AppId overlayAppId = static_cast<AppId>(params->overlayGameId & constants::kGameIdAppIdMask);
        AC_LOG_DEBUG(kModule, "BuildSpawnEnvBlock: skipped overlay=%u (target=%u, game=%llu).", overlayAppId,
                     overlayTarget, static_cast<unsigned long long>(params->gameId));
    }

    return o_BuildSpawnEnvBlock(pThis, params, env, a4, outBool1, outBool2);
}

} // namespace

// -----------------------------------------------------------------------
// Public API — defined in namespace ac::hooks (NOT anonymous) so the
// linker can resolve cross-TU calls from SteamCapture / SteamclientAttach.
// -----------------------------------------------------------------------

steam::AppId CallOriginalGetAppIdForCurrentPipe() {
    void* engine = g_state.steamEngine.load();
    if (!o_GetAppIDForCurrentPipe || !engine)
        return 0;
    return o_GetAppIDForCurrentPipe(engine);
}

void RegisterAetherOnlineHooks(HMODULE steamclient) {
    if (!steamclient) {
        AC_LOG_ERROR(kModule, "Steamclient module not loaded.");
        return;
    }
    AC_LOG_INFO(kModule, "Registering AetherOnline hooks.");
    g_state.hookManager.TryHook("SpawnProcess", "steamclient", steamclient, o_SpawnProcess, h_SpawnProcess);
    g_state.hookManager.TryHook("GetAppIDForCurrentPipe", "steamclient", steamclient, o_GetAppIDForCurrentPipe,
                                h_GetAppIDForCurrentPipe);
    g_state.hookManager.TryHook("BuildSpawnEnvBlock", "steamclient", steamclient, o_BuildSpawnEnvBlock,
                                h_BuildSpawnEnvBlock);
}

} // namespace ac::hooks
