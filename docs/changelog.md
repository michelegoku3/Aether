# Changelog

## AetherDesk V1.7.1

### Install location and Settings

- AetherDesk now detects when it is running from a protected Windows folder
  (such as `Program Files`), blocks startup with a warning modal explaining
  why, and guards self-updates early before touching anything on disk.
- Added a **Create desktop shortcut** button in Settings under **Clear
  cache**.

### User-facing messages and errors

- Cleaned up error and success messages across AetherDesk: removed internal
  task names, raw debug paths and redundant prefixes, and standardized terms
  such as `UCO2`, `AppID` and `AetherOnline`.
- Steamless errors no longer show raw `Process status: exit code` output and
  suggest trying a crack when the bundled unpackers cannot unwrap an
  executable; crack target mismatches explain the safety check without
  dumping internal recovery details.
- Provider downloads that return HTTP 404 now show a clear not-found error.

### Store and manifests

- Search cards now show a **LuaTools** availability badge for the first 20
  non-DLC games on the page, backed by a deduplicated prober with a circuit
  breaker.
- Manifest repair falls back to LuaTools and reports clearer errors, and
  requests to the public manifest mirror send the expected `opensteamtool`
  user agent.

### Cracks and Online

- Hierarchical cracks anchor into matching game subdirectories, prioritizing
  binary matches and archive coverage and preserving crack-introduced
  subdirectories during batch target resolution.
- Removing an applied crack restores backed-up originals, and online conflict
  cleanup detects OFME `.of` wrapper pairs, restores tracked OFME originals
  and handles runtime-modified configs while keeping recovery state in sync.
- Added detailed diagnostic logging for crack target resolution/removal and
  online conflict cleanup.

### DLCs

- DLC discovery resolves depots owned directly by DLCs when
  `hasdepotsindlc` is set, keeps released delisted DLCs from `listofdlc`,
  classifies soundtrack apps as depot DLCs and preserves merged DLC depots
  across cache and mutations, with structured diagnostic logging.

### Steam sync and AetherDLL updates

- Added a post-sync integrity check for core Steam files, `bootstrap_log`
  delta parsing, an explicit post-sync state machine that waits for the
  bootstrapper to settle, and safe cleanup of paired stale `.old` Steam
  backups.
- When the installed AetherDLL version is unreadable, AetherDesk logs the
  probe diagnosis and still offers the update button; process enumeration uses
  lighter snapshots and logs Win32 kill outcomes.

### Security

- Updated `parse5` to `8.1.1` to resolve an audit advisory.

## AetherDesk V1.7.0

### Backup: local-first game backups with optional cloud mirror

- New **Backup** view (Games and Setup tabs) replaces the old placeholder:
  every game keeps a compressed save archive with metadata under
  `AetherData/backup`, and the cloud mirrors single per-game archives behind
  one remote `index.json`, so unchanged games sync with zero transfers. The
  whole backup folder can be exported and re-imported as one zip, games can be
  excluded from automatic and batch backups, and disconnecting the cloud
  provider keeps local backups active.
- Cloud providers: Google Drive, OneDrive and Dropbox sign in through OAuth;
  S3/R2 and WebDAV can be configured directly. Google Drive connects out of
  the box with Aether's own OAuth client restricted to the `drive.file` scope
  (only files Aether created); your own Client ID/Secret can still be supplied
  under Advanced OAuth. OneDrive sign-in prefers the personal drive and
  retries the other candidates instead of failing with rclone's raw error.
- Saves are backed up and restored through pinned, hash-verified Ludusavi and
  rclone sidecars with isolated configurations (your own installs are never
  touched), and path redirects make a backup made on another PC — different
  user, drive, Steam root or account — restore to the right places.
- Save folders are discovered automatically: your custom folders first, then
  Steam Cloud's own UFS rules from `appinfo.vdf` (plus the populated
  `userdata/…/remote` folder), then the Ludusavi/PCGamingWiki database, so
  games missing from PCGamingWiki still back up their saves. A per-game action
  opens the resolved save folder in Explorer.
- **Smart sync** compares local, cloud and last-synced saves: it backs up or
  restores automatically when one side fast-forwards, reports up-to-date when
  identical, and only asks when both sides really diverged. The conflict
  dialog names both PCs, shows relative times, file counts and sizes, and
  offers **Restore saves only** to proceed without closing Steam.
- Each game carries a cloud status pill (up to date, cloud newer, local only,
  conflict) and one context-aware sync action, with per-game backup/restore, a
  what-to-sync scope picker, search and filters, custom save folders, and
  force backup/restore, save paths and safety backups in an overflow menu.
  Cloud controls left the library game-actions modal; they live only in the
  Backup view.
- Games that only exist in the cloud backup — synced from another PC, with
  no local Lua — now appear in the Backup view with a **Cloud only** badge
  and their real name, and their `.lua`/manifests can be synced down to
  this PC.
- Aether artifact hashes (`.lua`, manifests, achievements) are tracked
  alongside the save hash, and the cloud status is scope-aware: it only
  compares what your what-to-sync selection includes, so a game no longer
  shows as local-only or up to date because of artifacts outside the
  selected scope.
- Achievements, playtime, `.lua` and `.manifest` files sync alongside the
  saves, merging monotonically so unlocks, stats and playtime never regress;
  playtime is written back into `localconfig.vdf` losslessly (Steam closed,
  `.bak` copy, atomic commit) and manifests are restored before the Lua.
- Every restore first takes a safety snapshot, compressed, with configurable
  retention (3/5/10) and a restore action in the Backup view.
- Auto-sync runs headless when a managed game exits — upload only, never an
  automatic restore, and it stops cleanly on a conflict instead of
  overwriting the other PC's saves.
- Transfers stream live progress (game, stage, bytes, speed, current file)
  with a **Cancel** button that terminates the rclone process tree;
  **Sync all** uploads Aether artifacts in at most two batched transfers
  instead of one per game and reports per-game progress. Conflict resolution
  shows the same live progress and cannot be dismissed mid-resolution.
- Robustness: a Ludusavi restore that writes nothing is reported as an error
  instead of a success; games Ludusavi has no saves for no longer fail the
  sync (their Aether artifacts still sync); restoring achievements/playtime
  asks to close Steam immediately instead of queueing behind a running sync;
  result messages say plainly whether saves, Aether data, both or neither
  were synced; the cloud status check no longer stays stuck on "checking".
- Cloud sync fails closed on a corrupt, unsupported or unreachable remote
  `index.json` instead of treating it as an empty cloud, and batch sync
  commits the index after each game before advancing the local checkpoint, so
  an interrupted run cannot strand local state ahead of the remote index.
  Copying a portable AetherDesk folder to another PC no longer reuses the
  first PC's cloud identity: the machine id rotates and sync checkpoints
  reset, so it cannot silently overwrite that PC's cloud saves.
- Removed: the "Local folder" cloud provider and the "Enable Cloud Saves"
  toggle — local backup is always on, the cloud is an optional mirror.

### ADD DLCs

- **ADD DLCs is now a real feature** instead of a placeholder notice: pick an
  installed game on Home to browse its DLC catalog with artwork and status,
  search and filter it, and add entitlement or depot DLC to the game's
  `.lua` — including games you legitimately own, which get a DLC-only Lua
  that never re-declares the base game. Depot DLC keys come from LuaTools or
  a Hubcap/Ryuu/DepotBox bundle.
- The window works on the whole selection at once: one **Add** applies base
  DLC immediately and only asks for a decryption-key source when depot DLC
  are included, and **Disable**/**Remove** act on every selected DLC
  together. **Remove** is only offered for owned games with a DLC-only Lua,
  where removing DLC from the `.lua` is meaningful.
- Hidden or pre-purchase DLC with no Store page show the base game's artwork
  and a resolved name instead of a blank row, and the window no longer closes
  on an accidental backdrop click.
- New **Tools** tab in the Add DLCs window installs SmokeAPI or CreamAPI into
  a game folder for DLC that stay locked in-game: the original
  `steam_api[64].dll` is backed up once as `steam_api[64]_o.dll`, switching
  unlockers never overwrites that backup, and uninstalling restores the
  original DLL. SmokeAPI is downloaded automatically; CreamAPI is loaded
  from DLLs you place in Aether's local cache, and Aether says so plainly.
- Removing a Lua (or a DLC depot) from an owned, installed game no longer
  leaves Steam stuck in a "Missing decryption key" loop: Aether keeps the
  removed depots' decryption keys and restores their local manifests so
  Steam can finish reconfiguring and delete the DLC files. A corrupt
  retired-keys store is quarantined instead of being overwritten.

### Steam client updates: approved build, pinned update and downgrade

- AetherDesk knows whether a Steam client update is approved for Aether: it
  reads the local channel and build and compares them with the published
  approved build, fail-closed when anything is unknown, cached for 15
  minutes and degrading to "unknown" offline. The Steam panel shows the
  local client build (`s…` for stable, `b…` for beta).
- When a verified update is ready while updates are blocked, a pulsing green
  dot marks the Aether tab; when the client runs ahead of the approved
  Stable build, a red dot flags it instead.
- One-click pinned sync replaces the unlock–launch–reblock dance: the Steam
  card shows a single **Update** (or **Downgrade**) button when a verified
  pinned build is ready; packages are downloaded from Valve, hash-verified
  before anything is touched, applied through Steam's own bootstrapper with
  a progress bar, and updates are locked again afterwards. Stable channel
  only: the sync refuses to run on Beta (or when the channel cannot be
  verified) instead of switching the installation to Stable itself, and
  reports whether Steam was updated or downgraded. Its config backup lives
  in the temporary work folder and is cleaned up on completion.
- Blocking Steam updates now also disables the bootstrapper's self-update in
  `steam.cfg`, so Steam cannot update itself around the block.
- **Download games with updates on** no longer requires a valid Hubcap key:
  the warning popup and the save-time validation are gone.

### Store, sources and downloads

- New opt-in **Add** button on Steam Store game pages (Settings → Show "Add"
  button on Steam Store pages, off by default): adds the game to the library
  through the top-priority source without opening AetherDesk, shows
  Adding/Added state live, follows library removals, and never touches
  Steam's internal windows.
- Missing manifests are looked up on the free LuaTools mirror before Hubcap
  generation is used — in Store downloads, version changes, manifest repair
  and Workshop sync alike — so a sync no longer needs a Hubcap key, or
  spends Hubcap quota, for manifests the mirror already has.
- Store downloads run as tracked jobs: starting a second download for the
  same game is refused, progress follows the real phase, and a download can
  be cancelled before it commits — including while a DepotBox server build
  is still running. Manual version edits and manifest repair run as the
  same tracked, cancellable jobs and verify every pinned manifest before
  committing, so a failed resolution leaves the installed Lua untouched.
  Download and version modals show the live job phase with a Cancel button,
  and reopening a modal during a running job shows its real progress.
- A store install is refused before anything is written when a referenced
  manifest is missing, and manifest/Lua publishing is verified before the
  atomic swap, so a failed or interrupted install no longer leaves a Lua
  pointing at missing manifests or half-deleted files. Restoring local
  manifests verifies each file before it replaces anything and refuses an
  invalid Steam folder.
- The Store download modal marks which of Hubcap and LuaTools actually has
  the game, checked when the modal opens (LuaTools only when signed in);
  Store cards no longer probe availability for the whole page. Settings
  shows the live LuaTools daily usage (`used/25`, with a star for
  supporters), and source checks use the direct backend first with the
  authenticated proxy as fallback.
- DepotBox is hidden by default: enable **Show DepotBox source in Store** in
  Settings to bring back the source and its API-key field. A saved key is
  kept.
- Store search handles mixed CJK + Latin titles, Steam hardware (Steam Deck,
  Valve Index, controllers, docks) no longer appears in results, and an
  app-details reply for a different game is rejected instead of being shown
  under the requested one. Requests keep working when the system DNS is
  blocked or sinkholed via a Cloudflare DNS-over-HTTPS fallback for the rest
  of the session.
- Store downloads fall through to the next LuaTools source and tolerate
  transient DepotBox poll errors; Hubcap outages are reported as errors
  instead of an empty result list.
- The DepotBox API key is only sent to DepotBox itself: external download
  links must be HTTPS and are fetched without credentials, and provider
  package downloads are size-capped so a hostile or broken upstream cannot
  exhaust memory.
- A cancelled or interrupted Hubcap generation no longer leaves other
  requests hanging or silently eats a unit of the daily quota: waiters are
  woken with an error and the reserved unit is returned — but a generation
  reserved before midnight EST no longer refunds quota into the new day,
  and in-flight deduplication is scoped per API key. A corrupt Hubcap quota
  file no longer silently resets the daily budget: it is preserved aside for
  diagnosis and generation is refused until it is dealt with (a missing file
  still starts at zero).
- Workshop sync picks up a new subscription as soon as Steam records it,
  instead of waiting for Steam to write it into the appworkshop file.
- Manifest repair now says how many manifests it restored from the local
  backup, instead of reporting that nothing needed repairing.

### Library, versions and game updates

- The broken **Auto** build-switching tab is gone for good: Change Version
  opens the per-depot manual editor directly, and the unused Lua history
  listing went with it.
- The Manual Change Version editor now also marks Steam China, ARM and
  low-violence depots with the reason AetherDLL skips them, and no longer
  shows a permanent "Lua ready" banner when the rows are valid.
- A version switch first restores the currently mounted depot manifests into
  `depotcache`, so Steam can compute the update/downgrade delta locally;
  missing source manifests are logged and never block the switch.
- The Game Updates window lists every Lua game with its update state (On /
  Blocked / No pins) and lets you search, filter and select exactly which
  games to block or unblock, instead of applying to all of them at once;
  rows show landscape header thumbnails with fallbacks.
- Bulk local import isolates broken files: a malformed pin, a non-numeric
  `.lua` name or a locked game is skipped and reported instead of aborting
  the whole import, and the valid files still land.
- The library count reads "X games" and the Refresh button is gone from the
  toolbar (the library refreshes on its own); Repair Workshop stays.
- Steam's new sharded AppInfo cache (`appcache/appinfo/*.vdf`, v30) is read
  for depot host hints and Steam Cloud save rules, with the legacy
  `appinfo.vdf` (v29) as fallback; corrupt or half-written buckets are
  skipped instead of failing the scan. **Repair Cache** moves the sharded
  v30 directory aside (and any stale v29 file with it) so Steam rebuilds
  the cache on the next start, and ACF repair preserves CRLF line endings.

### External tools, elevation and updates

- Steamless and UCOnline2 are no longer bundled with AetherDesk. Each is
  downloaded on first use, pinned to an exact version and verified by
  SHA-256 before it is installed; an outdated or incomplete copy is offered
  as an update or reinstall instead of being run.
- Downloaded external tools are integrity-checked before every use (per-file
  SHA-256 manifest; GitHub-only HTTPS downloads with published-digest
  verification for the DLC unlocker), an interrupted tool install recovers
  its previous version instead of deleting it, and an interrupted Steamless
  executable swap is rolled back on the next run.
- AetherDesk no longer asks for administrator rights on every launch.
  Elevation is requested only for the operations that need it, such as
  Windows Defender exclusions, and a permission error offers a **Restart as
  Admin** action instead of dead-ending.
- Desk and DLL update packages are verified against their published SHA-256
  digest and the extracted binary's embedded version must match the release
  tag before anything is installed; test-channel DLL builds can no longer
  silently downgrade a newer installed or stable DLL, and releases now ship
  `.sha256` sidecars.
- Online (UCO2) state and preferences are updated under a file lock with
  corrupt files quarantined instead of silently reset; enabling online on a
  moved install backs up the original `steam_api` DLL at the new path
  first; disabling with a missing recovery journal and an unknown game
  folder refuses and keeps the state instead of stranding UCO2 files.
  Online **Disable** stays clickable when the UCOnline2 bundle is missing,
  verbose logging is off by default, and crack apply/remove and the
  AetherOnline toggle run off the UI runtime so they no longer stall the
  app.

### Steam lifecycle and settings

- Restarting Steam from AetherDesk asks Steam to close cleanly first and
  only force-kills it if that times out, and the Desk window no longer
  freezes while Steam exits. Steam started from AetherDesk is fully detached
  from its process tree and Job Object, so Task Manager no longer groups
  Steam (and its games) under AetherDesk.
- Saving settings that need a Steam restart (Store Add button, library
  banner) now asks first: confirm to save and restart Steam, or cancel and
  keep editing; nothing is saved until you confirm.
- The missing-Steam-path warning has a single action, **Go to Settings**: it
  can no longer be dismissed with Later, Escape or a backdrop click and left
  unresolved. The Save Settings button shows **Saving...** and stays
  disabled while a save is in flight. An external edit to `settings.json`
  made while AetherDesk is reading or saving can no longer be masked by the
  in-memory settings cache.
- LuaTools sign-in survives transient refresh failures (429/5xx keep the
  stored session; only a real rejection signs out), and concurrent
  refreshes are serialized so they cannot consume the same single-use
  refresh token.

### UI, achievements and diagnostics

- Status messages are top-centre toast notifications instead of inline
  banners scattered through the views and modals, so results and errors are
  visible wherever the action was started.
- Achievement icons load again for games whose artwork Steam moved to the
  new CDN path: the modal tries the new locations first and falls back to
  the legacy one. Float achievement stats are decoded as floats instead of
  showing their raw bit pattern as a huge integer, and the achievements
  list can no longer be overwritten by a stale load.
- Appearance auto-save no longer persists unrelated unsaved Settings edits,
  the spoof App ID field can be cleared and retyped, busy states cover the
  online clean action, and a failed restore no longer leaves the Aether
  view stuck updating. The persisted cover cache evicts its oldest entries
  over the cap instead of the newest.
- Log exports bundle sanitized diagnostics — a Lua summary without keys or
  tokens, the managed games' ACFs, depotcache/backup indexes and a redacted
  config snapshot — plus Steam's `cloud_log.txt`, so a shared `AetherLogs`
  zip explains the on-disk state without leaking secrets.

## AetherDesk V1.6.0

### Achievements

- Achievements can be edited from the Library: unlock or relock a single
  achievement, or all of them at once, with a live progress count.
- Hidden achievements can be revealed, and the list can be searched.
- Every save is written to Steam's stats cache and to Aether's backup together, so
  AetherDLL does not revert a deliberate relock on the next start.
- Achievements that track a progress stat move it with them: unlocking raises the
  stat to the highest unlocked tier, relocking brings it back down.
- Steam must be closed to save. Aether asks first and, once accepted, closes Steam
  and the running games.
- A 10-second confirmation warns that the change reaches the Steam profile and may
  not be reversible; it can be dismissed for good.

### Store

- DepotBox (`depotbox.lol`) is available as a download source, with its own API key
  in Settings.
- A DepotBox download runs as a server-side job: start, poll, then fetch. A build
  that takes minutes no longer blocks the other sources or another game.
- A job status whose optional fields are shaped differently from the documentation
  no longer fails a download that is otherwise readable.

### Depots and versions

- The Manual Change Version editor marks the depots that cannot run on this PC
  (32-bit on a 64-bit system, Linux, macOS, Steam Deck) with a short reason, and
  keeps the edit behind a confirmation.
- Lua manifest rows say why a depot is skipped on this PC.

### Steam updates

- Turning Steam updates back on deletes `steam.cfg` instead of writing `Disable`,
  so a malformed file can no longer keep updates blocked.
- The update toggle requires Steam to be closed and offers to close it and the
  running games.

### UI

- Several screens are more polished: the achievement popup, the version table and
  the non-host depot rows have cleaner spacing, alignment and colours, and the
  hover tooltips that duplicated the row text are gone.
- Instructions are clearer: the LuaTools login popup names the Discord channel to
  use, and the achievement save warning says plainly what the change does.

## AetherDesk V1.5.2

### Library and Lua scripts

- The Backup sidebar entry and the ADD DLCs button on Home are clickable and open a
  popup that explains their current state and the next step.
- Removing a Lua from the Aether library removes the game from Steam without a restart.
- The `.lua` of installed games can now be removed, to unlock DLC on legitimately owned
  games or to disable a broken family share.

### Family banner

- The Family Banner no longer offers the local account as the owner, and the race
  condition that displayed BORROW is fixed.

### Steam lifecycle

- Fixed a crash at Steam startup when Steam was restarted through AetherDesk.
- Fixed a restart that ran while some Steam processes were still alive and left the
  client in a broken state.
- Closing and restarting Steam now covers every Steam process (including
  `steamwebhelper`) and the running games; when Steam does not close, AetherDesk reports
  it instead of continuing.
- Added a **Close Steam?** popup: install, uninstall and reset ask for confirmation and,
  once accepted, also close the running games.
- A game that does not close is reported by name instead of being left running.

### Updates and the updater

- The updater detects and installs updates faster and shows a progress bar.
- Safeguards cover an update that arrives corrupt for any reason: a failed update
  restores the previous version and relaunches it.
- The progress bar covers every phase (download, extraction, swap, relaunch), and the
  live phases are shown in the AETHER panel with percentage and elapsed seconds.
- The download is streamed with a percentage, rejects server error pages, refuses a
  second concurrent update, and uses network timeouts so it cannot hang.
- The AetherDesk and AetherDLL update checks share one release list, so startup performs
  one lookup.

### Steam and Hubcap

- AetherDesk warns when the Hubcap key has expired.

### Diagnostics

- Added logs in previously dark parts of the code to make diagnostics easier.

### Files and tools

- File handling was reworked on several paths so truncation and corruption are avoided.
- Fixed a bug that prevented Steamless from being applied to some games.

### UI

- Minor UI/UX improvements across the app.

### Build

- Frontend dependencies updated and the reported vulnerabilities resolved.

## AetherDesk V1.5.1

### Settings, appearance and themes

- Added the **Wonderland** theme (CRT scanline and pixel-art aesthetic) and
  updated the Cyberpunk 2077, Frieren, Goldmine, and Halo default themes.
- Theme updates are hash-protected: default themes are updated only if their hash
  matches the known defaults baseline, preventing accidental overwrites of modified
  user themes or custom themes sharing a default theme name.
- Bundled the complete reference `.css` stylesheet into AetherDesk, making it easier
  to create and inspect custom themes.
- Modified settings now prevent closing AetherDesk via the window close (X) button
  until changes are saved or discarded.
- Reorganized the Settings section: nested options are visually clearer with improved
  grouping, alignment, and UI consistency.

### Steam and versioning

- Added a **Repair Cache** button in the Steam settings section to scan and fix
  invalid `.manifest` entries inside `appmanifest_<appid>.acf` files.
- The Change Version modal backdrop click-to-close behavior is disabled, preventing
  accidental closure and loss of changes when clicking outside the dialog.

### Logs and diagnostics

- Reorganized Aether's logs and added Steam client logs to the collection bundle,
  capped to the last 12 hours with byte-safe tailing to make identifying bugs easier.

## AetherDesk V1.5.0

### Library and install state

- Steam's install state is read properly now: a game is *installed*, *installing*
  or *not installed*, taken from the ACF `StateFlags` rather than from "the folder
  exists". A paused or cancelled first download no longer counts as installed.
- The library shows an **Installing** badge on the card and a fourth filter
  (all → installed → installing → not installed) with its own icon.
- The folder watcher now binds every library's `steamapps` and diffs an install
  projection, so a real Steam install, update or uninstall refreshes the library
  without pressing Refresh.
- Actions guard against Steam writing the game: Apply Crack, Remove and Online
  re-read live state (new `resolveLiveGame`) and refuse while an install is running.
- A local import reuses Steam's own folder name for a game Steam is still writing,
  and a directory whose watch cannot be bound is retried on its own timer instead
  of being counted as observed.
- Fixed: an installed `.lua` game was shown as coming from a nonexistent family
  share together with an "outdated" warning.

### Settings and configuration safety

- Saves are three-way. The Settings screen sends the baseline it loaded, the
  backend compares and answers `SETTINGS_CONFLICT` instead of overwriting, and the
  screen shows a "changed elsewhere" banner with a reload action.
- New `config_document.rs` edits TOML losslessly through `toml_edit` and detects
  external changes; a pending journal plus `settings.last-good` allow recovery.
- A corrupt or unreadable `settings.json` no longer dead-ends the app: the file and
  `provider_credentials.dat` are quarantined aside, the app starts from defaults,
  and save, reset and acknowledge keep working.
- New `get_settings_health` separates a fresh install from a corrupt fallback, and
  Settings shows a red banner in the latter case, cleared after a successful save.
- Defaults live in one place: the serde defaults are named constants shared with
  `impl Default`, so a fresh install and a migrated file cannot diverge.
- Typed error codes (`core/error.rs` with `coded`/`split_code`) replace text
  matching for `SETTINGS_CONFLICT`, `GAME_STATE_CONFLICT`, `GAME_BUSY`,
  `HUBCAP_KEY_REQUIRED_FOR_UPDATES` and friends.
- A failing `getSettings()` at startup is caught and logged instead of aborting
  hydration; appearance, update checks and the Steam-path warning still run.
- `AppSettings` field order now matches the Settings screen and a test pins the
  serialized key order.

### Games: crack, online, versioning, backups

- **Per-game mutation guard.** A new `game_mutations` module takes a lock per
  (canonical Steam root, AppID) with an optimistic plan, answering `GAME_BUSY` or
  `GAME_STATE_CONFLICT`. Store installs, crack applies, online enable/disable and
  local imports all go through it.
- **Crack is transactional.** A `crack_<app>.state.json` journal records
  had_original / applied / pending hashes, originals become immutable, staging must
  sit outside the game root, and a reapply refuses an original that changed — so a
  second crack never treats the previous crack as the original files.
- **Crack placement.** Counterpart-free files now land in the real content root:
  the game folder is descended when the `installdir` holds a single wrapper folder
  named like itself or containing a matching `.exe`, and descent stops when the
  `installdir` has its own `.exe`.
- **Visual-novel patches.** The installer is waited on and its exit status checked
  (polled every 50 ms, bounded at 180 s), and a run that applied nothing is reported
  as an error instead of a success.
- **Online (UCO2/OFME).** Enable publishes binaries atomically, and a failed first
  enable replays the journal backwards and removes its backup; a presence failure
  after a successful deploy is a warning, not an error. Disable works without a
  recovery journal (it asks for confirmation, removes UCO2 files, keeps originals
  and warns about integrity), survives lost journals and cross-drive libraries, and
  treats an empty leftover backup directory as a no-op.
- **Crack and UCO2 cannot coexist.** Apply Crack refuses while UCO2 files are
  present, and the OFME banner gained a Clean button that removes both file sets
  after confirmation and clears the online state.
- **Versioning.** A version change no longer inserts old depots when a specified
  manifest cannot be resolved — the snapshot reconstruction fails instead of
  returning partial pins. Bookmark toggles roll back if the backend refuses and
  report why, the progress listener is torn down on unmount, and the disabled Auto
  tab is marked as under maintenance with a badge.
- **Backups.** A Desk-modified Lua (hand edit, update toggle) is archived into
  `history/` only and never overwrites the pristine `lua/<app>.lua`; the store
  install reads the Lua before and after applying the update policy so the pristine
  copy survives; the import mirror is written atomically.
- `localconfig.vdf` is committed through a sibling temp file with `sync_all` and a
  rename, after a `.bak` copy, so an interrupted edit can no longer truncate the
  Steam client configuration.
- **Uninstall** deletes only byte-identical files from a SHA-256 allowlist instead
  of wiping the install root, so files the user put there survive.
- Bulk local import publishes manifests before any Lua, copies atomically, keeps a
  pristine copy per Lua, and reports per-file failures ("Warning: N items failed")
  instead of failing or succeeding as a whole.

### Store

- A failed search reports the failure: `useStoreSearch` exposes `error`, the view
  shows a "Search failed" banner, the stale grid is cleared and the "no games
  found" empty state is suppressed.
- New `providers::health` tracks which sources answered; an empty result from
  sources that never answered now says "Steam and Hubcap are unreachable" instead
  of "no games found".
- New `providers::hubcap::network` classifies DNS, reset, timeout and TLS faults,
  rejects HTML block pages before the ZIP parser, and explains ISP/DNS/firewall/VPN
  causes.
- The MOED/oureveryday source is gone: provider, dispatch and sentinel key removed,
  so latest and specific-version downloads always go through Hubcap.
- The Hubcap usage counter shows the daily game limit again (25, not 1500
  manifests) and its cached stats snapshot is invalidated on a successful
  generation, so the badge updates without a restart.
- The search cache is pruned: entries older than 14 days are dropped and the cache
  is capped at 200 queries, evicting the oldest.
- Store opens on "latest" instead of "upcoming", with a one-time migration that
  only rewrites the old default.
- The trending cache is warmed on the deferred startup task, so opening the store
  reads a fresh entry instead of waiting on Steam.

### Workshop

- New scoped `appworkshop_*.acf` parser: it reads only the direct children of
  `WorkshopItemsInstalled` / `WorkshopItemDetails`, so per-branch `manifest_history`
  indices are no longer mistaken for Workshop IDs and no quota is burned on them.
- Discovery only treats installed items with a positive manifest as repair targets;
  not-yet-installed subscriptions are a separate list and empty content folders are
  flagged.
- Repairs return one row per item (ready / deferred / failed / unavailable, reason,
  HTTP status, mod title, empty content) and open a dedicated report popup instead
  of a toast; a partially failed run says how many items still need another Repair.
- Terminal Hubcap 404s are remembered for 24 hours keyed by item and manifest, with
  pruning, and a local or cached manifest always wins over a remembered 404.
- `manifestGid` is serialized as a string, because GIDs exceed JavaScript's safe
  integer range.
- Manifests are staged only: the `steam://workshop/downloaditem` spawn, its
  `workshop_auto_download_content` setting, the download caps and the deferral are
  all removed.
- The commit gate no longer covers the Hubcap network call: generation runs outside
  the lock and only the cache write plus depotcache install hold it.

### Updates and the updater

- `--apply-update` validates the install root before writing anything (absolute, no
  links or reparse points, not a protected folder, contains the running
  `AetherDesk.exe`) and exits 1 when it does not match.
- The updater copy is staged in a fresh `run-<pid>-<n>` directory and its SHA-256 is
  verified against the running executable before spawn, and again right before.
- A valid install below a reparse point (a redirected Desktop or Documents) is
  accepted: only the path itself is checked, not its ancestors.
- `build_desk.cmd` and the updater refuse before the app exits, so a bad root is a
  message instead of a silent close.

### Startup and performance

- Startup is deferred: only critical migrations run before the UI accepts IPC;
  legacy cleanup, shell shortcuts and the Start Menu sync go to a blocking worker
  after the first frame, with one settings snapshot and per-step timings in a new
  startup log line.
- The Steam library cache is warmed from the App IDs the provider already scanned
  instead of walking every ACF again, and the DLL status read no longer triggers the
  network update check.
- Store, Library and Settings take an `active` prop, so cover preloads, trending
  top-ups, Denuvo enrichment and the Settings bootstrap only run for the visible tab
  and only on first open.
- Settings reads are cached per config directory keyed by mtime and size of
  `settings.json` and `provider_credentials.dat`; a hit skips the mutex, file lock,
  recovery probe and DPAPI, and any pending journal disables the cache.
- The Logs screen pauses polling entirely when the tab is hidden and keeps row
  identity stable, so appended lines no longer re-render the list.
- Typeahead renders 20 results at a time and grows on scroll or keyboard selection.
- Clear Cache now also drops the process-lifetime caches (store suggest and meta,
  GitHub releases, Hubcap key validation and usage), reports file and memory counts
  and asks the UI to drop cover and hero caches, rescan the library and clear store
  results.
- `build_desk.cmd` skips `npm ci` when the lockfile stamp matches and runs the gates
  in parallel.

### Security and robustness

- Content-Security-Policy enabled (it was `null`), pinned by a snapshot test that
  fails unless the change is reviewed.
- `reveal_in_file_manager` only accepts paths inside app data, the install root or a
  Steam library, canonicalized through the first existing ancestor.
- Theme, wallpaper and icon names are validated: separators, `..` and absolute names
  are rejected, so a name can no longer escape the config folder; SVG is no longer
  accepted as a background format.
- 7z entries are validated (absolute and `..` paths skipped) and published through
  temp + rename; ZIP extraction decrypts per entry, so encrypted archives expose
  their entry names without the password.
- Archive passwords no longer reach messages or logs, and failures are one short
  line ("password rejected" vs "invalid archive") with per-format causes only in the
  log.
- Wallpapers over 8 MiB are refused instead of being base64-loaded into the WebView
  on every appearance refresh.
- Log reads are bounded: `tail_lines` is clamped to 1..=10,000 and tails seek from
  EOF with a size cap instead of loading whole files.
- Defender exclusion failures map to fixed summaries; only the first 300 characters
  of a stderr line reach the log, with no paths in the user-facing text.
- File and folder pickers return an error instead of a silently lossy path, atomic
  temp names are built from the OS string (no U+FFFD collisions), and every atomic
  write goes through one `state_io::write_atomic`.
- The hand-written Base64 encoder is gone in favour of the `base64` crate.
- Frontend error handling is typed: `toErrorMessage` / `isUserCancellation` replace
  `catch (err: any)` across views and modals, and `shortenPath` truncates by code
  points so emoji are no longer cut in half.
- The LuaTools sign-in callback is bound to a per-flow 32-byte `state` carried inside
  `redirect_to`, on a `127.0.0.1` loopback literal; a foreign callback can no longer
  complete the sign-in.
- Only one instance runs per session, which matters because mutation locks are
  process-local.
- The unsaved-changes guard is installed in the right lifecycle phase, drops the
  pending action when a save fails instead of stacking dialogs, and long-running
  status messages are no longer wiped by the 6 s timeout.

### UI and quality of life

- Settings reorganized into Aether / Steam / Providers; provider panels share one
  group rhythm, Reset opens a Yes/No confirmation, the Browse button moved inside the
  Steam path field, and the Steam section toggle reads "Show every game you are
  playing to friends".
- Library banner gained the family-share controls and a note that Steam must restart
  for the spoofed owner to appear.
- Steamless, Steam and the sidebar: the Start/Restart label re-checks Steam every 2 s
  while visible, so closing Steam returns the button to Start.
- The app window can actually be closed (the Tauri capability was missing) and the
  webview receives its push events again (new `capabilities/default.json`).
- Devtools open only after Save and only when the saved opt-in is on.
- Dead UI removed: `SyncStatusModal`, the sync-status event and `types/sync.ts`; the
  Apply Crack tooltip is replaced by a click-time message; UCOnline2 errors are short
  sentences without searched paths.
- The uninstall dialog and the modal copy now say that user files are kept, and the
  Reset Steam path popup replaces the old uninstall "Steam clean" dialog.

### Build, quality, docs and tooling

- Full build gate: `cargo fmt --check`, Prettier, clippy with `-D warnings`, `cargo
  audit`, `cargo machete`, knip (`check:unused`, with a self-test that plants a dead
  export to prove it detects one), the frontend test suite and `check:docs`.
- Frontend test suite added (Vitest + jsdom + Testing Library with Tauri IPC mocks,
  about 20 files, v8 coverage thresholds) and wired into `npm run verify`.
- `check_docs.mjs` guards the documentation: index coverage, relative links and
  anchors, cited repository paths. `docs/INDEX.md`, `glossary.md` and
  `shared_contracts.md` were rewritten around it.
- Contract fixtures (`Tools/contract_fixtures/manifest/`, 2 valid + 7 malformed
  blobs plus a `TABLE.md` of verdicts) asserted by both the Rust and C++ validators.
- Secret scanning (gitleaks), a repo-wide rustfmt and Prettier normalisation, and
  `npm audit` turned from a mutating `npm audit fix` into a non-mutating
  `--audit-level=high` gate.
- `.gitattributes` forces CRLF for `.cmd`/`.bat`/`.ps1` (cmd mishandles LF after
  label jumps) and LF elsewhere so the Prettier gate stops failing on Windows.
- Test-coverage artifacts are no longer committed.
- `Tools/bump_version.cmd` / `bump_version.ps1`: interactive version bump with
  `X.Y.Z` validation, expected-match counting per file, `-DryRun` and write-back
  verification, covering all five Desk version carriers.
- Dependency work: `zip` 1 → 9, `windows-sys`, `getrandom`, `h2`, `rustls`,
  `rustls-webpki` re-resolved, `ctutils` 0.4.5 for RUSTSEC-2026-0385, `undici` and
  `zod` past their advisories, Tauri pinned at ~2.11 with a version check script.
- Documentation: new root `AGENTS.md` with task routing and conventions, an expanded
  `README.md`, `docs/quality-gates.md` (including the non-elevated
  `AETHERDESK_NO_ADMIN_MANIFEST=1` run and Defender `os error 225`), a 215-line
  updater testing guide, and CI documented as tag-only by design.
- All remaining Italian text was translated to English, comments and docs included.

### Internal (no behaviour change)

- Module splits: `store.rs` → `application/store/*`, `pins.rs` → `pins/*`,
  `hubcap_update_monitor.rs` → six modules, `library_events.rs` → three, `settings.rs`
  → `settings_model` + `settings_repository`, `crack/apply.rs` → hashing/io/paths/
  recovery, `store/service` → mapping/model.
- Frontend splits: `SettingsView.tsx` (892 lines) → settings hooks, `StoreView.tsx`
  → search bar / grid / download modal / hooks, `App.tsx` → `app/` hooks,
  `GameInfoModal` and `GameCover` → helper modules.
- HTTP clients come from one process-wide registry keyed by timeout and headers, so
  every provider and Steam metadata call shares a connection pool.
- Steamless output is drained into a 64 KiB ring buffer instead of `read_to_end`.
- Six clippy passes over the backend (checked casts, `let-else`, SAFETY comments,
  `sort_by_key`, `div_ceil`, lifetime elision, dead exports removed) plus a
  repository-wide lint policy in `Cargo.toml`.
- A cross-process lock file per game was removed: coordination is in-process only,
  and `docs/shared_contracts.md` says so.
- Legacy compatibility dropped: Roaming/ProgramFiles and old-settings adoption,
  legacy wallpaper and `aether.ico` paths, `-aetheronline`/`-showonline` launch
  options, and the `dwmapi.dll` proxy bookkeeping in the DLL installer.

## AetherDLL V1.1.1

### Manifests and Workshop

- ManifestDeX manifest request codes are now validated against the Steam CDN
  before being served to Steam, and local manifests no longer synthesize an
  `mrc 0` reply.
- Added a public LuaTools mirror fallback with cooldown for manifest fetches,
  wired fallback availability into the MRC circuit breaker, hardened the
  rejection window and duplicate guard, extended the MRC receive wait budget,
  and escalated with diagnostic logging before notifying waiters.
- Added a bounded wait for proactive Hubcap manifest fetches.
- DirWatch now parses pending manifests from Workshop ACF files and
  prefetches them automatically.

### Presence and `exclude_apps`

- `exclude_apps` is now enforced as a hard opt-out in launch policy and in
  `GamesPlayedRewriter`.
- Spoofed session resolution is gated by PID, library path and
  `exclude_apps`, and the `spawnedAppId` lifecycle is unified inside
  `PresenceSession`.

### Ownership tickets and stability

- Valid Steam ownership tickets pass through directly, sub-app tickets are
  forged when needed, and active warmup prepares ownership tickets for
  cold-start forging.
- Background workers and DirWatch holders are kept alive across process exit
  to prevent shutdown crashes.

## AetherDLL V1.1.0

### Depot plans: realm, language and disabled DLC

- Depot plans now also skip depots for another Steam realm (Steam China vs
  global), low-violence builds and another CPU architecture (ARM vs
  x86/x64), so they can no longer overwrite shared game files or bloat the
  install.
- Language depots follow the game's configured language from Steam's own
  `localconfig.vdf` first, then the Steam client language or the Windows UI
  language, falling back to English — instead of downloading every language
  pack in the Lua.
- Fixed: a DLC disabled in Steam's Properties → DLC could be
  force-downloaded back (or block its own uninstall) when Aether repaired
  the depot plan; disabled DLC depots are now read from `localconfig.vdf`
  and left out of the plan, even on a fresh install plan.
- A single malformed `setmanifestid` pin no longer unloads the whole
  `.lua`: that pin is skipped with a log warning and the rest of the game
  is kept. Editing only a manifest pin in a `.lua` no longer churns
  package 0 or forces a licence refresh: hot-reloads prune only the IDs
  that actually disappeared.
- Manifests left in `Steam\config\depotcache` by other tools are published
  into `Steam\depotcache` (after a format check) so Steam can actually use
  them, and an already-authorized Valve manifest reply — owned/free games,
  shared redistributables — is never overwritten. A restored manifest is
  size-checked before it is published, so a torn copy can no longer leave
  a truncated manifest that looks present.
- When Steam asks for a manifest request code that is not available
  locally, one is fetched from ManifestDeX before falling back to staging
  the manifest itself, so fewer downloads need a Hubcap generation; a
  download no longer briefly fails with a "no internet connection" error
  while that lookup is still in flight.
- The Hubcap quota gets the same midnight-rollover guard as Desk: a failed
  generation reserved before midnight EST no longer refunds quota into the
  new day. The proactive manifest worker can no longer deadlock shutdown,
  and its retry queue tracks explicit queued/in-flight/backoff phases so a
  depot is never fetched twice at once.

### Library, licences and uninstall

- Fixed package 0 seeding being blocked by an unrelated pending licence
  refresh, which could leave Lua games missing from the library; on
  accounts with no Steam licences, SteamUI no longer gets stuck on the
  startup spinner — the licences-changed reload is only forced once package
  0 actually carries entries.
- Installed games no longer get stuck on a bogus "Update Required" when
  Steam plans their depots before the Package 0 licence rebuild lands; the
  stored depot config is kept until the rebuild completes. Update checks
  requested during the rebuild are deferred and run once it lands instead
  of reporting a false up-to-date, and if the rebuild retry budget runs
  out the deferral is released instead of blocking depot plans
  indefinitely.
- Uninstalling an Aether-managed game in Steam now cleans up its leftover
  folder automatically — crack/online files Steam leaves behind included —
  while refusing to touch a folder another installed game still uses or one
  whose manifest is only being rewritten.
- Retired depot keys are retained and served for Steam teardown, so
  removing a Lua or DLC depot from an owned, installed game no longer
  leaves Steam stuck in a "Missing decryption key" loop.
- If AetherDesk was moved, its empty data folder is no longer recreated at
  the old location: the stale pointer disables Desk backups and
  configuration for that session, and Steam startup warns with the steps to
  reconnect it. Startup warnings never stack — only the most severe one is
  shown (Steam beta, moved folder, then inactive Hubcap key).
- The Steam beta's extended ownership struct is no longer treated as a
  layout mismatch: both the stable and beta shapes are accepted, so
  ownership handling keeps working instead of degrading.

### Presence, spoofing and online

- With a foreign spoof (UCO2/OFME) active, Spacewar stays the topmost
  played game even when a helper tool registers the real app after launch,
  and game invites sent from the overlay during a spoofed session are
  rewritten to Spacewar (480), so friends can actually join the lobby.
  Presence clears when the topmost game stops being a managed spoof instead
  of lingering on the previous game.
- Fixed the `BuildSpawnEnvBlock`/`SpawnProcess` hook signatures, so the
  Steam overlay stays bound to the real game (title, icons, achievements)
  during spoofed sessions. The Spacewar language sync finds the
  appmanifests in any Steam library and replaces the language value itself
  instead of corrupting the ACF around it.
- A failed pre-entry payload injection no longer blocks the PipeWatch
  fallback, the IPC bus can arm on a retry after a partial first pass, and
  donor achievement replies drop their CRC with the progress and are
  validated before being stored, so a held reply cannot be delivered
  twice. Remote DLL injection no longer frees the path buffer while the
  target may still be reading it after a timeout, and a child process that
  cannot be resumed after injection is terminated and reported instead of
  being left frozen.
- The opt-in Steam Store **Add** button bridge attaches only to Store page
  targets, remounts on navigation, and syncs its state on Lua removal.

### Achievements

- Achievement schemas are prefetched for every managed app in the library,
  not only the installed ones, on one paced queue with a single retry pass
  — so the overlay and unlocks work on first launch even after a full
  cache wipe. Adding a Lua mid-session also queues its schema prefetch,
  without a Steam restart.
- On a clean Steam install or after wiping `appcache\stats`, transcribed
  achievement schemas create the missing stats and backup folders instead
  of failing to write. The backup's never-regress guard counts only real
  achievement buckets, so a numeric counter stat can no longer block the
  backup from updating.
- AetherDLL triggers the headless cloud backup when a managed game exits,
  if auto-sync on exit is enabled.

### Diagnostics and hardening

- Hook runtime telemetry: `status.json` reports per-hook
  call/effective/anomaly counters and the loaded DLL's real build time
  (read from the module's PE header), and ABI canaries log a warning when a
  hooked function stops matching the expected signature.
- Hardening across the DLL: logger shutdown can no longer race concurrent
  emitters, a failed worker start is reported instead of thrown into
  Steam, packet rewrites are bounds-checked against their scratch buffers,
  and a depot-plan refill that cannot fit clears the plan instead of
  leaving truncated rows for Steam to read.

### Internal (no behaviour change)

- The cross-process file locks, corrupt-file quarantine and atomic writers
  shared by AetherDesk and AetherDLL (Hubcap quota, retired depot keys,
  manifests) now have one implementation per half instead of a copy per
  store, with per-process staging names.
- Dead code removed: the unused `DeskError` enum and `ManifestSource`
  trait, redundant `write_atomic` wrappers, write-only eticket counters,
  the old Backup placeholder UI, build-pin helpers left over from Auto
  versioning, and the unused `roxmltree` dependency — about 900 lines net
  in the first cleanup wave alone.
- Presence-session injection identity split from the spoofed real AppID;
  manual join unrolling replaced with `JoinSet`; test-only helpers gated.

### Build, quality, docs and tooling

- Frontend dependencies updated (cross-spawn, minimatch override past the
  patched release, serde_json, pin-project-lite) and vendor chunks split to
  keep bundles under 500 kB.
- Internal contracts documented: retired depot keys teardown, ManifestDeX
  MRC and LuaTools Workshop flow, Cloud Saves architecture and smart sync,
  Steam update advisory flow, achievement prefetch, save-path priority.
  Ludusavi and rclone added to credits and licences.
- New internal tool to prepare the approved-build URL manifest
  (`steam_update.json` policy) for Steam client update/downgrade.
- The Google Drive OAuth client for local builds is loaded from a
  gitignored `.env` file by the build script instead of being hardcoded.
- Clippy/lint cleanups in tests and on the phase-0 hardening fixes.

## AetherDLL V1.0.3

### Ownership and Family Share

- Fixed: removing the Lua used to unlock DLC could also remove a game the account
  owns from the library. The card now stays, and only the DLC spoof goes away.
- A licence counts only when Steam backs it with a valid package: the invalid
  sentinel no longer marks a game as owned.
- Genuine Steam ownership and real family shares survive a Lua reload or removal.
- Apps masked by package 0 are detected and unmasked instead of being reported as
  owned.
- Family-shared roots are pruned from both package-0 vectors, and the real lender
  package is read from the ownership ticket.
- Steam-confirmed shares survive a package-0 refresh, and pruning and the ownership
  probe run on Steam's main thread.

### Games and depots

- Depots that cannot run on this PC are filtered before the plan is built: another
  architecture, Steam Deck only, or another language.
- When Steam answers with no depot rows, or with only the redistributables, the plan
  is repaired from the Lua and the appmanifest. If nothing can be restored, Steam's
  stored plan is kept.
- Licence rebuilds that were not applied are retried before the UI recheck.
- Package-0 pruning and licence rebuilds now log what they decided.

### Online and the wire

- Only frames carrying an authenticated identity and a connection handle are
  accepted as client frames.
- The unified CNet send path is hooked, so UDP and WebSocket traffic is covered as
  well.

### Patterns and injection

- Hooking no longer stops when a function is missing from the downloaded pattern
  set: AetherDLL falls back to a built-in signature, and refuses an ambiguous match
  instead of hooking the wrong place.

## AetherDLL V1.0.2

### Steam compatibility

- Game installs are adapted to the way Steam now works.
- Game updates are adapted to the way Steam now works.
- Version changes are adapted to the way Steam now works.
- Game versions for another operating system are filtered out.

### Games, versions and depots

- Cards for games whose pinned build is not installed offer UPDATE, and a pin change
  rechecks the game without restarting Steam.
- The depot plan is rebuilt from Steam's appmanifest, and unpinned depots return to the
  public version once the pin is released.
- Aether no longer writes `buildid` into the appmanifest: the ACF editor is read-only
  and repairs `InstalledDepots` only, so Steam's files are not rewritten by hand.
- A truncated appmanifest, or one belonging to another app, is ignored instead of being
  repaired at random.
- Apps enter the library through the licence only, no longer through the
  subscribed-games list.
- Cards of removed games return on their own when the Lua is added again, without
  restarting Steam.

### Achievements

- Achievements are adapted to Steam's new standard and grouped by base game, DLCs and
  multiplayer.
- Achievement coverage now spans more games and is more resilient.
- Achievements are served entirely by Aether: locked ones are visible too, with a
  correct progress bar.
- The achievement schema is generated locally, so the overlay lists achievements for
  games where Steam does not provide one.
- When Steam wipes the statistics cache, Aether restores it from the backup so unlocks
  and dates are kept.
- Fixed achievements being invisible when the unlocked entries were too small.

### Ownership and Family Share

- The family share bypass, now patched by Steam, is removed: no logouts and no loss of
  access to owned games.
- Family-shared games are classified more accurately.

### Patterns and injection

- Published patterns can be updated with fixes without any action from the user.
- Cached patterns are loaded at startup, so Aether does not wait on the network to be
  operational.
- DLL hooking is simplified and the startup sequence standardised, reducing crashes and
  games that do not appear.
- Game injection changed to reduce breakage when Steam changes its patterns.
- Licence and package 0 operations run on Steam's main thread, avoiding internal
  corruption of the client.

### Diagnostics and warnings

- Added logs in previously dark parts of the code to make diagnostics easier.
- `status.json` reports counts of owned, spoofed and family-shared games and the state
  of the rechecks.
- AetherDLL warns when the Hubcap key has expired.
- AetherDLL warns when the client is on the Steam beta, which Aether does not support.

### Fixes

- Fixed several bugs that crashed the new Steam version after Valve's changes.

## AetherDLL V1.0.1

### Ownership, Family Share and library

- Improved AetherDLL's ability to distinguish between `.lua` games, genuinely owned
  games, and games accessed through Steam Family Sharing.
- `.lua` games no longer display "From your Steam Family library" on accounts that are
  part of a Steam Family.
- Fixed a bug that prevented certain users from adding or installing `.lua` games.
- Invalid `.manifest` entries inside `.acf` files that caused games to get stuck in a
  fake update loop are now automatically repaired when Steam is launched by AetherDLL.

### Achievements and donor pool

- Fixed a bug that prevented achievement donors from rotating beyond the first entry;
  achievement coverage is now much more extensive.
- Added a new donor along with an active probe classification mechanism, discovering
  donors with the required achievements earlier in the session and using fewer resources.

## AetherDLL V1.0.0

### Ownership and presence

- Steam's ownership is now checked against a manifest owner Aether knows about. New
  `AppManifestOwner` strips `AppState.LastOwner` from spoofed apps at boot, after
  login and after any manifest rewrite, and `CheckAppOwnership` clears
  `borrowed`/`familyShared` when the answer belongs to a spoofed app.
- The strip is an opt-in policy driven by `[library] owner_banner*` settings, with a
  new `OwnerRecordPolicy.h` and an `aethercore\owner_state.txt` record of Aether's
  own writes, so only the apps Aether touched get corrected.
- `PlanOwnerAction` now drops `LastOwner` on any app Aether spoofs — including one
  Steam stamped itself, which can only render a bogus "From the library of" banner.
- New `SteamUIStylePatch` rewrites `steamui\css\sp.css` in place, size-preserving,
  to hide the orange legacy-sharing notice.
- Presence identity (the real app behind the 480 mask, showonline, UCO2 spoof) moved
  from three `AetherCoreState` atomics into `hooks/aetheronline/PresenceSession`,
  with a single publish plus snapshot and an `EndSession` when the running-game count
  reaches zero.
- Library enumeration was extracted into `utils/SteamLibraryPaths.h`.

### Injection and payload integrity

- A payload whose file version differs from the core is refused, `VM_READ` is
  dropped from the mapping rights, and the payload SHA-256 is logged on every
  inject, so "injected" means the remote DLL is actually loaded.
- Child injection from `CreateProcessHooks` now requires the same payload version
  match as `MaybeInject`; `PayloadVersionMatches` moved out of `OnlinePayload` into
  `PayloadAttest` so both paths share it.
- `RemoteLoadDll` requires a non-zero remote thread exit code, not just a thread
  that ended.
- `OwnershipHooks` sends Steam a private copy for the masked second dispatch
  (`callbackcopy::ForMaskedGame`) instead of rewriting the caller's buffer in place,
  which Steam could deliver deferred after the real-id payload. `EnsureBufferSize`
  returns bool and verifies the grown range with `utils/memory::IsWritableRange`
  before trusting `put`.
- The payload worker waits on an explicit stop event instead of sleeping, so a detach
  is noticed within 500 ms and no thread sits dormant.

### Steam memory and the wire

- Wire god-files split: `ServiceJobTracker` reads name and id with one
  `ParseFromArray` per frame, `WireDiag` owns eresult names and tracing, and
  `FrameOrigin` captures the connection. Same dispatch and diagnostics, half the
  parsing.
- Packet fields are read with `memcpy` instead of unaligned casts, including the
  DirWatch notify records, which also gained bounds and alignment checks.
- The packet pool has a budget: frames above 256 KiB plus header degrade to
  passthrough with one log line instead of growing for the whole session.
- The packet write barrier is lazy — it runs only when a handler produced a new body
  (`newBodyLen != kNoChange`) — and `PersonaInject` checks for a staged persona
  before paying for it, keeping the packet queued when the barrier refuses.
- The IPC dispatch table is published by an atomic `shared_ptr` swap, so Steam
  threads read lock-free; the snapshot is kept alive while a handler runs, so a late
  re-registration cannot free the map mid-call. The returning pointer in the IPC bus
  is gone.
- PacketRouter evicts the oldest job name instead of growing, and only records
  non-OK eresults. The eticket cache is capped at 1024 entries.
- The dead `GetManifestRequestCode` bridge is deleted (`ManifestBridge`, the
  `ManifestFetch` submit/resolve paths, provider URLs, `bridge_wait_ms`, job hash);
  `[manifest_fetch]` keys left in `aethercore.toml` are logged once and ignored.
- Statistics and VDF handling share one codec: `utils/KeyValues` for binary KV1,
  `VdfText` for text VDF, `ManifestIdentity`, and the IPC-spec parsers were extracted
  and unit-tested, and `SteamStatsCache` was rebuilt on the shared walker.
- `SyncLanguageToSpacewar` no longer uses a regex: it goes through the VDF codec,
  refuses values containing quotes or backslashes, and writes `appmanifest_480.acf`
  atomically.

### Backup, restore and quota

- Backup and restore staging paths are unique per process, and size mismatches report
  the source and destination errors separately — the false backup failures and the
  Desk/DLL collisions on temp files are gone.
- Restore verifies the copied size and counts truncated files as logged errors
  instead of presenting them as success.
- The Lua pin scan is robust: the regex is compiled once and `regex_error` is caught,
  so one bad file is skipped instead of failing the whole backup.
- The daily quota file fails closed: an unreadable file refuses generation with a WARN
  and keeps a `.corrupt-<ts>` copy for diagnosis, instead of silently resetting the
  budget. A missing file still starts at zero.
- The manifest backup index is inverted: one walk per session plus an upsert on every
  write, so lookups are O(1) with no scan per miss and negative memos are invalidated
  immediately.
- The achievement backup worker moved onto the worker registry, every job, checkpoint
  and final copy is exception-isolated and counted, and two `strtoul` end-pointer
  reads off temporary `substr()` strings are fixed.
- A custom pattern mirror no longer blocks anything, but logs one WARN and reports
  itself in the status when configured.

### Threading and shutdown

- `TtlCache::Get` no longer returns through the iterator after unlocking — a
  use-after-invalidate race.
- Worker bodies run inside try/catch with `done` always set, and `StartWorker` takes an
  optional completion future and re-checks shutdown before registering, so a failed
  thread creation leaves no phantom entry.
- The four ad-hoc module threads (license retry, cdkey summary, unlock summary,
  eticket mint) became named workers joined by `workers::Shutdown`.
- Finished workers are collected and joined outside the registry mutex, so
  registration no longer serialises behind a teardown.
- The logger has one write path (`Emit`/`FormatBody`) running through a dedicated
  worker queue with a per-line flush, and the VEH/UEF/terminate handlers drain the
  queue first, so the last lines before a crash survive.
- `PatternEngine` split into `PatternCache` (index I/O) and `PatternResolver`.
- Boot: `InitThreadLogic` extracted into `core/BootSteps` with one function per stage,
  `ManifestFetch` split into `ManifestIndex` and `DepotCachePublisher`, and the hook
  orchestration moved to `core/HookBootstrap`.
- Retry waits are event-driven at the same cadence: the steamui retry wakes on
  `LdrRegisterDllNotification`, the late pattern retry on `FindFirstChangeNotificationW`,
  and the package tick was widened — same budgets, far fewer wakeups.

### Paths, encoding and environment

- A truncated module path is fail-fast: init stops with a clear ERROR before creating
  directories at a wrong prefix, instead of poisoning the session.
- UTF-8 inside, `*W` at the boundary: a shared `utils/WinFile.h` helper (fail-closed),
  a strict `Narrow()`, two-phase registry access and native-path fstreams, so Steam
  paths with non-ASCII characters work.
- The environment block is no longer read for Steam's own processes, is zeroed after
  parsing, and only numeric AppIds leave `ReadSteamEnvApi` into snapshots and logs.
- Tunables moved into `Constants.h` (log, http, inject, watch, eos, staging, quota).

### Security and hardening

- Lua HTTP is HTTPS-only: `RuntimeHttp` Get/Post reject anything else with a 403 mimic
  and a warning, without touching the network. Internal pattern mirrors are
  unaffected.
- Secrets hygiene: ciphertext buffers and DPAPI blobs are zeroed on every path.
- The ABI guard policy (`ApplyTable`, `CountRejection`, counters, `VerdictText`,
  `ReasonText`, the `Global()` resolver) moved inline into headers so tests exercise
  the real logic instead of a stub.
- Closed gaps on callback buffers, reply buffers and child-process injection.
- Guard rails for crash, overflow and stale-process cases across the hook surface,
  plus explicit casts where the compiler was previously trusted to pick.

### Build, quality, tests and docs

- Warning-clean build enforced: `/W4 /permissive-` `/WX` and clang-tidy apply to every
  target, orphan headers fail the build, ctest runs in ALL, and protobuf moved to its
  own `/w` target.
- `AETHER_CLANG_TIDY=REQUIRED` in the `x64-Release` preset: a missing clang-tidy now
  fails configure instead of warning and skipping.
- `clang-format` added with a repo-wide normalisation, and the format gate covers
  `.hpp`, `.inl`, `.c` and `.cc` as well.
- `build_dll.cmd` is the single DLL entry point (format gate, preset build, ctest,
  portable ZIP) and keeps its window open for double-click runs.
- Build is green again: `(void)` on ignored results, references instead of copies,
  checked `localtime_s`/`localtime_r`, overflow-checked digit parsing in `EnvReader`,
  explicit int casts for WinHttp timeouts, and clang-tidy now finds VS2025's LLVM
  path and forwards `/EHsc`.
- Tests split into `core_unit_tests` and a new `wire_contract_tests` binary, with
  `CHECK_EQ` added, plus new unit tests for `callbackcopy`, `memory` and
  `payloadattest`.
- Removed dead weight: the orphan `AetherInjector` (dwmapi proxy) target and
  `common/verify-version.ps1`, a duplicate of `Tools/verify_version.ps1` that nothing
  referenced.
- Samples added under `config/pattern.example/` (steamclient signatures with RVAs,
  steamclientipc method hashes for a Steam beta); nothing reads them at build or
  runtime.
- Docs: `compilazione-veloce.md` became `quick-build.md` with an English build guide,
  the presence design moved into `ARCHITECTURE.md`, dangling references to documents
  that do not exist were dropped, and comments across `AetherCore`, `AetherPayload`,
  tests and `steam_messages.proto` got a full audit (history and "round N" notes
  removed, invariants kept).

### Internal (no behaviour change)

- Presence state, hook bootstrap, pattern engine, boot steps, manifest fetch, packet
  routing and the logger were each split into named units with tests; the ABI guard
  logic moved into headers.
- `GamesPlayed` wire code split into `GamesPlayedFormat`, `GamesPlayedRewriter` and
  `DonorPool`; `OnPersonaStateRecv` split into helpers with its missing diag mutex
  added; `StatusWriter` emits through the new `utils/JsonWriter`.
- `utils/Paths.h` deduplicated `LowerAscii`/`BaseName`/`HasExtension`; `SchemaBuckets`
  moved to a header.
