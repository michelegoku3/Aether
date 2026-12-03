#pragma once

#include <string>

// ---------------------------------------------------------------------------
// AetherDesk data folder notice.
//
// The bridge pointer can name a folder the user moved while AetherDesk was
// closed. Nothing is recreated there and the session runs without backups or
// the Desk configuration, so this box is the whole recovery path: close Steam,
// open AetherDesk once from its new location, start Steam again.
//
// Severity order (core/StartupNoticePolicy.h): Steam beta > this > Hubcap key.
// One box per process, on its own named worker, so Steam's startup thread never
// blocks on the click.
// ---------------------------------------------------------------------------
namespace ac::deskbridge {

// Shows the notice for a pointer whose target no longer exists. An empty path
// means the diagnosis is unusable: nothing is shown. A second call in the same
// process is a no-op.
void StartNotice(const std::string& stalePath);

} // namespace ac::deskbridge
