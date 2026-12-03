#include "pch.h"
#include "core/DeskBridgeNotice.h"

#include <atomic>
#include <string>

#include "core/Logger.h"
#include "core/Workers.h"
#include "utils/Strings.h"

namespace ac::deskbridge {
namespace {

constexpr const char* kModule = "DeskBridge";

// One notice per process: a late init or a test must not stack a second box.
std::atomic<bool> s_notified{false};

void ShowNotice(const std::string& stalePath) {
    AC_LOG_WARN(kModule, "AetherDesk data folder is gone (%s); showing the startup notice.", stalePath.c_str());
    std::wstring where = strings::Widen(stalePath);
    if (where.empty())
        where = L"(unreadable path)";
    // Ownerless topmost box, same delivery as the beta and Hubcap notices: it
    // lands over Steam even before the main window exists and stays until the
    // player acknowledges it.
    const std::wstring text =
        L"Aether can no longer find its data folder at the last known location:\n\n" + where +
        L"\n\nAetherDesk was moved or renamed after Aether last saw it. Nothing has been recreated there, and no "
        L"backups or configuration are written this session.\n\nTo reconnect Aether:\n  1. Close Steam.\n  2. Open "
        L"AetherDesk once from its new location.\n  3. Start Steam again.";
    ::MessageBoxW(nullptr, text.c_str(), L"Aether - AetherDesk folder moved",
                  MB_OK | MB_ICONWARNING | MB_SETFOREGROUND | MB_TOPMOST);
}

} // namespace

void StartNotice(const std::string& stalePath) {
    if (stalePath.empty() || s_notified.exchange(true))
        return;
    const bool started = workers::StartWorker("desk-bridge-notice", [stalePath](std::atomic<bool>& stop) {
        (void)stop;
        ShowNotice(stalePath);
    });
    if (!started) {
        AC_LOG_WARN(kModule, "Could not start the Desk-bridge notice worker; skipping the startup notice.");
        s_notified.store(false);
    }
}

} // namespace ac::deskbridge
