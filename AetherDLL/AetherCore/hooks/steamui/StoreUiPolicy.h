#pragma once

#include <cstdint>
#include <optional>
#include <string>
#include <string_view>
#include <unordered_map>

#include "hooks/steamui/CdpDiscovery.h"

namespace ac::steamui::store {

enum class ButtonState : int {
    Idle = 0,
    Adding = 1,
    Added = 2,
    Failed = 3,
};

enum class AddAction : int {
    InvalidAppId = 0,
    StartJob = 1,
    AlreadyAdded = 2,
    AlreadyAdding = 3,
};

struct AppUiSnapshot {
    std::uint32_t appId = 0;
    ButtonState state = ButtonState::Idle;
    std::string source;
    std::string message;
};

struct AddRequestDecision {
    AddAction action = AddAction::InvalidAppId;
    std::uint64_t generation = 0;
    AppUiSnapshot snapshot;
};

struct SidecarLaunchPlan {
    bool shouldLaunch = false;
    std::string exePath;
    std::string commandLine;
};

struct SidecarEvent {
    bool isDone = false;
    bool ok = false;
    std::uint32_t appId = 0;
    std::string phase;
    std::string source;
    std::string message;
};

enum class BindingOp : int {
    Unknown = 0,
    Status = 1,
    Add = 2,
};

struct BindingRequest {
    BindingOp op = BindingOp::Unknown;
    std::uint32_t appId = 0;
};

inline const char* ButtonLabel(ButtonState state) {
    switch (state) {
    case ButtonState::Adding:
        return "Adding...";
    case ButtonState::Added:
        return "Added";
    case ButtonState::Idle:
    case ButtonState::Failed:
    default:
        return "Add";
    }
}

inline const char* ButtonStateName(ButtonState state) {
    switch (state) {
    case ButtonState::Adding:
        return "adding";
    case ButtonState::Added:
        return "added";
    case ButtonState::Failed:
        return "failed";
    case ButtonState::Idle:
    default:
        return "idle";
    }
}

// Explicit per-AppID state machine for the Steam Store button and sidecar add
// jobs. Callers serialize access under a mutex.
//
// Invariants:
// - An in-flight `Adding` job is never overwritten by a stale `inLibrary=false`
//   status query.
// - Duplicate `RequestAdd` calls for an `Adding` app return `AlreadyAdding`
//   without spawning a second sidecar.
// - Monotonic `generation` tokens prevent a late/stale completion from
//   clobbering a newer retry.
class StoreAddStateMachine {
  public:
    AppUiSnapshot QueryStatus(std::uint32_t appId, bool inLibrary) {
        if (appId == 0) {
            return {};
        }
        auto it = entries_.find(appId);
        if (it != entries_.end() && it->second.state == ButtonState::Adding) {
            return ToSnapshot(appId, it->second);
        }
        if (inLibrary) {
            if (it != entries_.end() && it->second.state == ButtonState::Failed) {
                entries_.erase(it);
            }
            AppUiSnapshot snap;
            snap.appId = appId;
            snap.state = ButtonState::Added;
            return snap;
        }
        if (it != entries_.end()) {
            if (it->second.state == ButtonState::Added) {
                entries_.erase(it);
                AppUiSnapshot snap;
                snap.appId = appId;
                snap.state = ButtonState::Idle;
                return snap;
            }
            return ToSnapshot(appId, it->second);
        }
        AppUiSnapshot snap;
        snap.appId = appId;
        snap.state = ButtonState::Idle;
        return snap;
    }

    template <typename Pred> void ReconcileLibrary(Pred&& isInLibrary) {
        for (auto it = entries_.begin(); it != entries_.end();) {
            if (it->second.state == ButtonState::Added && !isInLibrary(it->first)) {
                it = entries_.erase(it);
            } else {
                ++it;
            }
        }
    }

    AddRequestDecision RequestAdd(std::uint32_t appId, bool inLibrary) {
        AddRequestDecision out;
        if (appId == 0) {
            out.action = AddAction::InvalidAppId;
            return out;
        }
        if (inLibrary) {
            entries_.erase(appId);
            out.action = AddAction::AlreadyAdded;
            out.snapshot.appId = appId;
            out.snapshot.state = ButtonState::Added;
            return out;
        }
        auto it = entries_.find(appId);
        if (it != entries_.end() && it->second.state == ButtonState::Adding) {
            out.action = AddAction::AlreadyAdding;
            out.generation = it->second.generation;
            out.snapshot = ToSnapshot(appId, it->second);
            return out;
        }
        const std::uint64_t gen = ++nextGeneration_;
        Entry& entry = entries_[appId];
        entry.state = ButtonState::Adding;
        entry.generation = gen;
        entry.source.clear();
        entry.message = "Starting AetherDesk...";

        out.action = AddAction::StartJob;
        out.generation = gen;
        out.snapshot = ToSnapshot(appId, entry);
        return out;
    }

    std::optional<AppUiSnapshot> OnJobProgress(std::uint32_t appId, std::uint64_t generation, std::string_view source,
                                               std::string_view message) {
        auto it = entries_.find(appId);
        if (it == entries_.end() || it->second.state != ButtonState::Adding || it->second.generation != generation) {
            return std::nullopt;
        }
        if (!source.empty()) {
            it->second.source.assign(source);
        }
        if (!message.empty()) {
            it->second.message.assign(message);
        }
        return ToSnapshot(appId, it->second);
    }

    std::optional<AppUiSnapshot> OnJobFinished(std::uint32_t appId, std::uint64_t generation, bool ok,
                                               std::string_view source, std::string_view message) {
        auto it = entries_.find(appId);
        if (it == entries_.end() || it->second.state != ButtonState::Adding || it->second.generation != generation) {
            return std::nullopt;
        }
        if (!source.empty()) {
            it->second.source.assign(source);
        }
        it->second.message.assign(message);
        it->second.state = ok ? ButtonState::Added : ButtonState::Failed;
        return ToSnapshot(appId, it->second);
    }

  private:
    struct Entry {
        ButtonState state = ButtonState::Idle;
        std::uint64_t generation = 0;
        std::string source;
        std::string message;
    };

    static AppUiSnapshot ToSnapshot(std::uint32_t appId, const Entry& entry) {
        AppUiSnapshot snap;
        snap.appId = appId;
        snap.state = entry.state;
        snap.source = entry.source;
        snap.message = entry.message;
        return snap;
    }

    std::uint64_t nextGeneration_ = 0;
    std::unordered_map<std::uint32_t, Entry> entries_;
};

// Resolves `<install_root>\AetherDesk.exe --sidecar-add <appId>` as the
// sibling of `<AetherData>` (same bridge contract as CloudSyncTrigger).
inline SidecarLaunchPlan PlanSidecarAddLaunch(std::uint32_t appId, std::string_view deskDataDir) {
    SidecarLaunchPlan plan;
    if (appId == 0 || deskDataDir.empty()) {
        return plan;
    }

    std::string trimmed(deskDataDir);
    while (!trimmed.empty() && (trimmed.back() == '\\' || trimmed.back() == '/')) {
        trimmed.pop_back();
    }
    const std::size_t sep = trimmed.find_last_of("\\/");
    if (sep == std::string::npos || sep == 0) {
        return plan;
    }

    const std::string installRoot = trimmed.substr(0, sep);
    plan.shouldLaunch = true;
    plan.exePath = installRoot + "\\AetherDesk.exe";
    plan.commandLine = "\"" + plan.exePath + "\" --sidecar-add " + std::to_string(appId);
    return plan;
}

namespace json {

inline std::size_t SkipWs(std::string_view s, std::size_t p) {
    while (p < s.size() && (s[p] == ' ' || s[p] == '\t' || s[p] == '\r' || s[p] == '\n')) {
        ++p;
    }
    return p;
}

inline std::size_t FindKeyValue(std::string_view obj, std::string_view key) {
    const std::string needle = "\"" + std::string(key) + "\"";
    std::size_t pos = 0;
    while ((pos = obj.find(needle, pos)) != std::string_view::npos) {
        std::size_t p = SkipWs(obj, pos + needle.size());
        if (p < obj.size() && obj[p] == ':') {
            return SkipWs(obj, p + 1);
        }
        pos += needle.size();
    }
    return std::string_view::npos;
}

inline bool ReadStringAt(std::string_view s, std::size_t p, std::string& out) {
    if (p >= s.size() || s[p] != '"') {
        return false;
    }
    ++p;
    out.clear();
    while (p < s.size()) {
        const char c = s[p];
        if (c == '"') {
            return true;
        }
        if (c == '\\' && p + 1 < s.size()) {
            const char next = s[p + 1];
            switch (next) {
            case '"':
            case '\\':
            case '/':
                out.push_back(next);
                break;
            case 'n':
                out.push_back('\n');
                break;
            case 'r':
                out.push_back('\r');
                break;
            case 't':
                out.push_back('\t');
                break;
            default:
                out.push_back(next);
                break;
            }
            p += 2;
            continue;
        }
        out.push_back(c);
        ++p;
    }
    return false;
}

inline bool ReadStringField(std::string_view obj, std::string_view key, std::string& out) {
    const std::size_t p = FindKeyValue(obj, key);
    if (p == std::string_view::npos) {
        return false;
    }
    return ReadStringAt(obj, p, out);
}

inline bool ReadUint32Field(std::string_view obj, std::string_view key, std::uint32_t& out) {
    const std::size_t p = FindKeyValue(obj, key);
    if (p == std::string_view::npos || p >= obj.size() || obj[p] < '0' || obj[p] > '9') {
        return false;
    }
    std::uint64_t val = 0;
    std::size_t i = p;
    while (i < obj.size() && obj[i] >= '0' && obj[i] <= '9') {
        val = val * 10u + static_cast<std::uint64_t>(obj[i] - '0');
        if (val > 0xFFFFFFFFull) {
            return false;
        }
        ++i;
    }
    out = static_cast<std::uint32_t>(val);
    return true;
}

inline bool ReadBoolField(std::string_view obj, std::string_view key, bool& out) {
    const std::size_t p = FindKeyValue(obj, key);
    if (p == std::string_view::npos) {
        return false;
    }
    if (obj.substr(p, 4) == "true") {
        out = true;
        return true;
    }
    if (obj.substr(p, 5) == "false") {
        out = false;
        return true;
    }
    return false;
}

inline std::string Escape(std::string_view raw) {
    std::string out;
    out.reserve(raw.size() + 8);
    for (const char c : raw) {
        switch (c) {
        case '"':
            out += "\\\"";
            break;
        case '\\':
            out += "\\\\";
            break;
        case '\n':
            out += "\\n";
            break;
        case '\r':
            out += "\\r";
            break;
        case '\t':
            out += "\\t";
            break;
        default:
            if (static_cast<unsigned char>(c) >= 0x20u) {
                out.push_back(c);
            }
            break;
        }
    }
    return out;
}

} // namespace json

inline bool ParseSidecarEventLine(std::string_view line, SidecarEvent& out) {
    out = SidecarEvent{};
    std::string kind;
    if (!json::ReadStringField(line, "kind", kind)) {
        return false;
    }
    if (kind == "phase") {
        out.isDone = false;
    } else if (kind == "done") {
        out.isDone = true;
        if (!json::ReadBoolField(line, "ok", out.ok)) {
            return false;
        }
    } else {
        return false;
    }
    (void)json::ReadUint32Field(line, "app_id", out.appId);
    (void)json::ReadStringField(line, "phase", out.phase);
    (void)json::ReadStringField(line, "source", out.source);
    (void)json::ReadStringField(line, "message", out.message);
    return true;
}

inline bool ParseBindingRequest(std::string_view payload, BindingRequest& out) {
    out = BindingRequest{};
    std::string op;
    if (!json::ReadStringField(payload, "op", op)) {
        return false;
    }
    if (op == "status") {
        out.op = BindingOp::Status;
    } else if (op == "add") {
        out.op = BindingOp::Add;
    } else {
        return false;
    }
    if (!json::ReadUint32Field(payload, "appId", out.appId) || out.appId == 0) {
        return false;
    }
    return true;
}

inline std::string BuildStoreEventJson(const AppUiSnapshot& snap) {
    return "{\"appId\":" + std::to_string(snap.appId) + ",\"state\":\"" + ButtonStateName(snap.state) +
           "\",\"label\":\"" + ButtonLabel(snap.state) + "\",\"source\":\"" + json::Escape(snap.source) +
           "\",\"message\":\"" + json::Escape(snap.message) + "\"}";
}

// Only attach a CDP session to actual Steam Store app page targets; Steam's
// internal UI windows (SP Shared JS Context, login popups, context menus) must
// never be attached or paused.
inline bool ShouldAttachToStoreTarget(std::string_view type, std::string_view url, bool alreadyTracked) {
    if (alreadyTracked || type != "page") {
        return false;
    }
    return cdp::ExtractStoreAppId(url) != 0;
}

inline bool ShouldResumeWaitingDebugger(std::string_view message) {
    bool waiting = false;
    return json::ReadBoolField(message, "waitingForDebugger", waiting) && waiting;
}

inline bool ParseCdpErrorSummary(std::string_view message, std::string& outError) {
    outError.clear();
    const std::size_t errPos = json::FindKeyValue(message, "error");
    if (errPos == std::string_view::npos || errPos >= message.size() || message[errPos] != '{') {
        return false;
    }
    std::string detail;
    if (json::ReadStringField(message.substr(errPos), "message", detail) && !detail.empty()) {
        outError = detail;
    } else {
        outError = "unknown CDP error";
    }
    return true;
}

} // namespace ac::steamui::store
