#include "pch.h"
#include "SteamUserStatsHook.h"

#include <MinHook.h>

#include <atomic>
#include <cstdint>
#include <ctime>
#include <deque>
#include <mutex>
#include <string>

#include "../log/PayloadLog.h"
#include "core/PayloadConfig.h"
#include "hooks/wire/CrackAchievementPolicy.h"

namespace ac::achievehook {
namespace {

constexpr std::size_t kMaxQueuedEvents = 256u;

std::atomic<bool> s_installed{false};
std::atomic<std::uint32_t> s_appId{0};
std::atomic<void*> s_hookedVtable{nullptr};

// Re-entrancy guard: if a flat C export delegates to the C++ vtable method
// (or vice versa), only the outermost hook emits an event.
thread_local bool t_inStatsHook = false;

struct ScopedGuard {
    bool active = false;
    ScopedGuard() {
        if (!t_inStatsHook) {
            t_inStatsHook = true;
            active = true;
        }
    }
    ~ScopedGuard() {
        if (active)
            t_inStatsHook = false;
    }
};

// Non-blocking pipe sender queue (private payload micro-state).
std::mutex s_queueMutex;
std::deque<std::string> s_queue;
HANDLE s_wakeEvent = nullptr;
HANDLE s_stopEvent = nullptr;
std::atomic<bool> s_senderStarted{false};

void EnqueueLine(std::string line) {
    if (line.empty())
        return;
    {
        std::lock_guard<std::mutex> lock(s_queueMutex);
        if (s_queue.size() >= kMaxQueuedEvents)
            s_queue.pop_front();
        s_queue.push_back(std::move(line));
    }
    if (s_wakeEvent)
        SetEvent(s_wakeEvent);
}

bool SendBatchToPipe(const std::string& batch) {
    HANDLE pipe =
        CreateFileW(ac::payloadcfg::kAchievementPipeName, GENERIC_WRITE, 0, nullptr, OPEN_EXISTING, 0, nullptr);
    if (pipe == INVALID_HANDLE_VALUE) {
        if (GetLastError() == ERROR_PIPE_BUSY) {
            if (WaitNamedPipeW(ac::payloadcfg::kAchievementPipeName, 500)) {
                pipe = CreateFileW(ac::payloadcfg::kAchievementPipeName, GENERIC_WRITE, 0, nullptr, OPEN_EXISTING, 0,
                                   nullptr);
            }
        }
    }
    if (pipe == INVALID_HANDLE_VALUE)
        return false;

    DWORD written = 0;
    const BOOL ok = WriteFile(pipe, batch.data(), static_cast<DWORD>(batch.size()), &written, nullptr);
    FlushFileBuffers(pipe);
    CloseHandle(pipe);
    return ok != FALSE && written == batch.size();
}

DWORD WINAPI SenderThreadMain(LPVOID) {
    HANDLE waits[2] = {s_stopEvent, s_wakeEvent};
    for (;;) {
        const DWORD w = WaitForMultipleObjects(2, waits, FALSE, INFINITE);
        if (w == WAIT_OBJECT_0)
            break;

        std::string batch;
        {
            std::lock_guard<std::mutex> lock(s_queueMutex);
            while (!s_queue.empty()) {
                batch += s_queue.front();
                s_queue.pop_front();
            }
        }
        if (batch.empty())
            continue;

        if (!SendBatchToPipe(batch)) {
            // Brief retry if AetherCore's pipe instance was recycling.
            if (WaitForSingleObject(s_stopEvent, 150) == WAIT_OBJECT_0)
                break;
            if (!SendBatchToPipe(batch)) {
                payloadlog::Write(
                    "AchieveHook: failed to send batch to AetherCore pipe (Level 2 watcher remains active).");
            }
        }
    }
    return 0;
}

void EnsureSenderThread() {
    bool expected = false;
    if (!s_senderStarted.compare_exchange_strong(expected, true))
        return;
    s_wakeEvent = CreateEventW(nullptr, FALSE, FALSE, nullptr);
    s_stopEvent = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    if (HANDLE h = CreateThread(nullptr, 0, SenderThreadMain, nullptr, 0, nullptr)) {
        CloseHandle(h);
    }
}

void EmitAchievement(const char* apiName) {
    if (!apiName || !*apiName)
        return;
    const std::uint32_t appId = s_appId.load(std::memory_order_acquire);
    const auto now = static_cast<std::uint32_t>(std::time(nullptr));
    const std::string msg = ac::achieve::crack::FormatAchievementMsg(appId, now, apiName);
    if (!msg.empty()) {
        payloadlog::Write(std::string("AchieveHook: SetAchievement('") + apiName + "') accepted -> forwarding.");
        EnqueueLine(msg);
    }
}

void EmitStatInt(const char* statName, std::int32_t value) {
    if (!statName || !*statName)
        return;
    const std::uint32_t appId = s_appId.load(std::memory_order_acquire);
    const std::string msg = ac::achieve::crack::FormatStatIntMsg(appId, value, statName);
    if (!msg.empty())
        EnqueueLine(msg);
}

void EmitStatFloat(const char* statName, float value) {
    if (!statName || !*statName)
        return;
    const std::uint32_t appId = s_appId.load(std::memory_order_acquire);
    const std::string msg = ac::achieve::crack::FormatStatFloatMsg(appId, value, statName);
    if (!msg.empty())
        EnqueueLine(msg);
}

void EmitStore() {
    const std::uint32_t appId = s_appId.load(std::memory_order_acquire);
    const std::string msg = ac::achieve::crack::FormatStoreMsg(appId);
    if (!msg.empty())
        EnqueueLine(msg);
}

// ---- Flat C API trampolines & hooks ---------------------------------------
using FlatSetAch_t = bool (*)(void*, const char*);
using FlatSetStatI_t = bool (*)(void*, const char*, std::int32_t);
using FlatSetStatF_t = bool (*)(void*, const char*, float);
using FlatStore_t = bool (*)(void*);

FlatSetAch_t o_flatSetAch = nullptr;
FlatSetStatI_t o_flatSetStatI = nullptr;
FlatSetStatF_t o_flatSetStatF = nullptr;
FlatStore_t o_flatStore = nullptr;

bool hkFlatSetAch(void* self, const char* pchName) {
    ScopedGuard guard;
    const bool ok = o_flatSetAch(self, pchName);
    if (ok && guard.active)
        EmitAchievement(pchName);
    return ok;
}

bool hkFlatSetStatI(void* self, const char* pchName, std::int32_t nData) {
    ScopedGuard guard;
    const bool ok = o_flatSetStatI(self, pchName, nData);
    if (ok && guard.active)
        EmitStatInt(pchName, nData);
    return ok;
}

bool hkFlatSetStatF(void* self, const char* pchName, float fData) {
    ScopedGuard guard;
    const bool ok = o_flatSetStatF(self, pchName, fData);
    if (ok && guard.active)
        EmitStatFloat(pchName, fData);
    return ok;
}

bool hkFlatStore(void* self) {
    ScopedGuard guard;
    const bool ok = o_flatStore(self);
    if (ok && guard.active)
        EmitStore();
    return ok;
}

// ---- C++ ISteamUserStats vtable trampolines & hooks -----------------------
using VSetAch_t = bool(__fastcall*)(void*, const char*);
using VSetStatI_t = bool(__fastcall*)(void*, const char*, std::int32_t);
using VSetStatF_t = bool(__fastcall*)(void*, const char*, float);
using VStore_t = bool(__fastcall*)(void*);

VSetAch_t o_vSetAch = nullptr;
VSetStatI_t o_vSetStatI = nullptr;
VSetStatF_t o_vSetStatF = nullptr;
VStore_t o_vStore = nullptr;

bool __fastcall hkVSetAch(void* self, const char* pchName) {
    ScopedGuard guard;
    const bool ok = o_vSetAch(self, pchName);
    if (ok && guard.active)
        EmitAchievement(pchName);
    return ok;
}

bool __fastcall hkVSetStatI(void* self, const char* pchName, std::int32_t nData) {
    ScopedGuard guard;
    const bool ok = o_vSetStatI(self, pchName, nData);
    if (ok && guard.active)
        EmitStatInt(pchName, nData);
    return ok;
}

bool __fastcall hkVSetStatF(void* self, const char* pchName, float fData) {
    ScopedGuard guard;
    const bool ok = o_vSetStatF(self, pchName, fData);
    if (ok && guard.active)
        EmitStatFloat(pchName, fData);
    return ok;
}

bool __fastcall hkVStore(void* self) {
    ScopedGuard guard;
    const bool ok = o_vStore(self);
    if (ok && guard.active)
        EmitStore();
    return ok;
}

// Steamworks SDK ISteamUserStats vtable layout:
//   v011 / v012: [3] SetStat(int32), [4] SetStat(float), [7] SetAchievement, [10] StoreStats
//   v013 (RequestCurrentStats removed): [2] SetStat(int32), [3] SetStat(float), [6] SetAchievement, [9] StoreStats
void HookStatsVtableIfNeeded(void* statsIface, bool isV013) {
    if (!statsIface)
        return;
    void** vtbl = *reinterpret_cast<void***>(statsIface);
    if (!vtbl)
        return;
    void* expected = nullptr;
    if (!s_hookedVtable.compare_exchange_strong(expected, static_cast<void*>(vtbl)))
        return;

    const int idxStatI = isV013 ? 2 : 3;
    const int idxStatF = isV013 ? 3 : 4;
    const int idxSetAch = isV013 ? 6 : 7;
    const int idxStore = isV013 ? 9 : 10;

    int hooked = 0;
    if (vtbl[idxSetAch] && MH_CreateHook(vtbl[idxSetAch], reinterpret_cast<void*>(hkVSetAch),
                                         reinterpret_cast<void**>(&o_vSetAch)) == MH_OK) {
        MH_EnableHook(vtbl[idxSetAch]);
        ++hooked;
    }
    if (vtbl[idxStatI] && MH_CreateHook(vtbl[idxStatI], reinterpret_cast<void*>(hkVSetStatI),
                                        reinterpret_cast<void**>(&o_vSetStatI)) == MH_OK) {
        MH_EnableHook(vtbl[idxStatI]);
        ++hooked;
    }
    if (vtbl[idxStatF] && MH_CreateHook(vtbl[idxStatF], reinterpret_cast<void*>(hkVSetStatF),
                                        reinterpret_cast<void**>(&o_vSetStatF)) == MH_OK) {
        MH_EnableHook(vtbl[idxStatF]);
        ++hooked;
    }
    if (vtbl[idxStore] && MH_CreateHook(vtbl[idxStore], reinterpret_cast<void*>(hkVStore),
                                        reinterpret_cast<void**>(&o_vStore)) == MH_OK) {
        MH_EnableHook(vtbl[idxStore]);
        ++hooked;
    }
    payloadlog::Write("AchieveHook: installed " + std::to_string(hooked) +
                      " ISteamUserStats vtable hook(s) (layout=" + (isV013 ? "v013" : "v011/v012") + ").");
}

// ---- Accessor hooks so we capture ISteamUserStats* on first call ----------
using Accessor_t = void* (*)();
Accessor_t o_v011 = nullptr;
Accessor_t o_v012 = nullptr;
Accessor_t o_v013 = nullptr;
Accessor_t o_legacy = nullptr;
std::atomic<bool> s_legacyIsV013{false};

void* hkV011() {
    void* p = o_v011();
    HookStatsVtableIfNeeded(p, false);
    return p;
}
void* hkV012() {
    void* p = o_v012();
    HookStatsVtableIfNeeded(p, false);
    return p;
}
void* hkV013() {
    void* p = o_v013();
    HookStatsVtableIfNeeded(p, true);
    return p;
}
void* hkLegacy() {
    void* p = o_legacy();
    HookStatsVtableIfNeeded(p, s_legacyIsV013.load(std::memory_order_acquire));
    return p;
}

template <class Fn> bool HookExport(HMODULE mod, const char* name, void* detour, Fn& orig) {
    void* target = reinterpret_cast<void*>(GetProcAddress(mod, name));
    if (!target)
        return false;
    if (MH_CreateHook(target, detour, reinterpret_cast<void**>(&orig)) != MH_OK)
        return false;
    return MH_EnableHook(target) == MH_OK;
}

} // namespace

bool InstallOn(HMODULE steamApiModule, std::uint32_t appId) {
    if (!steamApiModule)
        return false;
    bool expected = false;
    if (!s_installed.compare_exchange_strong(expected, true))
        return true;

    s_appId.store(appId, std::memory_order_release);
    EnsureSenderThread();

    const auto init = MH_Initialize();
    if (init != MH_OK && init != MH_ERROR_ALREADY_INITIALIZED) {
        payloadlog::Write(std::string("AchieveHook: MH_Initialize failed: ") + MH_StatusToString(init));
        return false;
    }

    int flatCount = 0;
    if (HookExport(steamApiModule, "SteamAPI_ISteamUserStats_SetAchievement", reinterpret_cast<void*>(hkFlatSetAch),
                   o_flatSetAch))
        ++flatCount;
    if (HookExport(steamApiModule, "SteamAPI_ISteamUserStats_SetStatInt32", reinterpret_cast<void*>(hkFlatSetStatI),
                   o_flatSetStatI))
        ++flatCount;
    if (HookExport(steamApiModule, "SteamAPI_ISteamUserStats_SetStatFloat", reinterpret_cast<void*>(hkFlatSetStatF),
                   o_flatSetStatF))
        ++flatCount;
    if (HookExport(steamApiModule, "SteamAPI_ISteamUserStats_StoreStats", reinterpret_cast<void*>(hkFlatStore),
                   o_flatStore))
        ++flatCount;

    const bool hasV013 = GetProcAddress(steamApiModule, "SteamAPI_SteamUserStats_v013") != nullptr;
    const bool hasV012 = GetProcAddress(steamApiModule, "SteamAPI_SteamUserStats_v012") != nullptr;
    s_legacyIsV013.store(hasV013 && !hasV012, std::memory_order_release);

    int accCount = 0;
    if (HookExport(steamApiModule, "SteamAPI_SteamUserStats_v011", reinterpret_cast<void*>(hkV011), o_v011))
        ++accCount;
    if (HookExport(steamApiModule, "SteamAPI_SteamUserStats_v012", reinterpret_cast<void*>(hkV012), o_v012))
        ++accCount;
    if (HookExport(steamApiModule, "SteamAPI_SteamUserStats_v013", reinterpret_cast<void*>(hkV013), o_v013))
        ++accCount;
    if (HookExport(steamApiModule, "SteamUserStats", reinterpret_cast<void*>(hkLegacy), o_legacy))
        ++accCount;

    payloadlog::Write("AchieveHook: armed on steam_api64.dll for appId=" + std::to_string(appId) + " (flat_hooks=" +
                      std::to_string(flatCount) + " accessor_hooks=" + std::to_string(accCount) + ").");
    return true;
}

void SignalStop() {
    if (s_stopEvent)
        SetEvent(s_stopEvent);
}

} // namespace ac::achievehook
