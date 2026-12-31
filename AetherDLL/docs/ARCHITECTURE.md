# AetherCore Architecture Notes

**What it is:** the invariants that keep AetherCore simple and maintainable.

**Read it when:** you add state, a hook, a worker, a persistence path or a
subsystem to the DLL.

**Not here:** the rules both halves must honor
([`docs/shared_contracts.md`](../../docs/shared_contracts.md)), the Desk
architecture ([`AetherDesk/docs/ARCHITECTURE.md`](../../AetherDesk/docs/ARCHITECTURE.md)),
the fast build loop ([`quick-build.md`](quick-build.md)).

## Contents

- [Core rule: shared runtime state lives in `AetherCoreState`](#core-rule-shared-runtime-state-lives-in-aethercorestate)
- [Allowed module-local exceptions](#allowed-module-local-exceptions)
- [Disallowed patterns](#disallowed-patterns)
- [Naming guidance](#naming-guidance)
- [Review checklist for new state](#review-checklist-for-new-state)
- [Achievement diagnostics (logging + backup)](#achievement-diagnostics-logging--backup)
- [Overlay schema (the file Steam refuses to send)](#overlay-schema-the-file-steam-refuses-to-send)
- [Client achievement page (service path)](#client-achievement-page-service-path)
- [Donor rotation and schema publication](#donor-rotation-and-schema-publication)
- [Runtime publication and lifecycle](#runtime-publication-and-lifecycle)
- [Event-driven persistence, workers and hot paths](#event-driven-persistence-workers-and-hot-paths)
- [Manifest acquisition, presence session and module splits](#manifest-acquisition-presence-session-and-module-splits)
- [Backup lifecycle and pattern boundaries](#backup-lifecycle-and-pattern-boundaries)
- [Pending version changes](#pending-version-changes)
- [Library membership](#library-membership)
- [SteamUI app overview](#steamui-app-overview)
- [Card removal and restore](#card-removal-and-restore)
- [App recheck after a pin change](#app-recheck-after-a-pin-change)
- [Presence channels (`-showonline` / `-aetheronline`)](#presence-channels--showonline---aetheronline)


## Core rule: shared runtime state lives in `AetherCoreState`

Any mutable data that is:

- read or written by more than one subsystem;
- read or written by more than one thread;
- needed for diagnostics/status reporting;
- part of the domain model of AetherCore;
- or long-lived beyond one function call

should live in `AetherCoreState` or behind a small API that stores its shared data there.

Examples already centralized:

- Lua-provided depots, tokens, manifests, pending hot-reload changes;
- manifest and e-ticket runtime caches;
- pipe snapshots;
- online payload injection counters and PID set;
- pattern indexes and IPC spec hashes;
- cloud gate log-dedup state;
- game-name resolver captured object and name cache;
- presence runtime state;
- pending encrypted-ticket calls;
- hook manager registry.

## Allowed module-local exceptions

Module-local state is allowed only when it is not AetherCore domain state and one of the following applies.

### 1. Hook trampolines and init-time hook plumbing

Original function pointers such as `o_CheckAppOwnership`, `o_RecvPkt`, or `o_GetAppDataFromAppInfo` are part of hook wiring. They are written during hook installation and then treated as immutable call targets.

They should stay beside their hook bodies because moving them to central state would make the code harder to read without improving safety.

### 2. Private lifecycle of a single service module

A module may own its private control block when the data is only used to run that module and not consumed by the rest of the program.

Examples:

- `ScriptEngine` owns the `lua_State` and the mutex that serializes interpreter access;
- `DirWatch` owns its watcher thread/control block;
- `Logger` owns its file handle, mutexes and diagnostic ring.

Important: any domain data produced by these services still goes through `AetherCoreState`. For example `DirWatch` may own its thread, but Lua file contributions are stored through `LuaData` into `g_state.lua`.

### 3. Immutable dispatch tables populated before hooks are armed

Tables that are built once on the init thread and then read-only after hook installation may remain module-local.

Example: `IPCBus` handler table. It is code-dispatch metadata, not changing runtime user state.

### 4. Per-thread scratch buffers

Temporary buffers used only by one thread may be `thread_local`.

Example: `PacketRouter` uses per-thread scratch buffers and a per-thread frame pool. This avoids global shared mutable state in the hook fast path.

### 5. Separate DLL micro-state

The payload and injector DLLs do not have access to the main `AetherCoreState` lifetime. Small module-local state is acceptable there, but it must remain minimal and private.

## Disallowed patterns

Do not add:

- new mutable `g_*` containers for runtime/domain data;
- singleton managers for shared state unless they are pure services with private lifecycle;
- unsynchronized shared buffers in hook paths;
- duplicate caches for the same domain data in multiple modules;
- fallback state hidden inside feature modules.

If a new feature needs shared data, add a small sub-struct to `AetherCoreState` with its own lock/atomic fields and document ownership.

## Naming guidance

- Use `g_state` only for the single central state instance.
- Prefer `s_*` for private module-local service state.
- Prefer `t_*` for `thread_local` scratch state.
- Keep `o_*` for original hook trampolines.

This makes grep-based audits useful: a new mutable `g_*` should be treated as suspicious unless it is `g_state` or a clearly documented legacy exception.

## Review checklist for new state

Before adding state, answer:

1. Is it shared across modules or threads?
2. Is it runtime/domain data rather than service plumbing?
3. Does it need to appear in `status.json` or diagnostics?
4. Does it need locking or atomics?
5. Can it be local, `thread_local`, or derived instead of stored?
6. If it remains module-local, which allowed exception above justifies it?

Default decision:

- shared domain state -> `AetherCoreState`;
- private service lifecycle -> module-local `s_*` with comment;
- hook trampoline -> module-local `o_*`;
- per-thread scratch -> `thread_local t_*`;
- temporary function data -> local variable.

## Achievement diagnostics (logging + backup)

`hooks/wire/AchievementModule.cpp` (wire logic + logging, backed by the
`hooks/wire/AchievementBackup` persistence module) instruments every stage of the user-stats
flow with `[eMsg ...]`-prefixed log lines, so a single `main.log` session shows
the whole story: request spoofing (151/818), donor response rewriting
(152/819, including the data stripped from the donor and the risky
"response not correlated to our spoof" path, logged at WARN), and the in-game
unlock commits (5466) with `*** ACHIEVEMENT UNLOCKED ***` lines.

Because Steam never acks `StoreUserStats2` for apps the account does not own,
the client's local cache (`appcache\stats\UserGameStats_<account>_<appid>.bin`)
is the ONLY copy of the user's progress (`PendingChanges > 0` in that file is
the tell-tale). Every unlock is therefore also mirrored into the AetherDesk
backup tree (resolved via `aethercore\desk_path.cfg`), using Steam's own
per-(account, app) naming:

```
<AetherData>\backup\<appid>\achievements\
    UserGameStats_<account>_<appid>.json    snapshot of unlocks (mirror format)
    UserGameStats_<account>_<appid>.bin     copy of Steam's cache file
    UserGameStatsSchema_<appid>.bin         copy of the game schema, transcribed
                                            when Steam sends none (below)
```

The pointer is validated once at boot (`utils/DeskPaths.h`): a target that no
longer exists means AetherDesk was moved, and a stale pointer disables every
`<AetherData>` writer for the session instead of recreating the abandoned tree
at the old location. That is also the only reason the startup notice order
treats "folder moved" as more severe than an inactive Hubcap key (below).

All disk I/O runs on the lazy-started `achievement_backup` worker owned by
`core/Workers` (`RecordUnlock()` only enqueues — no filesystem work on
Steam's network thread). `FlushOnShutdown()` is BLOCKING: it drains the queue,
copies the `.bin` files and waits for worker completion (the registry owns the join). It is only called in the explicit
off-loader-lock shutdown path, NOT automatically on normal Steam termination.
Even when called, it cannot guarantee Steam has flushed its cache. The JSON is rewritten atomically on each
unlock (merge keeps the earliest unlock time).

A 5466 commit carries an achievement either as an `achievement_blocks` entry or
as a stat bitfield (`stat_id` = the schema bucket, one bit per achievement), and
only the schema says which stat is which: `hooks/wire/AchievementBitfield.h`
treats every bit of a schema bucket as an achievement and keeps bits 8..31 for a
plain counter (a counter grows from bit 0 up, and games put achievements there
too — Paystreak's "Sold" is bucket 0, bit 4). The commit that follows a game's
start recommits state the session already had, so its first sighting is baseline
and never reported as an unlock; only a bit that appears later is, with the
`*** ACHIEVEMENT UNLOCKED (bitfield) ***` line. The worker records the bits
either way (`Backup: schema-derived achievement recorded`), and the date is
repaired from Steam's own file on the next copy: the client stamps
`AchievementTimes` a moment after the commit, so `MergeUnlockTimes` adopts those
dates for rows that only knew the id, logging
`Backup: achievement <id> of app <appid> unlocked at <date> (date read from
Steam's stats file).`

The monotone guard (`hooks/wire/SteamStatsCache.cpp`) keeps the backup from ever
regressing and, when Steam's file holds fewer achievements than the copy Aether
keeps, puts the copy back into `appcache\stats`. That file is what the client
builds the game page's achievements block from, and it is read once at login, so
an emptied cache removes the section outright — refusing to copy is not enough.
The startup scan runs the guard before login; every page open runs it again.
`Tools/achievement_decoder.py rebuild` can still rebuild a cache from the JSON by
hand.

`Tools/achievement_decoder.py` decodes/encodes the Steam cache, schema and
mirror JSON files (`decode`, `snapshot`, `rebuild` commands) — use it together
with `main.log` when investigating achievement issues.

### Overlay schema (the file Steam refuses to send)

The library page and the overlay read different data. The page renders from the
service reply; the overlay's Shift+Tab list and the game's own unlocks read
`appcache\stats\UserGameStatsSchema_<appid>.bin`, which the client only obtains
from a `Player.GetUserStats#1` reply that carries a `schema` blob — that is, from
a donor whose account owns the game. For a managed app nobody in the pool owns,
the CM answers `k_EResultNoMatch` with no schema, the file is never written, and
the overlay's achievements tab stays disabled while the library page lists
everything.

- **Transcription.** The page reply already carries every achievement with its
  API name, display name, description, icons, `hidden` and `internal_key`, so
  `hooks/wire/AchievementSchemaExport.h` writes the KV1 tree Steam writes
  (`<appid> { stats { <bucket> { bits { <bit> { name, display } } type } }
  version gamename }`) from a capture. `internal_key` splits into
  `bucket = key >> 8`, `bit = key & 0xFF`, the same split the page rebuild uses,
  so an unlock lands on the bit the page lists. Pure and byte-checked against a
  hand-built tree (`achievement_export`).
- **When.** `AchievementUi::PublishSchemaFile` runs on a worker as soon as a
  capture lands, and `schemacache::StoreTranscribed` decides once it has the
  bytes on disk: nothing cached is written; Aether's own file is rewritten when
  the capture carries a newer `schema_version` (or the same version with more
  achievements, for games that never bump it); a file Steam wrote is skipped.
  Names are stored under the language the client asked for and under `english`;
  `hidden`, icons and descriptions are omitted rather than written empty. An
  achievement without an API name, or with a bit past 31 (the stats file holds a
  32-bit mask per bucket), is skipped.
- **Ownership, not guesswork.** "Ours" is recorded in
  `UserGameStatsSchema_<appid>.transcribed` next to the backup copy — format
  line, `version`, `count`, `fnv1a` of the bytes written. Comparing the cache with
  the backup copy instead would not work: the backup holds Steam's downloads too,
  so identical bytes prove nothing, and treating a Steam file as ours would drop
  its `progress` counters and other languages on the next capture. A marker whose
  hash no longer matches means Steam rewrote the file: from then on it is the
  client's. A real schema from a donor wins over a transcription — `Store`
  replaces a file only when the marker matches, then deletes the marker, so the
  richest copy always ends up in the cache.
- **Across restarts.** The client reads the schema at login and does not re-read
  it, so a session that starts before the page was ever opened needs the file
  back: `SchemaCache::Restore` copies Aether's backup copy (marker included, so
  the file stays updatable) into the cache, and the startup scan runs it for
  every `backup\<appid>` folder of a managed app whose cache entry is missing.
  `Backup: put the transcribed achievement schema for app <id> back into Steam's
  stats cache.` is the log line.
- **At startup and on Lua hot-reload (catalog prefetch).** A catalog that only
  arrives from a page open is too late for the session it arrives in: the client
  fixes an app's schema before its first stats request and never re-reads the
  file, so after a full wipe (cache and backup) or when installing a new app
  mid-session the page's transcription would arrive after the first
  `Player.GetUserStats#1`. `AchievementUi::PrefetchMissingSchemas` (at boot) and
  `AchievementUi::PrefetchApps` (on `DirWatch` `.lua` hot-reload) feed a single
  paced `PrefetchQueue` worker (`hooks/wire/AchievementPrefetchPolicy.h`) that
  asks the CM itself — `Player.GetGameAchievements#1`, the same call the page
  makes, composed with `SendClientServiceCall` — for every managed app in
  `LibraryAppIds()` that has no schema file, paced at 150 ms and waiting for a
  captured service call first. Newly hot-reloaded apps jump ahead of waiting
  pass-2 retries so a freshly added game never stalls behind an earlier retry
  timer. The header a composed call borrows decides whether the CM answers:
  one echoed from an unauthenticated frame (`steamid` 0, such as heartbeats
  or local WebUI traffic) is dropped, so `FrameOrigin` only accepts frames
  with a non-zero `steamid`, keeps both the CNet `hConnection` handle (for
  UDP, TCP, and WebSocket traffic intercepted via `CNet::BAsyncSend` /
  `CNet::BAsyncSendSwapReserved`) and the WebSocket object pointer under the
  `BBuildAndAsyncSendFrame` fallback, and reserves a separate slot for real
  service calls that `SendClientServiceCall` composes from. The reply goes through the ordinary capture
  (`OnRecvSchema` → `PublishSchemaFile`), so cache, backup and marker appear
  without the user opening anything. An empty answer is remembered in
  `aethercore\achievement_prefetch.txt` for a week, so an app without
  achievements is not asked again at every start
  (`hooks/wire/AchievementPrefetchPolicy.h`, `achievement_prefetch`).
- **Verification.** With the file in place the client's `Player.GetUserStats#1`
  request carries `sha_schema present=yes` (it carried `no, 0 byte` before) and
  creates `UserGameStats_<account>_<appid>.bin`, which is what makes the overlay
  list and the page's cached block possible. (`achievement_export`,
  `schema_transcription`, `schema_cache_restore`, live Paystreak 4809710: tab
  opens at 0/77.)
- **Not covered.** Updates arrive through the page capture or the startup
  prefetch, and either way the client only uses them from its first stats request
  of the next session: a game nobody opens in the library keeps the list it had,
  and a catalog that lands mid-session is not re-read. Progress counters
  (`progress` blocks) are never written by a transcription; they appear only if
  a donor's real schema takes over, and achievements the CM does not list cannot
  appear at all: nothing is invented.

### Client achievement page (service path)

The library's Achievements tab does not use the 151/818 path: the client asks
the CM with `Player.GetGameAchievements#1` (schema) and
`Player.GetUserAchievements#1` (account state). The server answers the schema
for any app and an empty state body for an app the account does not own.

- **Modules.** `hooks/wire/AchievementUi.cpp` is the wire glue (send/receive,
  job correlation, schema/state cache, held replies, logging);
  `hooks/wire/AchievementUiPolicy.h` is the pure decision table and body model;
  `hooks/wire/AchievementUserState.cpp` parses
  `UserGameStats_<account>_<appid>.bin` into `internal_key -> unlock time` and
  `stat id -> current value`; `hooks/wire/AchievementStatsSchema.cpp` parses
  `UserGameStatsSchema_<appid>.bin` into `internal_key -> stat id`, the counter
  behind each achievement. State lives in `AetherCoreState::AchievementStore::ui`.
- **The page's cached block comes from the file.** The client writes the library
  page's `achievements` block — `nAchieved` and the highlight rows — from
  `appcache\stats\UserGameStats_<account>_<appid>.bin`, which it reads at login
  and does not re-read while running. A file Steam emptied therefore leaves that
  block at zero whatever the reply says, so the module restores Aether's copy: the
  startup scan does it before login through the monotone guard
  (`statscache`), and the page worker does it again whenever its read finds a key
  the file lost (`HasUnlockMissingFrom`). The read merges Aether's
  copy in (`MergeUserState`, earliest unlock date wins) so the reply never
  depends on the cache alone.
- **Body shape.** One entry per schema achievement,
  locked ones included, `progress_float` always present, the unlock pair only
  when unlocked, and one `is_achievable` group per group the schema reply lists.
  The client draws the game page's list from this reply and Valve's reply for an
  unowned app is empty, so the locked rows are what keeps the section on screen:
  a file with no unlock answers "0 of N", never "nothing".
- **Progress values.** `progress_float` carries the
  raw value of the stat the schema's `progress` block names
  (`operation = "statvalue"`, `operand1` = stat name), read from that stat's
  `data` entry in the account's stats file; `0.0f` when the schema declares none
  or the file has no value. It is not a fraction. A bit that only has an
  `AchievementTimes` entry counts as unlocked, because the date outlives the
  mask.
- **eresult.** Valve's header is rewritten to `k_EResultOK`: the CM marks an
  unowned app denied, but the page is not denied, it just has no data.
- **Cold data is held, not skipped.** If the schema or the `.bin` read is not
  ready when the reply lands, the real header/body are parked and the client is
  handed a copy whose `jobid_target` is `1` (never allocated by the job manager),
  so its job stays open. `OnRecvSchema` and the worker queue the rebuilt frame;
  `AchievementUi::TryDeliver` (called at the top of the RecvPkt hook, before the
  packet is dispatched) delivers it on the next inbound carrier. An 8 s timeout
  releases Valve's reply unchanged.
- **Fail open.** An app that is not managed passes through; unparsable bodies or
  headers and a rebuilt body over `kWireMaxBodyBytes` also leave Valve's frame
  untouched, with a `lastReason` for `status.json` (`not-managed`, `no-schema`,
  `no-state`, `too-large`, `reply-unparsed`, `header-unparsed`, `off`). An empty
  or absent stats file is not one of these failures: the reply is still built,
  with every achievement locked.
- **Worker boundary.** The `.bin` reads (account stats and game schema) and the
  KV1 walks run on `workers::Submit`; the network path only copies cached values
  under one short mutex. The account comes from the request's `steamid`, never
  from the registry or `loginusers.vdf`: that would be disk I/O on a Steam
  network thread. A request that names no account answers "nothing unlocked"
  instead of waiting. The schema parse is cached per app and re-read only when
  Steam rewrites the file (size or write time moves).
- **Never fabricated.** Only keys present in the captured schema are emitted;
  the hash is never derived (it is not computable from the `.bin`) and Valve's
  `schema_version`/`schema_hash` are re-emitted untouched.
- **Diagnostics.** `achievement_service_calls`, `achievement_schemas`,
  `achievement_rebuilt`, `achievement_passthrough`, `achievement_held`,
  `achievement_delivered`, `achievement_progress_values`,
  `achievement_schemas_written`, `achievement_held_now`,
  `achievement_last_reason`; a `DEBUG` line per capture, hold and rebuild names
  the app and the counts.

### Donor rotation and schema publication

The donor pool is walked to the end in ONE session instead of one slot per
session. `hooks/wire/DonorProbe` composes the requests the Steam client does not
send: a donor that answers `WITHOUT data` starts a walk, and the walk asks every
slot the app has not tried yet (`DonorPool::NextUntried`) over the service path
(151 with `Player.GetUserStats#1` and a job id of its own; the attempt carries
`probe = true`, which is what routes the response back instead of forwarding
it). The first donor carrying a schema pins itself as the app's preferred
donor, ends the walk, and `hooks/wire/SchemaCache` publishes the blob as
`appcache\stats\UserGameStatsSchema_<appid>.bin` (byte-identical to the
response's `schema` field, and only when its root key is that app id) plus the
AetherData backup copy; the client then serves the game from that file,
including after a restart. An existing cache file is never replaced and a blob
without an achievement bucket is never written: a real Steam download always
wins.

Learning survives restarts in `<steam>\aethercore\donors.txt` (per app:
preferred donor, tried mask, exhaustion stamp). A pool nobody answered from is
left alone for seven days (`donorprobe::kRetryWindowSeconds`), so an app no
donor owns costs one walk per week instead of a full walk per session. Probe
responses are consumed internally: the body is emptied before the frame
continues, so donor progress never reaches the game.

The pool is compiled in: `AetherCore/hooks/wire/DonorIds.h` holds the 15 LumaCore
SteamIDs plus the donors discovered since (today the one that owns The Loopler).
Adding a donor is one line in that header and a release, so every install ships
the same list and there is no per-user file to get wrong. The list is
**append-only**: per-app learning stores donor indices, so an entry is added at
the end and never inserted or reordered. To find a donor for a game nobody owns,
append candidates, let the walk try them, and read
`Donor probe: AppID <app> schema found on donor <steamid> (slot <n>)` from the
log; then keep only that entry. The learning snapshot carries the pool
fingerprint, so a release that changes the list discards stale per-app learning
instead of skipping the new donor as "already tried". Probe requests are paced
(`kMinProbeGap`) through the worker queue, never slept on the recv thread, and a
`LimitExceeded`/`RateLimitExceeded` answer stops every walk for the session.


## Runtime publication and lifecycle

* The DLL attaches to the live `steamclient64.dll` only. There is no copy of the
  client and no `steamui` redirect: every hook must run on the module the running
  Steam instance calls. A second mapping of that name is rejected at attach time
  rather than hooked, because a hook on a module Steam never calls would look
  installed and do nothing.
* The client is never loaded by the DLL. `LoadLibrary` on it from the init thread
  initializes it out of Steam's boot order and crashes `steam.exe` inside the C++
  exception machinery (an access violation in `VCRUNTIME140.dll` before the login
  screen). The attach therefore waits for Steam's own mapping, up to
  `kSteamclientAttachTimeoutMs`, and hooks are installed only once the handle
  exists. The budget is short because the wait runs before the safety nets (the
  achievement backup must precede the client's login reconcile); a timeout logs
  `steamclient_attach = "live-not-mapped"`, defers the steamclient batch, and
  leaves the late-pattern retry (10 s cadence) re-probing the handle.
* Settings are immutable `shared_ptr<const Settings>` snapshots, atomically
  published. Each reader retains its owner for the duration of access. Only
  DirWatch polls the TOML at runtime (about 1 s, including without Lua watches).
  Invalid edits retain the last good snapshot. Lua watch-directory changes need
  a restart; changing settings does not rebuild every initialized service.
* HookManager serializes registry operations; `Snapshot()` returns owned copies.
  Bootstrap serializes whole batches. Status requests only increment an atomic
  counter; one writer coalesces them at 100 ms intervals. Metadata uses
  `statusMetadataMutex`; runtime counters keep their existing locks/atomics.
* IPC maps are published ONCE before setting atomic `loaded`; no reader may
  touch the maps before acquiring that flag. Init attempts are serialized.
* Startup notices never stack: exactly one box per Steam start, chosen by
  severity — Steam beta, then a moved AetherDesk data folder, then an inactive
  Hubcap key (`core/StartupNoticePolicy.h`). Each kind suppresses the ones below
  it, so a beta client shows only the "Steam Beta detected" box and a suppressed
  Hubcap check still probes and updates `status.json` (`StartCheck(false)`).
* Pattern indexes are built from the local cache first (with missing tables
  fetched synchronously without polling the remote index) and refreshed in the
  background after hooks install, then published under `patterns.mutex`;
  lookups/availability checks use a shared lock.
* DllMain detach only sets the shutdown flag: no joins, logging, mutex-taking
  flush, hook teardown or persistence. Logger already flushes each written line.
  `AetherCoreShutdown` is an explicit terminal shutdown API for a host that has
  quiesced activity, called off loader lock; no production caller uses it.
  PinSelf prevents normal FreeLibrary unloading. It is not a worker
  registry/quiescence protocol and does not make arbitrary live unloading safe.

## Event-driven persistence, workers and hot paths

* Achievement persistence is EVENT-DRIVEN, not shutdown-driven: the backup
  worker runs a periodic checkpoint (5 min: forced .bin re-copy of every
  touched (app, account) + playtime refresh) and `SessionEnded()` schedules a
  delayed final copy (~15 s) when a game session ends. Worst-case loss on a
  hard exit is one checkpoint interval; `FlushOnShutdown()` remains for the
  explicit shutdown path and also drains delayed jobs immediately.
* Background work lives in `core/Workers`: one task queue (one-shot jobs,
  drained and joined at explicit shutdown) plus a named worker registry with
  stop flags. There are NO `std::thread(...).detach()` calls in
  AetherCore. Workers stop only in the explicit off-loader-lock shutdown;
  DllMain detach still only sets the global shutdown flag.
* PipeWatch handshake inspection (OpenProcess, remote env read, image query,
  payload injection) runs on the task queue, not on Steam's IPC thread; only
  the pid read and the enqueue stay synchronous. Value types only cross the
  thread boundary — never Steam pipe pointers. `AppIdForPipe` reads the appId
  under the snapshots lock without copying the snapshot.
* `FindLocalManifest` uses a local manifest index: positive entries are
  re-verified with one stat per hit; negative entries suppress the backup-dir
  walk for 30 s (matches the existing proactive backoff, so newly generated or
  restored manifests are still discovered on the next window).

## Manifest acquisition, presence session and module splits

* Manifest acquisition is local-index + ManifestDeX MRC (pre-validated with a
  lightweight Steam CDN `HEAD` probe before delivery, preventing stale MRCs
  from triggering 401 storms and 300 s CDN blacklists) + proactive manifest
  fallback (public LuaTools mirror, then authenticated Hubcap generation).
  `DirWatch` also monitors `steamapps/workshop/appworkshop_<appid>.acf` (plus a
  startup scan) for Lua-managed apps to pre-fetch pending Workshop manifests
  before Steam calls `GetManifestRequestCode`. The request-code bridge
  (`hooks/wire/ManifestBridge`) only rewrites a correlated job reply with a
  non-zero validated remote MRC; once a local or proactively-fetched manifest
  is in `depotcache`, it passes `AccessDenied` through so Steam reads
  `depotcache` on retry instead of sending MRC-less CDN requests.
  `[manifest_fetch]` TOML keys are deprecated: Settings logs a one-shot WARN
  and ignores them.
* Depot plan: Steam builds an app's depot rows from the depots its AppInfo lists
  *and* from what its license answer grants. A `.lua` app is owned only through
  package 0, so the answer keeps just the shared/dependency rows another app
  contributes and drops every depot of the app itself; an AppInfo that has not
  landed yet drops them too. The caller stores what comes back, and a plan
  without the app's own depots is an install that downloads nothing and is still
  stamped Fully Installed: 0 B, no size on the card, and PLAY looking for an
  executable nobody wrote. Aether therefore repairs the table before it is
  stored (`hooks/steamclient/DepotHooks.cpp`), and where the rows come from
  depends on what the app already has. A not-installed app is planned from the
  `.lua`: its depots are appended as rows, narrowed to the ones the app's own
  AppInfo carries (`gamename::HasPublicDepot`) because Steam discards the whole
  answer when a row names a depot of another app, and the plan is the only thing
  that can size the install dialog at all. An installed app is restored from the
  depots its `appmanifest_<app>.acf` records under `InstalledDepots`
  (`RecordedDepots`, `policy::SelectRecordedRows`): that record is what keeps
  the content on disk - each language pack included, the depot set rather than
  only the build - while the `.lua` lists
  every depot the store has, so planning an installed app from the `.lua` would
  mark each language pack as content that must exist and the client would
  download it. Only recorded depots go back, so packs the install does not carry
  stay out; a real family share is skipped, because its plan is Steam's own
  answer. This is not a corner case: Steam writes the ACF at the start of an
  update, so a package-0 app answers with no own rows while the file already
  makes it look installed, and a plan without a recorded depot makes the client
  remove that depot and delete the files only it carried. Each row takes the
  pinned gid and size when the `.lua` locks the depot; when the `.lua` leaves a
  managed depot unpinned and Steam returned it as installed-only
  (`notNewTarget`) at the recorded gid, it is retargeted to AppInfo's public
  gid and size and promoted to a target row (`policy::PublicTargetFor`), so
  releasing a pin or receiving a public build update still surfaces UPDATE
  against `InstalledDepots`. Steam-resolved branch targets (`!notNewTarget`),
  rows that already differ from the recorded gid, and apps where AppInfo names
  no public manifest fall back to the gid and size the ACF records (and
  AppInfo's public values when recorded size is 0 - a row
  without a size is an install the client sizes at 0 B). A depot the client
  answers with as installed-only (`notNewTarget`) is left out of its update
  comparison, so a pin that names another gid promotes that row to a target row:
  otherwise the client mounts and records the pinned build without downloading
  it (`policy::PromotePinnedTarget`). Steam's own rows are kept
  and the new ones appended: an installed app's plan carries depots whose
  content is on disk, and dropping one makes the client account that content
  away. The buffer stays Steam's: rows are written only into capacity its
  allocator already reserved - spare room in the vector, or a vector grown
  through the pattern table's `CUtlMemoryGrow`. That helper is the `uint32`
  instantiation (its copy loop shifts by 2 and the allocator gets `mov r9d, 4`),
  so the request is scaled by the row/`uint32` ratio, the element count is
  narrowed back to rows, and the rows it copies four bytes of are written back
  (`policy::GrowSlotsFor`). When nothing can be put back, an own-row-less answer
  for a `.lua` app is refused, so the caller keeps the depot config it already
  stored and the next pass plans the app again; an installed app whose recorded
  rows cannot be appended is refused the same way, because the alternative is
  storing a plan that omits content on disk. A torn or unreadable ACF is not a
  record: the app is planned from the `.lua` instead, which may over-download a
  language pack but never deletes content. The shared/dependency vector is never
  an input to that decision: its rows belong to other apps, so one of them
  cannot make an empty own list look planned. `depot_plan` and `installeddepots`
  are the ctest cases that pin the refusal, both row selections, the ACF
  completeness rule, the capacity math and the installed-app boundary. The rows
  carry the pinned gid and size, so the manifest overrides below are a no-op for
  them.
* Depot platform and variant filter: a `.lua` lists every depot the store has,
  and a depot's AppInfo entry names the host constraints under
  `depots/<id>/config/*` (`oslist`, `osarch`, `oscpu`, `steamdeck`, `realm`,
  `lowviolence`, `language`). Incompatible siblings can overwrite shared root
  files (such as a 32-bit `UnityPlayer.dll` overwriting a 64-bit build in
  RimWorld, or a `steamchina` depot overwriting Wallpaper Engine assets) or
  double install size (such as a Steam Deck depot or every language pack on
  desktop Windows). Before Aether appends rows from either source, each
  candidate is checked through `gamename::ReadDepotHostFields` and
  `policy::CheckDepotEligibility`:
  - `oslist` must allow `"windows"` (absent/empty is unrestricted).
  - `realm` must match the active client realm (`"steamglobal"` by default, or
    `"steamchina"` when `-steamchina`/`-perfectworld` is passed; absent/empty is
    unrestricted).
  - `lowviolence` truthy depots are dropped unless `-lowviolence` is active.
  - `steamdeck` truthy depots are dropped on non-SteamDeck hosts.
  - `oscpu` rejects explicit ARM tokens (`"arm"`, `"arm64"`, `"aarch64"`,
    `"arm64ec"`) on non-ARM hosts (unknown tokens stay fail-open).
  - `osarch` `"32"` depots are dropped on x64 hosts when Steam's own rows or
    the candidate set carry at least one `"64"` sibling (keeping 32-bit-only
    legacy games working).
  - `language` depots are never dropped for ACF-recorded installs. For
    not-installed apps: when Steam already planned own rows (`own > 0`), extra
    `language` depots omitted by Steam are dropped; when Steam returned `own ==
    0`, `language` depots matching Steam's configured language (`HKCU\Software\Valve\Steam\Language`)
    or the Windows UI language (`GetUserPreferredUILanguages`) are kept, falling
    back to `"english"` if no host-compatible depot matches either.
  Missing AppInfo probes fail open so missing metadata never removes content.
  Steam's own rows are never filtered, and the client removes any depot its
  stored plan no longer carries — files owned by a remaining depot stay.
  `depot_plan` pins these rules.
* Installed-depot repair: `core/InstalledDepotRepair` runs once per process at
  boot (BootSteps step 10d, on a worker thread, managed apps only). For an ACF
  entry whose GID has no non-empty local manifest it restores a file that does
  exist — same content size first, newest otherwise — because Steam computes
  every download delta from that GID: an unfetchable one aborts with
  `Access Denied`, which Steam reports as "No connection". It writes only
  `InstalledDepots`, atomically, and nothing polls afterwards
  ([`docs/shared_contracts.md` §9](../../docs/shared_contracts.md#9-acf-ownership-who-writes-which-field)).
* App info: `hooks/wire/ProductInfoRequest` asks the CM for one app's PICS
  record when a `.lua` is published or a masked friend needs its icon. The
  queue is one-shot per app per process, and the per-app request is what fills
  the cache when the batch PICS job sits in `Timeout` for the whole session.
* Owner records: `core/AppManifestOwner` never writes an appmanifest while
  `AppState.StateFlags` says an update is running, and never rewrites a plan it
  already settled in this session. A manifest Steam is rewriting is Steam's.
* Presence state (real app behind the 480 mask, showonline, UCO2/OFME spoof
  flag) lives in `hooks/aetheronline/PresenceSession` — owned by
  AetherOnlineHooks::h_SpawnProcess through `Publish()` (single atomic
  publication of all fields), read by everyone via immutable snapshot or
  hot-path atomic accessors. `EndSession()` resets the state when Steam
  reports zero running games, closing the stale window between game exit
  and the next SpawnProcess.
* Module boundaries: `GamesPlayedFormat` (pure wire-format helpers, unit
  tested), `GamesPlayedRewriter` (the two presence rewrite passes as one
  deterministic function), `DonorPool` (donor learning + send/recv
  correlation for the UserStats spoof), `DonorProbe` (the donor walk state
  machine, wired to the wire layer and the schema cache by
  `AchievementModule::InstallDonorProbe`) and `SchemaCache` (validated
  publication of a probed schema into Steam's stats cache). AchievementModule
  keeps a single `SerializeTo` tail instead of eight duplicated blocks.

### Backup lifecycle and pattern boundaries

- `AchievementBackup` keeps queue scheduling and persistence ordering. The
  named worker registry owns its thread. Either `FlushOnShutdown` or the
  registry stop flag seals the queue and makes **all** delayed jobs due.
- The worker observes registry stop within a 250 ms idle polling interval;
  this is not a deadline on disk I/O. Final copies remain blocking. Flush
  waits outside the queue mutex on a shared completion signal and is safe
  before or after registry shutdown. Task exceptions are logged and the
  remaining queue is still drained; completion does not imply all I/O succeeded.
- `PatternEngine` owns initialization, concurrent module loading and index
  publication; `PatternCache` owns TOML/cache/provenance/download policy;
  `PatternState` owns the published generation index and the refresh decision
  it feeds; `PatternResolver` owns lookup, bounds/signature verification and the
  existing ABI sentinel call. Public entry points and safety gates are unchanged.

### Pattern generations

A pattern table keeps its path forever: `<module>/<sha256>.toml` is the only
name an existing client knows, so a corrected table is republished in place.
The generator therefore publishes `state/patterns.txt` beside the tables: a
line-oriented index of `<sha256> <generation>` under one `[module]` heading per
module. The same decoded content keeps its generation, changed content gets the
next one, and a table the index has not seen before starts at 1. Only the tables
a publish run writes are indexed: a table without an entry has no published
generation, so the provenance policy alone can refresh it.

`PatternState` reads that index at most once per process (`std::call_once`),
over the raw endpoint only and with a cache-busting query string, since the
index is the one file republished in place. Boot loads cached pattern tables and
`IpcSpec` first without querying the index so Steam hook installation never
waits on index HTTP latency; a detached background worker
(`StartBackgroundRefresh`) runs after hooks install and hubcap checks start,
reads `state/patterns.txt`, downloads newer generations to the on-disk cache for
the next restart, and records live-reload notices without mutating active
pattern or `IpcSpec` maps in place. An uncached first launch fetches the
missing table directly and writes a generation `0` sidecar so the next
background refresh reconciles it against the index. A configured
`pattern_mirror` suppresses the index: the mirror is the user's own source of
truth and need not carry it. `PatternStateParse` is the pure parser — a
malformed line is counted and skipped, never fatal, and an unknown module or SHA
is simply an entry the client has no opinion about.

`PlanRefresh` in `PatternCache` decides from the index and the sidecar;
`IpcSpec` applies the same generation rule to its own cache:

- no usable cache → download as before, then record the published generation;
- `remote > applied` → refresh, even when the new table is smaller: the bump is
  the author's explicit statement that the published table changed;
- a versioned download whose bytes are identical to a cache that already records
  a generation does not advance it: the index carries no digest, so identical
  bytes after a bump mean an endpoint re-served the old copy, and the next
  launch retries instead of losing the correction. A cache with no recorded
  generation adopts what it holds and records the published one, so it converges
  on the first launch;
- otherwise the provenance sidecar decides (`PatternCache` only): a table from
  the highest-priority source is served with no network, and a lower-priority
  one is probed under the never-shrink rule, because a fallback source serving
  fewer entries is a downgrade, not a correction;
- a failed download keeps the cache and leaves the stored generation alone, so
  the next launch tries again.

The sidecar (`<sha>.toml.src`) holds the source label on the first line and
`version=<generation>` on the second. A sidecar without a version line reads as
generation 0 — the state of a cache no index has confirmed yet — so the next
launch with a reachable index adopts the published table once. `status.json`
reports `pattern_index_source` (`<source>:<mirror>`, `mirror`, or `unavailable`)
and `steamclient_pattern_version`, `steamui_pattern_version`,
`steamclientipc_pattern_version`: that is what tells "the table is current" from
"the refresh never happened" in a bug report.

The index is optional end to end. An unreachable file reads as "no entry"
(generation 0), so only the provenance probe can trigger a download; a client
that does not read the file ignores it; and an incompatible future format uses a
new file name instead of changing this one.

### Pending version changes

A pin change states intent; Steam derives the state. The pins in the `.lua`
record the build the user picked, and the ACF records what Steam installed:
`buildid`, `TargetBuildID` and `StateFlags` stay Steam's own fields
([`docs/shared_contracts.md` §9](../../docs/shared_contracts.md#9-acf-ownership-who-writes-which-field)).
Aether announces a selection by writing the Lua and nothing else, so a card that
still shows PLAY at the old build is the client's truthful answer until it looks
again.

The client's depot plan comes from the pins AetherCore reads when it loads the
`.lua`, so an app whose pins moved keeps the plan the client built at startup
until something asks it to look again. The DLL closes that gap after a Lua
reload. `scripting/DirWatch.cpp::ApplyChanges` snapshots the pinned
`(depot, gid)` rows of each changed file before and after the reload — a
parse, or an unload that drops every pin the file carried — unions the two
snapshots by app id, and hands the pairs to `SelectRecheck`: only the apps whose
pins really moved survive, because both sides are normalized first (a reordered
reload is not a change) and the result is sorted and deduplicated. A reload that
touched no pin queues nothing and refreshes no card. The survivors go to
`RequestAppRecheck`, which only fills the bounded queue that
[App recheck after a pin change](#app-recheck-after-a-pin-change) drains on the
client's UI thread through `MarkAppChange`; the frame budget and the
`status.json` keys live there. The thread that wrote the Lua never touches a
Steam object. The notification rebuilds the app's config; it does not make Steam
re-evaluate the app. Steam computes `Update Required` only inside its own
per-app check — the call the launch path makes — which promotes a pinned gid to
a download target and tells the library the new state. Because `CheckAppForUpdate`
touches `CUser`/`CPackageInfo` without internal locks, the UI drain waits
briefly when a package-0 / license reload is still pending, runs
`MarkAppChange` on SteamUI's frame thread, and queues `CheckAppForUpdate` on
`LicenseManager` so it runs on `steamclient`'s `BMainLoop` thread (using the
`CUserAppManager` captured by `BuildDepotDependency`) one app at a time. The check starts no download by itself
either: Steam compares the pinned GIDs with `InstalledDepots` and decides PLAY,
UPDATE or a download from the app's own update policy. A card being taken back
is left out of that check: the recheck is there to rebuild it so the fill can
clear the owned bit, and there is no content left to promote.

A missing `MarkAppChange` or `CSteamUIAppControllerRunFrame` pattern disables
the recheck and nothing else. Card repair, ownership and membership keep
working, the reload path skips its snapshots entirely (`AppRecheckSupported`),
and `status.json` reports the missing pair rather than a queue that never
drains. A client that never calls `MarkAppChange` leaves the ids waiting rather
than inventing an owner for a call the DLL makes. A missing `CheckAppForUpdate`
entry leaves the check out (`update_check_state = unsupported`,
`overview_update_checks` stays 0): the config is still rebuilt, so the next plan
carries the pins, but the card keeps the action of the state Steam last computed
until the app is launched or the client checks on its own.

## Library membership

A `.lua` app becomes visible only through the **license path**: package 0 carries
every configured id (`LicenseManager` seed), and `MarkLicenseAsChanged` +
`ProcessPendingLicenseUpdates` make Steam re-read it. `OwnershipHooks` captures
`CUser` from `MarkLicenseAsChanged`, `CheckAppOwnership`, and
`ProcessPendingLicenseUpdates`, and `CPackageInfo` from `GetPackageInfo`, while
recording the `BMainLoop` OS thread id exclusively from `BMainLoop`-native
hooks (`ProcessPendingLicenseUpdates`, `MarkLicenseAsChanged`, `RecvPkt`,
`LoadPackage`).

Because `CPackageInfo` (`GetPackageInfo`), `PackageInfo::appIdVec`/`depotIdVec`
(`CUtlMemoryGrow`), `MarkLicenseAsChanged`, and `ProcessPendingLicenseUpdates`
(`BCheckUserLicensesUpdate`) are lock-free and walk/rebalance internal RB-trees
on `BMainLoop`, **no** worker or SteamUI thread may call them directly:
`StartupRetryWorker` (startup monitor), `DirWatch`, `FamilyLenders`,
`ManifestRestore`, `CheckAppOwnership`, and `AppOverviewHooks` only enqueue
requests under `g_state.licenseQueueMutex` (`LicenseDispatchQueue`), and
`LicenseManager::TryDrainOnSteamThread()` drains them exclusively on `BMainLoop`
after the outermost license/package hook returns (`t_steamLicenseDepth == 0 &&
!t_draining`). Only batches that mutate package 0 or carry an explicit refresh
call `MarkLicenseAsChanged(0, true)`; when `ProcessPendingLicenseUpdates`
returns `0` (`rebuildPending`), bounded `pending-retry` polls call
`ProcessPendingLicenseUpdates` alone so Steam's in-flight PICS round-trip can
settle, and no-op queue requests preserve `refreshRetryCount` rather than
resetting the retry budget.

If `CUser` or the license helpers are unavailable when package 0 is seeded
(`package0Seeded`), `RefreshLicenses` marks `licenseRefreshPending` without
marking `package0Published`, and the capture path queues a refresh once `CUser`
arrives. `package0Seeded` is tracked independently of `licenseRefreshPending` so
unrelated deferred refreshes (e.g. `FamilyLenders` only refreshes when configured
`.lua` apps are affected) never block `AcquirePackage0` or stop the startup
monitor early. When an account receives an empty `ClientLicenseList` and
package 0 is neither seeded nor populated, `RefreshLicenses` skips premature
`MarkLicenseAsChanged` calls and `SendCallbackToPipe` preserves Steam's original
`m_bReloadAll` value instead of forcing `GetAppsToSendToLibrary` while
`GetSubscribedApps` is still empty. `IsSteamProvided` ignores a `packageId == 0
&& freeLicense` answer even if `existInPackageNums > 1` so a package-0 duplicate
never permanently locks a `.lua` app as owned.
Steam then asks for the app's AppInfo and builds the card, the depot plan and
the launch config from that. The seed covers both of package 0's id vectors —
the app ids (`appIdVec`, "is this app owned") and the depot ids (`depotIdVec`,
"is this content licensed") — because seeding only the first renders the card
and plans nothing. Nothing else may add an app to the library:
returning ids from the client's subscribed-app list creates an overview entry
before the AppInfo/release-state bookkeeping Steam performs for licensed apps,
which the 11.18 client asserts on and which renders a card with no size and no
launch config.

`luadata::LibraryAppIds()` is the numeric-filename root population for per-app
PICS requests and name lookups (`ScriptEngine`, `DirWatch`, `GameNameResolver`,
`InstalledDepotRepair`); it is not membership and may be empty for a `.lua` with
a non-numeric name, which still enters the library through its seeded ids.

A reload or deferred license publish that makes an app visible after SteamUI
built its startup library list is not covered by the license answer alone: the
app enters package 0 and its AppInfo is fetched, but no card appears until the
client is asked to look again. Mid-session reloads and settled deferred
refreshes therefore queue the configured roots for a SteamUI app recheck (see
[App recheck after a pin change](#app-recheck-after-a-pin-change)).

A genuinely owned app, real Steam Family licence, or unmask-pending root is
skipped when seeding package 0 (`SeedableIds`, `ShouldExcludeFromPackage0Seed`)
and refused on on-demand package-0 additions: any `CheckAppOwnership` answer
backed by a valid non-zero Steam package (`IsDirectNonZeroPackageLicense` for
direct ownership or `IsDirectNonZeroFamilyLicense` for real Steam Family /
borrowed shares, both excluding `0` and `kPackageIdInvalid` / requiring
`existInPackageNums >= 1`), or a real license masked by package 0
(`package0Masked` on a numeric `.lua` library root that has not already
completed an unmask probe, which clears any premature spoof flag and strips the
root from package 0 once per unmask cycle), passes through untouched and clears
any earlier SteamUI overview tracking (`UntrackApp`). Non-root DLC/depot ids
never trigger speculative `package0Masked` pruning, and a library root that
answers unowned after unmasking records `unmaskProbed` so re-adding it to
package 0 never ping-pongs. Genuine Steam ownership and real Steam Family shares
belong to the account, so `LuaData` preserves `ownedAppIds` and real shares
across reloads and file unloads (while filtering `status.json` membership counts
by configured depots). Only per-`.lua` spoofs and cosmetic banners depend on
`.lua` files, so the `.lua` depots stay while PLAY and the
shared-library lock follow Steam's own answer. `[library] owner_banner_apps` is
the one case where the family flag is Aether's own stamp: `core/FamilyClassification.h`
separates that `Banner` from a `RealShare`, so the app keeps the shared look
while `luadata::IsRealFamilyShare` stays false and every `HasDepot` consumer —
depot keys, manifest overrides, the cloud gate and the achievement page — keeps
working. `AppManifestOwner::ApplyOwnersAtStartup()` runs synchronously before
hook install (`FamilyLenders::Init()`), skips stamping when
`owner_banner_steamid` matches the active login (`IsActiveBannerOwner`), and
`FamilyLenders` consults `owner_state.txt` (`ResolveEffectiveManifestOwner`) so a
stale banner stamp never poses as a Valve licence; map-derived `RealShare`
entries reconcile (`ShouldClearMapFamilyShare`) if `FamilyLenders` drops them.
`status.json` reports the populations separately
(`membership_owned`, `membership_spoofed`, `membership_family_shared`,
`membership_banner_family`, `membership_library_roots`, `package0_app_ids`) so a
support log can tell "not seeded" from "seeded but not classified".

## SteamUI app overview

AetherCore hooks `steamui.dll` only for the app-overview layer. The module is
waited for like the client and never loaded, so the hooks run on the image Steam
maps inside `steam.exe`. `BootSteps` probes it without a budget and the
`steamui_attach` worker waits up to 30 s; a build that maps it later leaves the
layer off for the session and `status.json` says so.

The only object the layer touches is the `CSteamApp` prefix declared in
`core/SteamTypes.h`: `gameId`, `appId`, `releaseState`, `ownershipFlags` and
`appStateFlags`, ending at +0x20. Nothing after that offset is declared, because
its alignment depends on members Aether never reads; a full struct would guess
the tail and put a write in the wrong field on the first layout change.

`FillInAppOverview` is a pass-through detour: it forwards the registers it
received, observes the card, and writes `ownershipFlags` only when all of the
following hold:

- `InspectOverview` accepts the object (non-zero appId, `gameId & 0xFFFFFF`
  equals appId, both flag words inside the published masks);
- the probe latched: two distinct apps matched the same layout this session;
- the app is configured by a `.lua` and Steam did not provide it as genuinely
  owned or family-shared;
- the owned bit is not already set.

The write happens on the client's callback thread; nothing queues work or
touches the object from a worker, so thread affinity is by construction. A
steamui table that publishes `[abi.CSteamApp.*]` is checked against the compiled
offsets before the first hook is armed: a contradiction latches the struct guard
and disables the write for the session instead of adapting.

### Card removal and restore

The owned bit is cached in the client object, so a `.lua` that goes away leaves
its card in the library until a restart. Two halves keep the library honest
without one, and both are reverse writes of the same bit:

- **Removal.** The watcher applies a whole change batch, then names the library
  roots that an explicitly removed file used to advertise and that no script
  configures any more (`RetiredRoots`). A save that replaces the file in the same
  batch therefore retires nothing: the temp-and-rename a save performs is parsed
  before the check runs. Rather than retiring directly on the watcher thread,
  removed roots are queued to `LicenseManager` (`BMainLoop`) so package-0
  pruning and Steam's ownership probe (`ProbeRealOwnershipOnSteamThread` /
  `ClassifyRetireProbe`) run first: genuinely owned, real Steam-family-shared,
  package-0-masked, or guard-rejected apps are untracked and rechecked without
  retiring or clearing their `Owned` bit. Unowned roots enter `retired` so
  a fill that still reaches the card takes the bit back
  (`OwnershipAction::Clear`), and `BMainLoop` hands the same ids to the recheck
  queue. The client often drops the card first, as soon as the licence goes away,
  so the retirement must not depend on that fill: the id stays retired and the
  restore pass owns it.
- **Restore.** The client keeps the object after the card leaves the library, so
  the card can be put back without a restart. `GetAppByID` is the client's own
  lookup; the detour forwards it unchanged and remembers the owner. Before the
  first write, the lookup is confirmed on two ids whose cards Aether already
  filled, so the compiled prefix is proven on objects that must exist. The
  restore pass drains both `hidden` (the bit was taken back) and `retired` (a
  removal whose fill never came): once the `.lua` is configured again it stamps
  the bit, calls `MarkAppChange` and drops the id from both sets. A lookup that
  returns no object is logged once per app; that card needs a restart.

The sets are bounded (`kMaxTrackedApps`) and every refusal is logged: a bit that
could not be remembered would be unclearable, which is why a stamp that cannot be
tracked is refused instead.

### App recheck after a pin change

A version apply rewrites the Lua and nothing else, so an app whose pins moved
may keep the build the client already has until something asks it to look
again. Only those apps are ever named: an app whose pins did not change is never
rebuilt, and the contract behind both halves is under
[Pending version changes](#pending-version-changes). `RequestAppRecheck` is that
request: it queues the ids a pin comparison selected and returns; the caller is
the thread that wrote the Lua and never touches a Steam object.

The same request carries the apps a reload *makes visible*. A `.lua` whose
`setManifestid` lines are commented out pins nothing, and the client does not
build a card from the license answer alone: the app enters package 0 and its
AppInfo is fetched, but the library keeps the list it built at startup. The diff
therefore also reports an app the file did not configure before the reload
(`PinChange::presentBefore`), and a pinless file still names its roots
(`luadata::PinsByLibraryAppForFile` answers an empty row list rather than
nothing). Saving the same pinless file again changes nothing and refreshes no
card. A removal is the other direction: a root the file stopped advertising, and
that no other script names any more, is retired, and the retirement is handed to
the same queue. The card only leaves when the client rebuilds it, because the
fill is where the owned bit is taken back; a pinless removal leaves no pin
change to compare, so the retirement itself is the rebuild.

The queue (`RecheckQueue`, 64 slots) is drained on
`CSteamUIAppControllerRunFrame`, at most 8 ids per frame, each handed to the
client's own `MarkAppChange(source, app, AppInfoOrConfig)`. The source is the
app-list owner, learned from the latest `MarkAppChange` the client makes on its
own: that detour stores the latest `self` into an atomic — a rebuilt UI or an
account switch replaces the owner — and forwards its arguments unchanged, so the
hook cannot alter what the client records. No id is ever submitted without that
owner — a queue with work and no owner waits for a later frame and reports
`no-source` instead of guessing an object. A queue that is already full refuses
the push, the refusal is logged with its count, and a refused id stays
unrechecked until that app's Lua changes again.

The drain requests a status write once it has handed at least one id to the
client, and once more the first time a frame finds work but no owner: every
write before that frame predates the calls the client made, so without these the
status file would keep describing the queue from before the reload.

`status.json` reports `steamui_attach`, `overview_fills`, `overview_writes`,
`overview_clears`, `overview_restores`, `overview_retired` (removals still waiting
for their card to be rebuilt or restored; a steady non-zero value after a re-add
means the restore could not find the object), `overview_hidden` (cards taken
back and waiting for their `.lua` to return), `overview_rejects` and
`overview_probe` (`latched`, `unproven` or `rejected:<reason>`), so "the card was
removed or restored and why not" is diagnosable without a debugger, plus
`overview_rechecks` (ids handed to the client), `overview_recheck_pending` (queue
depth) and `recheck_state` (`ready`, `no-source` when work is queued but the owner
is unknown, `unsupported` when the module never installed the
`MarkAppChange`/run-frame pair). `restore_state` says whether a taken-back card
can come back: `ready`, `no-controller` (the client never ran the lookup the
owner is learned from), `no-shape` (no lookup answer has passed the compiled
prefix twice) or `unsupported` (the lookup pattern is missing).

Not this layer: card size, install/update state, achievements and appid
translation. Each of those writes more of the client model and needs its own
validated field.

## Presence channels (`-showonline` / `-aetheronline`)

The `[presence]` section of `aethercore.toml` is the single source of truth for
per-app launch policy. AetherDesk writes it; the hooks read it through
`Settings::ReloadIfModified` (mtime check, no Steam restart). Keys:

- `default_mode = "none" | "showonline"` — policy for apps in none of the lists.
- `showonline_apps`, `aetheronline_apps`, `exclude_apps` — per-app overrides.
- Fixed precedence: `exclude > aetheronline > showonline > default_mode`.
  `exclude_apps` is a hard opt-out.
- AetherDesk keeps every app in at most one list (write-side mutual exclusion);
  hand-written configs still resolve deterministically by precedence.
- Legacy `-showonline` / `-aetheronline` launch-option tokens are still honoured
  for unmigrated configs, and are always stripped from the child command line
  (`h_SpawnProcess`) because rigid argv parsers crash on unknown arguments.

`showonline` rewrites only the outbound presence frames (the process is not
masked); `aetheronline` additionally masks the process as Spacewar/480. On the
wire the server validates the low 24 bits of `game_id`, never broadcasts an
appid the sender has no license for, and recycles `game_extra_info` into
`Friend.game_name`. For masked sessions Aether hides the real appid and recovers
it on the viewer's machine from, in order:

1. the `game_extra_info` suffix `"<name> | <appid>"` (ASCII; the invisible
   format-character variant was retired — the friends font renders tofu);
2. the same appid in `game_id` bits 32-63 (the server does not forward
   `game_data_blob`);
3. a title reverse lookup against the local library;
4. the legacy lobby-corroborated local-session fallback.

The self entry is never rewritten: doing so tears down the Spacewar session that
backs `aetheronline`. Unknown appids need a `ClientPICSProductInfoRequest`
(8903) to fill the local AppInfo cache, and the name probe is SEH-guarded.
