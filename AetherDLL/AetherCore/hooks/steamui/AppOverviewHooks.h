#pragma once

#include <vector>

#include "core/SteamTypes.h"

// ---------------------------------------------------------------------------
// SteamUI app-overview hooks.
//
// One pass-through hook (`FillInAppOverview`) observes every card the client
// builds and, once the compiled layout has been confirmed by two distinct apps,
// keeps its ownership flag aligned with what Aether provides: it stamps the bit
// for a managed app and takes it back for a card a removed `.lua` retired. A
// card the client stops listing is not rebuilt by a config notification: the
// restore pass puts the owned bit back through the client's own lookup when the
// `.lua` returns.
//
// A second pair carries a version change or a removal back to the client:
// `MarkAppChange` is observed only to learn the object that owns the app list,
// and the frame callback drains the ids a Lua change queued and asks that owner
// to re-evaluate them (RequestAppRecheck). A moved pin or a retired card means
// nothing until the client looks again, and only its own thread may make it look.
//
// All of it happens on the client's own callback threads; nothing here touches
// an object from a worker. Visibility, size, state and achievements are not
// handled by this module.
// ---------------------------------------------------------------------------
namespace ac::hooks::steamui {

// Registers the card hook and the recheck pair on the live steamui module.
// Returns false (and records a pattern miss) when the card hook cannot be
// resolved, so the batch that called it stays retryable; a missing recheck
// pattern disables only that pair.
bool InstallAppOverviewHooks();

bool AppOverviewHooksInstalled();

// Queues apps whose content intent changed, so the client re-evaluates them.
//
// The ids are drained by the client's frame callback, which is the only place
// MarkAppChange may be called: the caller (the worker that applied the Lua)
// never touches a Steam object and never needs the app-change owner. An id
// already queued is ignored, because it is going to be rechecked anyway; a full
// queue refuses the request and says so in the log, since a refused id stays
// unrechecked until that app's Lua changes again.
void RequestAppRecheck(const std::vector<steam::AppId>& ids);

// False when the module never installed the MarkAppChange/frame pair: the ids
// still queue, but nothing will ask the client to look again.
bool AppRecheckSupported();

// False when the module never installed the lookup that puts a taken-back card
// back: a `.lua` removed and re-added in the same session then needs a restart
// before its card returns.
bool AppRestoreSupported();

// Removes an app from SteamUI's tracked/retired/hidden overview sets. Safe
// from any thread. Called when Steam confirms genuine ownership or a real
// Steam Family licence so a subsequent `.lua` removal can never clear its bit.
void UntrackApp(steam::AppId app);

// Records that an explicit file removal took these library roots away. The
// watcher hands the same ids to RequestAppRecheck: the owned bit is taken back
// in the card fill, and a removal with no pin change would otherwise wait for a
// fill that never comes.
//
// Called by the watcher after the whole change batch is applied: a rename or an
// atomic replace re-adds the file in the same batch, and its roots are already
// configured again, so the caller passes only the ones no script names any more.
// The ids stay recorded until a card is rebuilt (the clear) or the file comes
// back (the restore pass stamps the bit and drops the retirement). Safe from any
// thread; the write to the client object stays on the client's frame thread.
void RequestAppRetirement(const std::vector<steam::AppId>& ids);

} // namespace ac::hooks::steamui
