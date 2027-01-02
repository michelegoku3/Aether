# AetherDesk architecture

**What it is:** the process model, the module map and the invariants of the
AetherDesk half (React UI + Rust backend).

**Read it when:** you add or move a backend module, an IPC command, a pipeline
that writes a game, or a UI view; or you need to know which module owns a
piece of state.

**Not here:** the rules both halves must honor
([`docs/shared_contracts.md`](../../docs/shared_contracts.md)), the build gates
([`docs/quality-gates.md`](../../docs/quality-gates.md)), the AetherCore
invariants
([`AetherDLL/docs/ARCHITECTURE.md`](../../AetherDLL/docs/ARCHITECTURE.md)).

## Process model

- Every mutation of disk, Steam or the network happens in the Rust backend.
  The React UI only invokes commands and renders what comes back: it never
  touches the filesystem, Steam or a provider.
- A module in `commands/` is a thin IPC adapter: resolve the Steam path,
  validate inputs, call a domain module, map the error to `String`. Business
  logic lives in the domain module, not in the command.
- Pipelines that write a game (install, version switch, local import, crack,
  online deploy) run under the per-game mutation guard described below.
- Blocking work never runs on the async runtime: filesystem, archive and ZIP
  work goes through `spawn_blocking`; network work goes through provider lanes
  and the Hubcap scheduler.

## Backend map (`AetherDesk/src-tauri/src/`)

| Module | Responsibility |
|---|---|
| `main.rs` | Bootstrap: plugins, window setup, and the `generate_handler!` list where every command is registered. |
| `commands/` | The `#[tauri::command]` IPC surface, one module per area. Glue only. |
| `core/` | Cross-cutting infrastructure: settings and their repository/journal, `AetherData` paths, `GameBackup`, per-game mutations, state IO, logger, migrations, library events, Steam process/monitor, secure storage (DPAPI). |
| `manifest/` | Lua pin model, parser, editor (`pins/`), local-first resolver, provider package extraction, manifest identity check, pin-refresh lane. |
| `steam/` | Steam installation: path resolution, ACF/library scan, compat install (`install_lua_and_manifest_files`), launch options, update guard, Steam client update advisory (`update_advisory.rs`), app names and store metadata. |
| `providers/` | Remote sources: Hubcap (auth, catalog, generation, packages), LuaTools (+ auth), Ryuu, DepotBox (remote job + polling), the shared HTTP client and the `ManifestSource` trait. |
| `application/` | Store use cases: latest and specific version download, package completion, installation, source ranking, concurrency. Must not depend on `commands`. |
| `store/` | Store catalog model: search cache, aliases, mapping, normalization, DRM flags. |
| `versioning/` | Version switching: snapshots, saved builds, apply, Lua validation, remote sources (`steamdb`, `depotbox`). |
| `online/` | UCOnline2 engine: detect, config, deploy, revert, state, foreign-online inspection. Pure Rust, no Tauri. |
| `local/` | Local import pipeline: archives or folders routed into `stplug-in`, `depotcache` and the game folder. |
| `crack/` | Crack apply engine: archive extraction, destination mapping, backup, inventory, recovery. |
| `steamless/` | Steamless runner: tool location, execution, output validation. |
| `external_tools/` | On-demand catalog, SHA-256 downloader/extractor, manifest tracking, and strict version checks for `ExternalTools/` (Steamless, UCOnline2, Ludusavi, rclone). |
| `cloud/` | Cloud Saves orchestration: 3-tier save path resolver (`save_paths.rs`), Ludusavi CLI adapter with `customGames` and multi-PC redirect builder, isolated rclone transport and JSON progress parser, monotone playtime merge and lossless `localconfig.vdf` patcher, Aether artifact sync, pre-restore safety snapshots, conflict detection, inter-process lock, and headless `--cloud-sync-app` mode. |
| `updater/` | AetherDesk and AetherDLL updates from GitHub: version check, install, uninstall, restore. |
| `game_info/` | Per-game info and SteamDB links (cache, service, model). |
| `achievements/` | Binary KV1 schema/stats readers and three-target transactional achievement editor. |
| `util/` | Validation, dialogs, browser opener, game resolver. |
| `tests/` | Crate-level integration tests; the placement rule is in `tests/mod.rs`. |

## Frontend map (`AetherDesk/src/`)

| Folder | Responsibility |
|---|---|
| `app/` | App shell and runtime hooks (`useDllRuntime`, startup coordination). |
| `layout/` | Window chrome, sidebar, main content. |
| `views/` | One per top-level screen: Home, Library, Store, Log, Aether, Settings (with `views/settings/` and `views/store/` sections). |
| `modals/` | Dialogs opened from views, one file per flow (game actions, version editor, online, cleanup, updates). |
| `hooks/` | Shared state and data hooks (`useLibraryGames`, `useSettings`, polling). |
| `ui/` | Reusable presentational pieces: icons, cards, images. |
| `types/`, `constants/`, `util/` | IPC payload types, constants, helpers. |
| `test/` | Vitest setup and Tauri mocks. |

## Invariants

### Startup and view hydration

- The Tauri setup thread runs only work a command can depend on:
  `run_critical_startup_migrations` (the download-update policy, appearance
  seeding, Steam path adoption, the DLL bridge) plus logger, settings, the
  Steam monitor and the library watcher. Everything else goes through
  `run_deferred_startup_tasks` on `spawn_blocking` after the window is
  interactive: the Start Menu shortcut and the shell icon sync.
- Each deferred step is isolated (`run_isolated`): a failure is logged and the
  remaining steps still run. A deferred step must never make startup fail.
- After the deferred pass, `main.rs` warms the Store front cache once
  (`warm_store_front`, the Store's first trending page) so the first click on
  Store reads a fresh entry instead of waiting on the Steam store front.
- `main.rs` logs one `startup` line with the critical-path phase durations and
  the deferred total. Use it to measure a change instead of guessing.
- Store, Library, Log and Settings stay mounted (state, scroll, filters and
  unsaved edits must survive tab switches). Hidden views do no background
  work: Store gates trending, cover preload and Denuvo enrichment on `active`;
  Settings hydrates its form on first activation; Library gates only its
  eager cover preload.
- The library metadata warm-up runs once, after the first successful scan,
  and receives the App IDs that scan already resolved. It must not walk the
  library again.
- The DLL network update check belongs to `useUpdateCoordinator` only. The
  status panel reads the local `get_installed_dll_version`.

### Steam restart

`restart_steam` terminates the whole Steam family (`steam.exe` plus every
`steamwebhelper.exe`) and spawns the new client only after a fresh process
snapshot has held no member for two consecutive polls. One clean poll is not
enough: the dying client can spawn a helper right after it, and a client
started against that helper aborts on Steam's `stalled cross-thread pipe`
seconds later. The kill repeats until a snapshot is empty; a family that
survives the kill budget is reported instead of spawned onto. `close_steam`
uses the same wait before replacing files in the Steam folder.

### IPC

- Commands are declared in `commands/<area>.rs` and registered in
  `main.rs::generate_handler!`; a declared-but-unregistered command is dead.
- Argument keys are the Rust parameter names in lowerCamelCase; there is no
  snake_case fallback.
- The Steam path is resolved in the backend, never sent by the client.
- Payload shapes with more than one argument are `type` aliases in
  `src/types/`, not inline objects.
- `cargo test ipc_contract` enforces all of the above against the real sources.
  The full rule set is in
  [`docs/shared_contracts.md` §7 and §8](../../docs/shared_contracts.md#7-desk--frontend-ipc-contract-argument-keys).

### Settings and DLL configuration

- `SettingsManager::update` runs strict load → typed patch → normalization →
  commit under a mutex and the advisory `settings.lock`. The patch closure must
  be pure: no remote I/O, no recursive repository calls.
- IPC `save_settings` takes the form snapshot as `base` alongside `settings`
  and returns the effective snapshot. Fields unchanged versus `base` keep the
  current value; a same-field conflict returns `SETTINGS_CONFLICT` without
  sensitive values in the message.
- `settings.json` and `provider_credentials.dat` keep their formats.
  `settings.pending.json` is a journal (version, sanitized JSON, DPAPI
  ciphertext) published before both files and replayed idempotently before
  every repository read or mutation. `settings.last-good.json` holds an older
  pair in the same journal format, not in the plain settings format.
- A present journal is recovered; a lingering `.lock` file is not an abandoned
  journal, because lock ownership belongs to the OS.
- `load()` stays a read-only adapter with logged fallback; write commands and
  `get_settings` use strict loading. A parse or DPAPI error never authorizes
  saving the defaults.
- Every Desk editor of `aethercore.toml` goes through
  `core/config_document.rs`: lossless parser, section-aware keys, per-document
  lock, unique temp files. The legacy copy is updated only when present. The
  two TOML copies are not a multi-file transaction: a sync error is reported,
  never declared as success.
- Rust 1.89 is the minimum for `std::fs::File` advisory locks; no additional
  locking crate is introduced.

### Cloud Saves

- **Two engines, one remote.** `ludusavi.exe` (in `ExternalTools/Ludusavi/`)
  discovers, backs up and restores game saves using an isolated config tree
  (`AetherData/cloud/ludusavi/config.yaml`, passed via `--config`). AetherDesk
  handles Aether-specific artifacts (`.lua`, `.manifest`, achievements and
  playtime) in `cloud/artifacts.rs` and `cloud/playtime.rs`. `rclone.exe` (in
  `ExternalTools/Rclone/`) is the sole transport layer, isolated via
  `--config AetherData/cloud/rclone/rclone.conf`. Google Drive remotes always
  pass `scope=drive.file` and resolve OAuth credentials in priority order:
  user-supplied override, compile-time `AETHER_GDRIVE_CLIENT_ID` /
  `AETHER_GDRIVE_CLIENT_SECRET`, and built-in Aether Desktop OAuth defaults,
  with `client_secret` scrubbed from all logs and errors.
- **3-tier save path discovery (`cloud/save_paths.rs`).** Each game resolves
  save locations in strict priority order: (1) explicit user-configured folders
  (`custom_save_paths` in `cloud_sync_state.json`), (2) Ludusavi / PCGamingWiki
  lookup (`ludusavi find --steam-id`), and (3) Steam Cloud UFS rules from
  `<Steam>/appcache/appinfo/` (v30) or `<Steam>/appcache/appinfo.vdf` (v29)
  (`steam/appinfo.rs` `ufs.savefiles` and `ufs.rootoverrides`) plus
  `<Steam>/userdata/<accountId>/<appId>/remote/`.
  Tiers 1 and 3 are emitted as `customGames` (`AetherApp_<app_id>`) in
  `ludusavi/config.yaml` so they share zip archiving, conflict hashing, and
  multi-PC redirect translation.
- **Lock hierarchy (never invert).** Runtime guards (`evaluate_sync_guards`,
  such as `STEAM_RUNNING`) are checked before acquiring locks so blocked
  operations fail immediately. Lock order is inter-process OS file lock
  (`AetherData/state/cloud_sync.lock`) → `CLOUD_CONFIG_LOCK` →
  `PLAYTIME_GLOBAL_LOCK` → `core::game_mutations::acquire`. No synchronous
  mutex is held across `.await`.
- **Local-First unified archives (`cloud/archive.rs`) and multi-PC conflict handling.** Each game's saves are packaged deterministically into `AetherData/backup/<app_id>/saves/latest.zip` alongside `meta.json` (`machineName`, `fileCount`, `totalBytes`, `saveSource`, `customSavePaths`) and rotating `.zip` pre-restore safety snapshots in `AetherData/backup/<app_id>/saves/safety/` (retention configured by `cloud_safety_retention`, default 5). When a cloud provider is connected, `rclone` mirrors single archives (`games/<app_id>/saves.zip`, `games/<app_id>/aether.zip`, `playtime/UserPlaytime_<account>.json`) and a single remote `index.json` using `--fast-list`, `--no-traverse`, and `--drive-chunk-size=32M` on Google Drive, skipping transfers when local and remote SHA-256 digests match. `cloud_fetch_remote_status` reads `index.json` in one call, and `cloud_smart_sync_game` / `cloud_sync_all` use 3-way decisions (`cloud/engine.rs::decide_smart_sync`) to fast-forward Backup or Restore without overwriting divergent saves. Restores synthesize Ludusavi path redirects (`cloud/redirects.rs`) and `customGames` entries for differing user profiles, Steam roots, or account IDs; divergent hashes pause with a conflict surfaced by `CloudConflictModal` (`KeepLocal` vs `UseRemote`).
- **Settings and UI.** `BackupView.tsx` is the single Backup & Cloud Saves control center with `Setup` and `Games` tabs: provider configuration (with Google Drive OAuth override, connection status, and `cloud_disconnect_provider`), sync scope selector (`cloud_include_saves`, `cloud_include_achievements`, `cloud_include_playtime`, `cloud_include_lua_manifests`), auto-backup toggle, safety snapshot retention selector, local backup folder tools (`cloud_import_backup_archive`, `cloud_export_backup_archive`, `cloud_open_backup_root`), and a priority-sorted managed games catalog (`cloud_list_backup_games`) with Steam capsule thumbnails, local archive sizes, cloud status badges, unified Refresh, single-button filter cycling, context-aware per-game Backup/Smart Sync, alphabetical overflow actions (`Force Backup`, `Force Restore`, `Open Folder`, `Safety Backups`, `Save Paths`), and Steam-close confirmation with a saves-only restore option (`SteamCloseConfirmModal`) via `useCloudSaves.ts`.

### Per-game mutations

- `core/game_mutations.rs` identifies the resource with the canonicalized Steam
  root plus AppID. Equivalent aliases converge; on Windows the key is
  case-insensitive. The map holds weak references so it cannot grow forever.
- Remote operations: `MutationPlan::prepare` before reading inputs or preparing
  the download, `commit_for` immediately before publication. No game lock is
  held during networking. The commit rechecks Desk generation, Lua/ACF/
  libraryfolders fingerprint and the current root; a concurrent change returns
  `GAME_STATE_CONFLICT` without publishing the Lua/ACF prepared on old state.
  Manifests already restored from the resolver are immutable and may stay
  cached.
- Synchronous operations: `try_acquire` returns `GAME_BUSY` instead of blocking
  the runtime. Async lanes may await the same game's mutex. Coordination is
  in-memory only: it creates no lock files and does not coordinate separate
  Desk processes.
- Lock order is game → depotcache/config-editor gate. Never re-acquire the same
  game from a helper: the post-install Store refresh starts after the main
  transaction releases, and the shared realignment receives the guard from its
  caller.
- When delegating to `spawn_blocking`, the worker receives the guard by value:
  cancelling the waiter must not free a lock while the worker is still writing.
  The external-tool and online-deploy wrappers follow the same rule.
- Local imports keep ownership during writes, policy update and the final
  backup. Bulk imports acquire the discovered AppIDs in order before touching
  files. Workshop manifest writers never rewrite the game's Lua/ACF and keep
  their own gate and cache identity contract.
- Steam, the DLL, manual editors and older Desk builds do not obey these locks.
  Fingerprint and pre-replacement rechecks detect observable changes but offer
  no atomic compare-and-swap against uncooperative external writers; blocking
  the Steam process is not an acceptable substitute.
- The coordinator is not a multi-file rollback journal and does not solve
  read-modify-write of global JSON cache or online state across AppIDs: those
  are distinct domains.

### Archive extraction

- `crack/archive.rs` owns `DEFAULT_ARCHIVE_PASSWORDS`, the ordered list of
  built-in passwords (`online-fix.me`, `cs.rin.ru`, `csrin.org`) tried for
  protected ZIP, 7Z and RAR crack archives.
- The Apply Crack pipeline and the Local import pipeline both call
  `stage_source` with that one list: an archive must open from either entry
  point. Adding a candidate edits the list, never the call sites.
- The first password that opens the archive wins; the log names only the
  candidate position, never the password value.

### Manifest and Lua writes

- Every consumer resolves manifests through `manifest/resolver.rs`; a private
  copy of the lookup order would drift from the completeness gate. The order,
  the identity rule and the "manifest first, Lua last" commit live in
  [`docs/shared_contracts.md` §2, §3 and §5](../../docs/shared_contracts.md#2-manifest-backuprestore-contract).
- Every Lua rewrite archives pre and post to `backup/<app_id>/lua/history/` and
  backs up the manifests it references.
- `InstalledDepots[depot].manifest` in the ACF is Steam's record of what the
  game actually has, so it is never written from a pin: Steam computes every
  download and update delta from that GID, and a pinned GID whose content was
  never installed leaves Steam asking the CM for a manifest that exists
  nowhere (`Access Denied`, reported as "No connection"). A version apply
  writes no ACF field: the pins in the Lua are the target (§9 Rule 0). The
  per-game repair restores an entry whose GID has no local `depotcache` file to
  a manifest that does exist — the same content size first, the newest one
  otherwise. The automatic pass belongs to AetherDLL at Steam startup
  ([`docs/shared_contracts.md` §9](../../docs/shared_contracts.md#9-acf-ownership-who-writes-which-field)):
  the monitor lanes never poll for it.
- Lua is parsed as text and never executed. Malformed pins are a user-fixable
  state, reported with their line, not a retryable error.
- The publish path rejects a whole Lua body the DLL's VM would refuse
  (`manifest/pins/syntax.rs`: known calls, one statement per line, balanced
  parentheses, closed strings) with `line N: ...`, so a malformed Hubcap file
  never reaches `stplug-in`. Pin-level validation stays the authority for an
  already-installed file.
- Workshop repair targets are direct children of `WorkshopItemsInstalled` with
  a positive decimal manifest, plus `WorkshopItemDetails`-only subscriptions
  with a positive `manifest` in the explicit repair. The background monitor
  processes only installed items. Nested `manifest_history` indices and `-1`
  legacy entries are not items; a details entry without a positive `manifest`
  is not a subscription target.
- Installed items use `latest_manifest` when it is newer than the installed
  manifest. The report marks it as an update rather than "already local", even
  when the old content directory exists.
- Repair and the background monitor only stage manifests. Starting the
  Workshop payload download stays a manual Steam action.
- A manual repair resolves Workshop titles through the public
  `GetPublishedFileDetails` endpoint in batches of up to 100 and falls back to
  `Mod #<id>` per item when the lookup fails. Titles are display-only and do
  not consume Hubcap quota.
- The report orders items by failure type, then game, then Workshop title,
  so a game's mods stay contiguous. Rows show the game, mod ID and manifest as
  `Game: … - Mod ID: #… - Manifest: …`; the summary uses the same ` - `
  separator and does not repeat the subscription count.
- The explicit repair processes subscriptions before installed updates. The
  monitor retries installed updates; subscriptions beyond the 5-per-run
  generation cap need another manual Repair.
- A Hubcap `404` is a data-availability answer, not proof that a mod is gone.
  The report calls it "not in Hubcap or unknown error", and the 24 h cache is
  keyed by `(item, manifest)` so a changed manifest retries immediately.
- Never delete or edit `appworkshop_*.acf` to unsubscribe. The file is per
  game, Steam rebuilds it, and only the Steam Workshop page unsubscribes. An
  empty Workshop content directory is not content.

### AetherDesk self-update

Four modules share the portable update, and each owns one thing:

- `updater/http.rs` owns the HTTP client and its budgets: a 10 s connect timeout
  and a 30 s idle (read) timeout, never a total-request timeout, because the
  payload is the whole portable ZIP and a healthy slow link must succeed.
- `updater/github.rs` owns release discovery and the version gate.
- `updater/desk.rs` owns staging, the in-flight guard, the swap and the
  relaunch; a failed swap puts the previous exe back and starts it.
- `commands/aether_desk.rs` owns the `desk-update://progress` event stream
  (phases and download ticks, at most one event per 200 KB).

The `--apply-update` helper runs from a copy in `%TEMP%`, so it is given the
install root explicitly and appends to `<install_root>/AetherData/logs/desk.log`
without rotating it: the swap's failures must land in the log the running
instance just wrote, not beside the temp copy.

### Diagnostics

The logger has one domain per concern: `settings` (prepared/applying/finalized/
conflict), `config` (operation/path/changed/error, never values), `mutations`
(begin/release with ID, operation, AppID/root, duration; busy/conflict).
**Release means the resource was freed, not that the operation succeeded**: the
outcome belongs to the caller's log line.

### Cache clearing

`Clear AetherDesk caches` has one owner: `core/cache_reset.rs`. It drops the
process-lifetime caches first (store metadata, typeahead, update lookups,
Hubcap key validation and usage snapshot), then deletes and recreates
`<AetherData>/cache`, and emits `cache://cleared` so the UI re-reads what is on
screen. A new process-lifetime cache must add its clear call there: deleting
the folder alone is not a cache clear. Failure memory such as the manifest
quarantine is not a cache and stays untouched.

`Repair Cache` in the Steam settings section invokes `repair_appinfo_cache`,
which refuses while Steam runs, renames `<steam>/appcache/appinfo` (v30) and/or
`<steam>/appcache/appinfo.vdf` (v29) to `appinfo.bak-<YYYYmmdd-HHmmss>` /
`appinfo.vdf.bak-<YYYYmmdd-HHmmss>` and reports the backup path. Steam rebuilds
the cache on the next start; the command never edits the files, because Steam
rewrites them on exit and while an update runs.

### Steam client update advisory

`steam/update_advisory.rs` compares the local Steam client (channel from `<steam>/package/beta`, build ID from `<steam>/package/steam_client_win64.manifest` with fallbacks to `steam_client_win32.manifest` and `aethercore/status.json`, plus `SteamUpdateGuard::is_blocked()`) against the unified manual approval gate published on `MigoReleases` (`pattern` branch: `state/steam_update.json`, fetched in a single `GET`).

- Local disk reads are always fresh; the remote `steam_update.json` policy (`latest_build`, `approved_build`, `min_dll` per channel) is cached in memory for 15 minutes (bypassed when `forceRefresh` is true).
- The evaluator is fail-closed: any missing local input, unknown beta branch, network failure, unsupported `schema_version`, or mismatch where `latest != approved_build` suppresses the safe-update signal.
- `check_steam_client_update` feeds `useUpdateCoordinator.ts`, which drives the pulsing green indicator on `Unlock Update` in `AetherView.tsx` (and the `Sidebar.tsx` Aether tab dot when no Desk/DLL update is pending) whenever `state === 'update-safe'` and updates are blocked.

### Modal titles

Every dialog in `AetherDesk/src/modals/` and view-scoped modal follows one of three header conventions:

- **Game-scoped modals**: `Action: <Game> (<AppId>)` with only the game name in bold white (`<strong style={{ color: '#ffffff' }}>`), e.g. `Download: Big Walk (1478500)`, `Apply Crack: Big Walk (1478500)`, `Add DLCs: Big Walk (1478500)`.
- **Feature / tool modals** (not bound to a single game): plain Title Case with no `—` subtitle and no partial bolding, e.g. `Manage Crack`, `Find Crack`, `Workshop Report`, `Local Import`, `Install Steamless`.
- **Confirmation / warning modals**: Sentence case, ending with `?` when asking for confirmation, e.g. `Close Steam?`, `Uninstall AetherDesk?`, `Reset settings?`, `Unsaved changes`, `Steam path not found`.

## Where to add…

| Change | Touch |
|---|---|
| An IPC command | `commands/<area>.rs` + register in `main.rs` + payload `type` in `src/types/` + `cargo test ipc_contract`. |
| A setting the DLL also reads | `core/settings_model.rs` + repository validation/default + the Settings UI + `docs/shared_contracts.md` + both readers. |
| A Desk-only setting | `core/settings_model.rs` + repository + Settings UI. |
| A store provider | `providers/<name>.rs` implementing `ManifestSource` + its dispatch from `application/store/` + tests. A provider whose build runs remotely (`acquire_server_job` in `application/store/concurrency.rs`) keeps the per-AppID lock for the whole job and releases the provider lane right after the start, so a minutes-long build cannot starve the others. |
| A manifest consumer | `manifest/resolver.rs` (never a private lookup) + the completeness gate. |
| A modal or view | `src/modals/` or `src/views/` + a section in `style.css` + a Vitest test next to it. |
| A field shown in the Library | `steam/` (source of truth) → `commands/library.rs` → `src/types/` and the hook. |
| A process-lifetime cache | the cache module's `clear_*` + `core/cache_reset.rs` + an inline test. |
| An on-demand external tool | `external_tools/catalog.rs` (pinned version + URL + SHA-256) + `external_tools/installer.rs` + `ExternalToolInstallModal` + `Licenses/CREDITS.md`. |

## Verification

| Target | Full gate | Quick loop |
|---|---|---|
| Frontend | `build_desk.cmd` or `cd AetherDesk && npm run verify` | `npm run typecheck`, `npx vitest run <file>` |
| Rust backend | `cd AetherDesk/src-tauri && cargo test` | `cargo clippy --all-targets` |

A change that touches a rule in `docs/shared_contracts.md` must update both
implementations, that page and the contract tests in the same commit.

## Related

- [`AGENTS.md`](../../AGENTS.md) — repository map and conventions.
- [`docs/shared_contracts.md`](../../docs/shared_contracts.md) — Desk ↔ DLL
  contract.
- [`docs/quality-gates.md`](../../docs/quality-gates.md) — what each gate
  blocks.
- [`docs/glossary.md`](../../docs/glossary.md) — shared vocabulary.
