#include "pch.h"
#include "scripting/DirWatch.h"

#include <algorithm>
#include <atomic>
#include <cstdint>
#include <cstring>
#include <filesystem>
#include <string>
#include <string_view>
#include <system_error>
#include <thread>
#include <unordered_map>
#include <unordered_set>
#include <vector>

#include "core/AetherCoreState.h"
#include "core/Constants.h"
#include "core/Logger.h"
#include "core/Settings.h"
#include "scripting/WatchDispatcher.h"
#include "utils/Strings.h"
#include "utils/WinFile.h"

namespace fs = std::filesystem;

namespace ac::dirwatch {
namespace {

constexpr const char* kModule = "DirWatch";
// Sizing lives in core/Constants.h (single tunable file); aliases keep call
// sites short without re-declaring values.
constexpr DWORD kBufferBytes = constants::kDirWatchBufferBytes;
constexpr DWORD kDebounceMs = constants::kDirWatchDebounceMs;

// Module-owned lifecycle service. This is intentionally not in AetherCoreState:
// it is the private thread/control block for the directory watcher. Lua data
// mutated by the watcher lives in g_state.lua and is protected by LuaData.
struct WatcherService {
    std::atomic<bool> running{false};
    std::thread thread;
    std::vector<std::string> luaDirs;
    std::vector<std::string> acfDirs;
};
// Immortal holder on purpose (same pattern as Logger, StatusWriter and
// Workers): the DLL is pinned via PinSelf, so normal Steam ExitProcess runs
// CRT atexit without calling Stop(). Destroying a joinable std::thread there
// would invoke std::terminate() and stall Steam exit under WER.
WatcherService& Watch() {
    static auto* watch = new WatcherService();
    return *watch;
}

// Native path in, UTF-8 narrow out (path::string would decode via the ANSI
// codepage). All watch bookkeeping (knownFiles, change maps) is UTF-8;
// winfile::ToPath converts back at each filesystem boundary.
std::string NormalizedPath(const fs::path& path) {
    return ac::strings::Narrow(path.lexically_normal().make_preferred().wstring());
}

enum class SlotKind {
    Lua,
    AppManifest,
    WorkshopManifest,
};

struct Slot {
    std::string path;
    SlotKind kind = SlotKind::Lua;
    HANDLE dir = INVALID_HANDLE_VALUE;
    HANDLE event = nullptr;
    OVERLAPPED ov{};
    std::vector<std::uint8_t> buffer = std::vector<std::uint8_t>(kBufferBytes);
    std::unordered_set<std::string> knownFiles{};

    bool Open() {
        event = CreateEventA(nullptr, FALSE, FALSE, nullptr);
        if (!event)
            return false;
        ov = {};
        ov.hEvent = event;
        // UTF-8 in, *W at the boundary (Slot::path is UTF-8 narrow).
        const std::wstring wide = ac::strings::Widen(path);
        if (wide.empty()) {
            CloseHandle(event);
            event = nullptr;
            return false;
        }
        dir = CreateFileW(wide.c_str(), FILE_LIST_DIRECTORY, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                          nullptr, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED, nullptr);
        if (dir == INVALID_HANDLE_VALUE) {
            CloseHandle(event);
            event = nullptr;
            return false;
        }
        return Arm();
    }

    bool Arm() {
        DWORD n = 0;
        BOOL ok = ReadDirectoryChangesW(dir, buffer.data(), kBufferBytes, FALSE,
                                        FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE, &n, &ov, nullptr);
        return ok || GetLastError() == ERROR_IO_PENDING;
    }

    bool AcceptName(const fs::path& name) const {
        switch (kind) {
        case SlotKind::Lua:
            return dispatch::IsLuaPath(name);
        case SlotKind::AppManifest:
            return dispatch::IsAppManifestPath(name);
        case SlotKind::WorkshopManifest:
            return dispatch::IsWorkshopManifestPath(name);
        }
        return false;
    }

    bool Harvest(std::unordered_map<std::string, DWORD>& acc, std::vector<std::string>& order, bool& overflowed) {
        overflowed = false;
        DWORD n = 0;
        if (!GetOverlappedResult(dir, &ov, &n, FALSE)) {
            // Pending I/O is idle, not overflow: the directory simply had no
            // changes since Arm. Re-arming here would cancel the in-flight
            // notification and spin FullRescan on every quiet poll.
            if (GetLastError() == ERROR_IO_INCOMPLETE)
                return true;
            overflowed = true;
            Arm();
            return true;
        }
        if (n == 0) {
            overflowed = true;
            Arm();
            return true;
        }
        // Strict walk: every record must fit in the n bytes returned, offsets
        // must stay inside the buffer, and the name length must be sane.
        // Anything else is treated as overflow (FullRescan) rather than
        // trusting a corrupt notification. memcpy-out avoids unaligned reads:
        // the vector storage is only 1-byte aligned.
        const std::uint8_t* const base = buffer.data();
        const std::uint8_t* const end = base + n;
        std::uint32_t offset = 0;
        while (offset < n) {
            if (n - offset < sizeof(FILE_NOTIFY_INFORMATION)) {
                overflowed = true;
                break;
            }
            DWORD action = 0, nextOffset = 0, nameLen = 0;
            std::memcpy(&action, base + offset + offsetof(FILE_NOTIFY_INFORMATION, Action), sizeof(action));
            std::memcpy(&nextOffset, base + offset + offsetof(FILE_NOTIFY_INFORMATION, NextEntryOffset),
                        sizeof(nextOffset));
            std::memcpy(&nameLen, base + offset + offsetof(FILE_NOTIFY_INFORMATION, FileNameLength), sizeof(nameLen));
            const std::uint8_t* namePtr = base + offset + offsetof(FILE_NOTIFY_INFORMATION, FileName);
            if (nameLen % sizeof(wchar_t) != 0 || namePtr + nameLen > end) {
                overflowed = true;
                break;
            }
            // nextOffset is relative to the current record: it must advance
            // and stay inside the returned bytes (overflow-safe comparison).
            if (nextOffset != 0 && (nextOffset % sizeof(DWORD) != 0 || nextOffset >= n - offset)) {
                overflowed = true;
                break;
            }
            if (action == FILE_ACTION_ADDED || action == FILE_ACTION_MODIFIED || action == FILE_ACTION_REMOVED ||
                action == FILE_ACTION_RENAMED_NEW_NAME || action == FILE_ACTION_RENAMED_OLD_NAME) {
                std::wstring_view wname(reinterpret_cast<const wchar_t*>(namePtr), nameLen / sizeof(wchar_t));
                const std::string name = strings::Narrow(wname);
                if (name.empty()) {
                    AC_LOG_WARN(kModule, "Could not convert changed filename to UTF-8.");
                } else if (AcceptName(winfile::ToPath(name))) {
                    // Relative notification names may include subdirectories
                    // (recursive Lua watch): join, never strip to filename.
                    const std::string full = NormalizedPath(winfile::ToPath(path) / winfile::ToPath(name));
                    if (!acc.count(full))
                        order.push_back(full);
                    acc[full] = action;
                    if (action == FILE_ACTION_REMOVED || action == FILE_ACTION_RENAMED_OLD_NAME) {
                        knownFiles.erase(full);
                    } else {
                        knownFiles.insert(full);
                    }
                }
            }
            if (nextOffset == 0)
                break;
            offset += nextOffset;
        }
        if (overflowed)
            AC_LOG_WARN(kModule, "Notification bounds check failed; falling back to full rescan.");
        return Arm();
    }

    void Close() {
        if (dir != INVALID_HANDLE_VALUE) {
            CloseHandle(dir);
            dir = INVALID_HANDLE_VALUE;
        }
        if (event) {
            CloseHandle(event);
            event = nullptr;
        }
    }
};

std::unordered_set<std::string> EnumerateWatchedFiles(const Slot& slot) {
    std::unordered_set<std::string> out;
    std::error_code ec;
    if (slot.kind == SlotKind::AppManifest) {
        for (const auto& entry : fs::directory_iterator(winfile::ToPath(slot.path), ec)) {
            if (ec)
                break;
            if (entry.is_regular_file(ec) && !ec && dispatch::IsAppManifestPath(entry.path())) {
                out.insert(NormalizedPath(entry.path()));
            }
        }
    } else if (slot.kind == SlotKind::WorkshopManifest) {
        for (const auto& entry : fs::directory_iterator(winfile::ToPath(slot.path), ec)) {
            if (ec)
                break;
            if (entry.is_regular_file(ec) && !ec && dispatch::IsWorkshopManifestPath(entry.path())) {
                out.insert(NormalizedPath(entry.path()));
            }
        }
    } else {
        for (const auto& entry : fs::recursive_directory_iterator(winfile::ToPath(slot.path), ec)) {
            if (ec)
                break;
            if (entry.is_regular_file(ec) && !ec && dispatch::IsLuaPath(entry.path())) {
                out.insert(NormalizedPath(entry.path()));
            }
        }
    }
    return out;
}

void FullRescan(Slot& slot, std::unordered_map<std::string, DWORD>& acc, std::vector<std::string>& order) {
    AC_LOG_WARN(kModule, "Buffer overflow in '%s'; performing full rescan.", slot.path.c_str());
    diag::Record("dirwatch_overflow", slot.path);

    const std::unordered_set<std::string> current = EnumerateWatchedFiles(slot);
    for (const std::string& path : current) {
        if (!acc.count(path))
            order.push_back(path);
        acc[path] = FILE_ACTION_ADDED;
    }
    for (const std::string& oldPath : slot.knownFiles) {
        if (!current.count(oldPath)) {
            if (!acc.count(oldPath))
                order.push_back(oldPath);
            acc[oldPath] = FILE_ACTION_REMOVED;
        }
    }
    slot.knownFiles = current;
}

void Run() {
    auto& watch = Watch();
    AC_LOG_INFO(kModule, "Configuration polling active (1 s); invalid edits retain last good settings.");
    std::vector<Slot> slots;
    slots.reserve(watch.luaDirs.size() + watch.acfDirs.size() * 2);
    for (const std::string& dir : watch.luaDirs)
        slots.push_back(Slot{.path = dir, .kind = SlotKind::Lua});
    for (const std::string& dir : watch.acfDirs) {
        slots.push_back(Slot{.path = dir, .kind = SlotKind::AppManifest});
        slots.push_back(
            Slot{.path = NormalizedPath(winfile::ToPath(dir) / "workshop"), .kind = SlotKind::WorkshopManifest});
    }

    std::vector<HANDLE> events;
    std::vector<std::size_t> eventSlots;
    for (std::size_t i = 0; i < slots.size(); ++i) {
        if (slots[i].Open()) {
            slots[i].knownFiles = EnumerateWatchedFiles(slots[i]);
            events.push_back(slots[i].event);
            eventSlots.push_back(i);
            const char* kindLabel = "Lua files";
            if (slots[i].kind == SlotKind::AppManifest)
                kindLabel = "Steam app manifests";
            else if (slots[i].kind == SlotKind::WorkshopManifest)
                kindLabel = "Steam workshop manifests";
            AC_LOG_INFO(kModule, "Watching '%s' (%s).", slots[i].path.c_str(), kindLabel);
            if (slots[i].kind == SlotKind::WorkshopManifest) {
                for (const std::string& file : slots[i].knownFiles) {
                    dispatch::PrefetchWorkshopAcf(file);
                }
            }
        }
    }
    if (events.empty()) {
        AC_LOG_WARN(kModule, "No directories could be watched; configuration polling remains active.");
    }

    // Win32 caps the wait at MAXIMUM_WAIT_OBJECTS handles.
    if (events.size() > MAXIMUM_WAIT_OBJECTS) {
        AC_LOG_WARN(kModule, "DirWatch truncated %zu watched handles to MAXIMUM_WAIT_OBJECTS (%u).", events.size(),
                    static_cast<unsigned>(MAXIMUM_WAIT_OBJECTS));
    }
    const DWORD count = static_cast<DWORD>(std::min<std::size_t>(events.size(), MAXIMUM_WAIT_OBJECTS));

    while (watch.running.load() && !g_state.shuttingDown.load()) {
        const auto previousSettings = Settings::Snapshot();
        Settings::ReloadIfModified(g_state.configPath);
        const auto currentSettings = Settings::Snapshot();
        dispatch::OnSettingsReloaded(previousSettings, currentSettings);
        if (count == 0) {
            Sleep(1000);
            continue;
        }
        const DWORD wr = WaitForMultipleObjects(count, events.data(), FALSE, 1000);
        if (!watch.running.load())
            break;
        if (wr < WAIT_OBJECT_0 || wr >= WAIT_OBJECT_0 + count)
            continue;

        std::unordered_map<std::string, DWORD> acc;
        std::vector<std::string> order;
        bool overflowed = false;
        Slot& first = slots[eventSlots[wr - WAIT_OBJECT_0]];
        first.Harvest(acc, order, overflowed);
        if (overflowed)
            FullRescan(first, acc, order);

        // Debounce: keep draining until a quiet window elapses.
        const auto debounceDeadline = GetTickCount64() + 1000;
        while (watch.running.load() && !g_state.shuttingDown.load() && GetTickCount64() < debounceDeadline) {
            const DWORD dr = WaitForMultipleObjects(count, events.data(), FALSE, kDebounceMs);
            if (!watch.running.load() || dr < WAIT_OBJECT_0 || dr >= WAIT_OBJECT_0 + count)
                break;
            bool ovf = false;
            Slot& next = slots[eventSlots[dr - WAIT_OBJECT_0]];
            next.Harvest(acc, order, ovf);
            if (ovf)
                FullRescan(next, acc, order);
        }
        dispatch::ApplyChanges(acc, order);
    }

    for (auto& slot : slots)
        slot.Close();
    AC_LOG_INFO(kModule, "Stopped.");
}

std::string NormalizeDirectory(const std::string& directory) {
    try {
        return winfile::ToPath(directory).lexically_normal().make_preferred().string();
    } catch (...) {
        return directory;
    }
}

} // namespace

void Start(const std::vector<std::string>& directories) { Start(directories, {}); }

void Start(const std::vector<std::string>& directories, const std::vector<std::string>& acfDirectories) {
    auto& watch = Watch();
    if (watch.running.exchange(true)) {
        AC_LOG_WARN(kModule, "Already running.");
        return;
    }
    watch.luaDirs.clear();
    watch.acfDirs.clear();
    for (const std::string& directory : directories) {
        watch.luaDirs.push_back(NormalizeDirectory(directory));
    }
    for (const std::string& directory : acfDirectories) {
        watch.acfDirs.push_back(NormalizeDirectory(directory));
    }
    watch.thread = std::thread(Run);
}

void Stop() {
    auto& watch = Watch();
    if (!watch.running.exchange(false))
        return;
    if (watch.thread.joinable())
        watch.thread.join();
}

} // namespace ac::dirwatch
