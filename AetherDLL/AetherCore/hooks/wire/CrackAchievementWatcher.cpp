#include "pch.h"
#include "hooks/wire/CrackAchievementWatcher.h"

#include <windows.h>

#include <atomic>
#include <filesystem>
#include <fstream>
#include <mutex>
#include <string>
#include <unordered_map>
#include <vector>

#include "core/AetherCoreState.h"
#include "core/Logger.h"
#include "core/Workers.h"
#include "hooks/steamclient/OwnershipHooks.h"
#include "hooks/wire/CrackAchievementIngest.h"
#include "scripting/LuaData.h"
#include "utils/Strings.h"
#include "utils/WinFile.h"

namespace ac::hooks::CrackAchievementWatcher {
namespace {

constexpr const char* kModule = "CrackAch.Watch";
constexpr DWORD kPollIntervalMs = 2000u;

struct FileStamp {
    bool exists = false;
    std::uint64_t size = 0;
    std::uint64_t mtime = 0;
    bool operator==(const FileStamp& o) const = default;
};

enum class SaveFormat {
    GoldbergJson,
    GoldbergStatsJson,
    Ini,
};

struct CandidateFile {
    std::string path;
    SaveFormat format = SaveFormat::GoldbergJson;
};

// Private service lifecycle for the watcher worker (allowed per ARCHITECTURE.md).
std::mutex s_watchMutex;
HANDLE s_wakeEvent = nullptr;
HANDLE s_stopEvent = nullptr;
bool s_workerStarted = false;
std::uint32_t s_activeAppId = 0;
std::string s_activeGameDir;
std::unordered_map<std::string, FileStamp> s_seenStamps;

std::string GetEnvUtf8(const wchar_t* name) {
    wchar_t buf[MAX_PATH] = {};
    const DWORD n = GetEnvironmentVariableW(name, buf, MAX_PATH);
    if (n == 0 || n >= MAX_PATH)
        return {};
    return strings::Narrow(std::wstring(buf, n));
}

FileStamp StatFile(const std::string& path) {
    FileStamp out;
    WIN32_FILE_ATTRIBUTE_DATA fad{};
    const std::wstring wide = winfile::WidenPath(path);
    if (wide.empty() || !GetFileAttributesExW(wide.c_str(), GetFileExInfoStandard, &fad))
        return out;
    if (fad.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY)
        return out;
    out.exists = true;
    out.size = (static_cast<std::uint64_t>(fad.nFileSizeHigh) << 32) | fad.nFileSizeLow;
    out.mtime =
        (static_cast<std::uint64_t>(fad.ftLastWriteTime.dwHighDateTime) << 32) | fad.ftLastWriteTime.dwLowDateTime;
    return out;
}

bool ReadTextFile(const std::string& path, std::string& out) {
    std::ifstream in(winfile::ToPath(path), std::ios::binary | std::ios::ate);
    if (!in.is_open())
        return false;
    const auto sz = in.tellg();
    if (sz <= 0 || sz > static_cast<std::streamoff>(2LL * 1024 * 1024))
        return false;
    out.resize(static_cast<std::size_t>(sz));
    in.seekg(0);
    return static_cast<bool>(in.read(out.data(), sz));
}

// Checks whether a DLL's PE version resource declares Valve Corporation as
// CompanyName. Original Valve steam_api(64).dll always carries this; Goldberg,
// RUNE, CODEX, TENOKE and custom emulator DLLs do not.
bool HasValveCompanyVersion(const std::wstring& dllPath) {
    DWORD handle = 0;
    const DWORD sz = GetFileVersionInfoSizeW(dllPath.c_str(), &handle);
    if (sz == 0)
        return false;
    std::vector<std::uint8_t> buf(sz);
    if (!GetFileVersionInfoW(dllPath.c_str(), handle, sz, buf.data()))
        return false;

    struct LangCodePage {
        WORD lang;
        WORD codePage;
    };
    LangCodePage* trans = nullptr;
    UINT transLen = 0;
    if (!VerQueryValueW(buf.data(), L"\\VarFileInfo\\Translation", reinterpret_cast<void**>(&trans), &transLen) ||
        !trans || transLen < sizeof(LangCodePage)) {
        return false;
    }

    wchar_t subBlock[64] = {};
    if (swprintf_s(subBlock, L"\\StringFileInfo\\%04x%04x\\CompanyName", trans[0].lang, trans[0].codePage) < 0)
        return false;
    wchar_t* company = nullptr;
    UINT companyLen = 0;
    if (!VerQueryValueW(buf.data(), subBlock, reinterpret_cast<void**>(&company), &companyLen) || !company ||
        companyLen == 0) {
        return false;
    }
    const std::wstring comp(company);
    return comp.find(L"Valve") != std::wstring::npos;
}

std::vector<CandidateFile> BuildCandidateFiles(std::uint32_t appId, const std::string& gameDir) {
    std::vector<CandidateFile> out;
    const std::string appStr = std::to_string(appId);
    const std::string appData = GetEnvUtf8(L"APPDATA");
    const std::string publicDir = GetEnvUtf8(L"PUBLIC");

    if (!appData.empty()) {
        // Goldberg / gbe_fork
        out.push_back({appData + "\\GSE Saves\\" + appStr + "\\achievements.json", SaveFormat::GoldbergJson});
        out.push_back({appData + "\\GSE Saves\\" + appStr + "\\stats.json", SaveFormat::GoldbergStatsJson});
        out.push_back(
            {appData + "\\Goldberg SteamEmu Saves\\" + appStr + "\\achievements.json", SaveFormat::GoldbergJson});
        out.push_back(
            {appData + "\\Goldberg SteamEmu Saves\\" + appStr + "\\stats.json", SaveFormat::GoldbergStatsJson});
        // CODEX / EMPRESS / SSE variants under AppData
        out.push_back({appData + "\\Steam\\CODEX\\" + appStr + "\\achievements.ini", SaveFormat::Ini});
        out.push_back({appData + "\\EMPRESS\\" + appStr + "\\remote\\achievements.ini", SaveFormat::Ini});
        out.push_back({appData + "\\SmartSteamEmu\\" + appStr + "\\stats.ini", SaveFormat::Ini});
    }

    if (!publicDir.empty()) {
        out.push_back({publicDir + "\\Documents\\Steam\\RUNE\\" + appStr + "\\achievements.ini", SaveFormat::Ini});
        out.push_back({publicDir + "\\Documents\\Steam\\CODEX\\" + appStr + "\\achievements.ini", SaveFormat::Ini});
        out.push_back({publicDir + "\\Documents\\Steam\\EMPRESS\\" + appStr + "\\achievements.ini", SaveFormat::Ini});
        out.push_back({publicDir + "\\Documents\\Steam\\TENOKE\\" + appStr + "\\achievements.ini", SaveFormat::Ini});
    }

    if (!gameDir.empty()) {
        out.push_back({gameDir + "\\SteamData\\user_stats.ini", SaveFormat::Ini});
        out.push_back(
            {gameDir + "\\steam_settings\\saves\\" + appStr + "\\achievements.json", SaveFormat::GoldbergJson});
    }
    return out;
}

void ScanAppFiles(std::uint32_t appId, const std::string& gameDir, const char* source, bool forceRead) {
    if (appId == 0u)
        return;
    const auto candidates = BuildCandidateFiles(appId, gameDir);
    for (const auto& cand : candidates) {
        const FileStamp stamp = StatFile(cand.path);
        if (!stamp.exists || stamp.size == 0)
            continue;

        if (!forceRead) {
            std::lock_guard<std::mutex> lock(s_watchMutex);
            const auto it = s_seenStamps.find(cand.path);
            if (it != s_seenStamps.end() && it->second == stamp)
                continue;
            s_seenStamps[cand.path] = stamp;
        }

        std::string text;
        if (!ReadTextFile(cand.path, text))
            continue;

        achieve::emu::ParsedSave parsed;
        switch (cand.format) {
        case SaveFormat::GoldbergJson:
            parsed = achieve::emu::ParseGoldbergAchievementsJson(text);
            break;
        case SaveFormat::GoldbergStatsJson:
            parsed = achieve::emu::ParseGoldbergStatsJson(text);
            break;
        case SaveFormat::Ini:
            parsed = achieve::emu::ParseIniAchievements(text);
            break;
        }

        if (!parsed.unlocks.empty() || !parsed.stats.empty()) {
            AC_LOG_DEBUG(kModule, "App %u: parsed %zu unlock(s) and %zu stat(s) from '%s' (source=%s).", appId,
                         parsed.unlocks.size(), parsed.stats.size(), cand.path.c_str(), source);
        }
        for (auto& u : parsed.unlocks) {
            CrackAchievementIngest::IngestUnlock(appId, std::move(u.apiName), u.unlockTime, source);
        }
        for (auto& s : parsed.stats) {
            CrackAchievementIngest::IngestStat(appId, std::move(s.apiName), s.value, s.isFloat, source);
        }
    }
}

void WatcherLoop(std::atomic<bool>& stop, HANDLE stopEvent, HANDLE wakeEvent) {
    HANDLE waits[2] = {stopEvent, wakeEvent};
    while (!stop.load(std::memory_order_acquire)) {
        std::uint32_t appId = 0;
        std::string gameDir;
        {
            std::lock_guard<std::mutex> lock(s_watchMutex);
            appId = s_activeAppId;
            gameDir = s_activeGameDir;
        }

        if (appId != 0u) {
            ScanAppFiles(appId, gameDir, "level2_watcher", /*forceRead=*/false);
            const DWORD w = WaitForMultipleObjects(2, waits, FALSE, kPollIntervalMs);
            if (w == WAIT_OBJECT_0)
                break;
        } else {
            const DWORD w = WaitForMultipleObjects(2, waits, FALSE, INFINITE);
            if (w == WAIT_OBJECT_0)
                break;
        }
    }
}

void EnsureWatcherStarted() {
    HANDLE stopEvt = nullptr;
    HANDLE wakeEvt = nullptr;
    {
        std::lock_guard<std::mutex> lock(s_watchMutex);
        if (s_workerStarted)
            return;
        s_stopEvent = CreateEventW(nullptr, TRUE, FALSE, nullptr);
        s_wakeEvent = CreateEventW(nullptr, FALSE, FALSE, nullptr);
        if (!s_stopEvent || !s_wakeEvent)
            return;
        s_workerStarted = true;
        stopEvt = s_stopEvent;
        wakeEvt = s_wakeEvent;
    }
    if (!workers::StartWorker("crack_ach_watcher",
                              [stopEvt, wakeEvt](std::atomic<bool>& stop) { WatcherLoop(stop, stopEvt, wakeEvt); })) {
        std::lock_guard<std::mutex> lock(s_watchMutex);
        s_workerStarted = false;
    }
}

} // namespace

DetectResult DetectCrackInDir(const char* exePath, const char* workDir) {
    DetectResult result;
    std::vector<std::filesystem::path> dirs;
    if (exePath && *exePath) {
        const std::filesystem::path p = winfile::ToPath(exePath);
        if (p.has_parent_path())
            dirs.push_back(p.parent_path());
    }
    if (workDir && *workDir) {
        const std::filesystem::path w = winfile::ToPath(workDir);
        if (dirs.empty() || dirs[0] != w)
            dirs.push_back(w);
    }
    if (dirs.empty())
        return result;

    result.inspectedDir = strings::Narrow(dirs[0].wstring());

    std::vector<std::string> presentNames;
    bool foundSteamApi = false;
    bool valveVersioned = true;

    for (const auto& dir : dirs) {
        std::error_code ec;
        if (!std::filesystem::is_directory(dir, ec))
            continue;
        for (const auto& entry : std::filesystem::directory_iterator(dir, ec)) {
            if (ec)
                break;
            const std::wstring wname = entry.path().filename().wstring();
            const std::string name = strings::Narrow(wname);
            if (!name.empty())
                presentNames.push_back(name);
            if (!foundSteamApi &&
                (_wcsicmp(wname.c_str(), L"steam_api64.dll") == 0 || _wcsicmp(wname.c_str(), L"steam_api.dll") == 0)) {
                foundSteamApi = true;
                valveVersioned = HasValveCompanyVersion(entry.path().wstring());
            }
        }
    }

    result.valveDll = valveVersioned;
    result.kind = achieve::emu::ClassifyCrackMarkers(presentNames, valveVersioned);
    return result;
}

void OnGameLaunched(std::uint32_t appId, achieve::emu::CrackKind kind, const std::string& gameDir) {
    if (appId == 0u || kind == achieve::emu::CrackKind::None)
        return;

    EnsureWatcherStarted();
    {
        std::lock_guard<std::mutex> lock(s_watchMutex);
        s_activeAppId = appId;
        s_activeGameDir = gameDir;
    }
    if (s_wakeEvent)
        SetEvent(s_wakeEvent);

    // Pre-warm CUserStats so schema + stats are resident in Steam's RAM before
    // the first live achievement toast fires.
    workers::Submit([appId] { hooks::WarmClientUserStatsForApp(appId); });

    AC_LOG_INFO(kModule, "App %u: Level 2 emulator watcher armed (kind=%s, dir='%s').", appId,
                achieve::emu::CrackKindName(kind), gameDir.c_str());
}

void OnSessionEnded(std::uint32_t appId) {
    std::uint32_t prevApp = 0;
    std::string prevDir;
    {
        std::lock_guard<std::mutex> lock(s_watchMutex);
        prevApp = s_activeAppId;
        prevDir = s_activeGameDir;
        s_activeAppId = 0;
        s_activeGameDir.clear();
    }
    const std::uint32_t target = (appId != 0u) ? appId : prevApp;
    if (target == 0u)
        return;

    // One delayed final scan (+2 s) in case the emulator flushed on process exit.
    workers::Submit([target, dir = std::move(prevDir)] {
        Sleep(2000);
        ScanAppFiles(target, dir, "level2_session_end", /*forceRead=*/true);
    });
}

void ScanStartupForManagedApps() {
    workers::Submit([] {
        const auto apps = luadata::LibraryAppIds();
        if (apps.empty())
            return;
        AC_LOG_DEBUG(kModule, "Startup retroactive emulator achievement scan across %zu managed app(s).", apps.size());
        for (const steam::AppId appId : apps) {
            ScanAppFiles(appId, {}, "level2_startup", /*forceRead=*/false);
        }
    });
}

void Shutdown() {
    std::lock_guard<std::mutex> lock(s_watchMutex);
    s_activeAppId = 0;
    if (s_stopEvent)
        SetEvent(s_stopEvent);
}

} // namespace ac::hooks::CrackAchievementWatcher
