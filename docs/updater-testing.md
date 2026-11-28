# Testing the AetherDesk self-updater

**What it is:** how to exercise the portable AetherDesk self-updater — the file
swap on its own, and a full update through a test-channel release — without
shipping a real release.

**Read it when:** you change the updater, the release discovery or the
`--apply-update` helper, or you want to verify the update path before publishing
a build.

**Not here:** the build gates and how to run them (see
[`docs/quality-gates.md`](quality-gates.md)) or the on-disk layout both halves
share (see [`docs/shared_contracts.md`](shared_contracts.md)).

## How the updater works

AetherDesk ships as a portable ZIP: no installer, no registry, no Start Menu
entry. The updater in `AetherDesk/src-tauri/src/updater/desk.rs` therefore
downloads a portable ZIP from a GitHub release, extracts it and swaps the files
in place; `AetherDesk/src-tauri/src/updater/github.rs` decides which release is
offered.

Two streams exist, and they are independent:

| Stream | Tags | Offered when |
|---|---|---|
| Stable | `desk-*`, `desk-v*` | the tag version is newer than the installed version |
| Test | `tdesk-*`, `tdesk-v*` | "Enable test updates" is on **and** the tag version is newer than the installed version |

- Drafts are never considered, on either stream. The release API accepts
  prereleases on the test stream and rejects them on the stable one: a
  `tdesk-*` release may be a prerelease, a `desk-*` release must not be.
- The version gate is the same on both streams (`latest_is_newer_than`): the
  numeric parts of the tag version are compared with the installed version, and
  only a strictly greater version is an update. An equal or older tag is
  reported as up to date.
- With test updates on, an existing `tdesk-*` release is the answer even when it
  is not newer: the check then reports up to date and does not fall back to
  stable. It falls back only when the test channel is empty or its lookup fails.
- The asset must be named `AetherDesk-<version>.zip`, where `<version>` is the
  tag without the component prefix and without the optional `v` (`tdesk-v1.4.4`
  → `AetherDesk-1.4.4.zip`). The lookup prefers a `.zip` whose name contains
  `aetherdesk` or `desk`, and otherwise takes any `.zip` asset of the release.

The swap cannot run in the process it replaces, because Windows locks a running
`.exe`:

1. `install_aether_desk_update` downloads the ZIP and extracts it into staging;
2. `schedule_restart` copies the running `AetherDesk.exe` into a per-run
   directory and launches the copy with `--apply-update <staging> <install_root>`;
3. the app exits, and the copy waits for the original exe to unlock, renames it
   to `AetherDesk.exe.old`, merges the staging tree into the install folder
   while skipping `AetherData`, deletes staging, removes `.old` and relaunches
   `AetherDesk.exe`.

The AETHER panel follows the update on one progress bar, pushed by
`commands/aether_desk.rs` on `desk-update://progress` (payload in
`AetherDesk/src/constants/updates.ts`). The bar covers the whole operation, so
it keeps moving after the download: the download is the only measurable phase
and owns the 3-75 band, `looking-up` holds the bar at 3 %, and every later
phase is an anchor past the band. A server that sends no `Content-Length`
leaves the download unmeasurable, so the bar holds at 3 % until extraction
takes over.

| Phase | Bar | What the panel shows | Emitted when |
|---|---|---|---|
| `looking-up` | 3 % | `Looking for a newer AetherDesk build (3s)` | before the release lookup |
| `downloading` | 3-75 % by bytes (3 % without a size) | `Downloading AetherDesk (12s)` | every 200 KB, the last chunk when the server sent a size, and once before the first byte |
| `extracting` | 78 % | `Unpacking the update (18s)` | before the archive is unpacked |
| `staging` | 92 % | `Preparing the restart (19s)` | before the helper copy is staged and spawned |
| `restarting` | 98 % | `Restarting AetherDesk to apply the update...` | immediately before the app exits |

The seconds are counted in the UI, so a download that stops moving shows the
clock climbing instead of a bar frozen mid-way. The size in bytes is what feeds
the percentage; it belongs to the bar, not to the text.

At startup both channels are checked at once (`AetherDesk/src/app/useAppBootstrap.ts`)
and the two lookups share one release list: `updater/github.rs` serialises the
fetch and reuses a list younger than ten seconds, including one revalidated with
`304 Not Modified`. Saving "Enable test updates", or resetting the settings,
runs the same check again when the saved channel differs from the previous one,
so the dots follow the channel that was just written.

The two commands that download — `install_aether_desk_update` and
`restore_stable_desk` — share a single in-flight slot (`claim_update_slot` in
`updater/desk.rs`), because both write the same workdir. A second invocation
while one runs answers `AetherDesk update is already running` instead of
truncating the other's ZIP and staging tree. The slot is a guard value released
on drop, so a cancelled command or a panic cannot leave updates refused until
the app restarts.

`run_apply_update` (`AetherDesk/src-tauri/src/updater/desk.rs`) refuses an
install root that is not absolute, that contains a link or reparse point, that is
exactly one of the protected user folders (home, Desktop, Downloads, Documents,
AppData roaming/local, config), or whose `AetherDesk.exe` is not byte-identical
(SHA-256) to the running helper. The hash rule is why a manual test must run a
copy of the *installed* exe, not the exe you just built.

When the swap fails after that validation, the helper puts the previous
`AetherDesk.exe` back and relaunches *that* build, so the user sees the old
version running instead of an app that closed and never returned. The reason
lands in the install root's log (see below).

Only the exe is rolled back. Files a failed merge already copied stay in place,
so a partial merge can leave a newer tree behind the previous exe; reinstalling
from the ZIP is the recovery. Rolling the whole tree back needs a backup of the
install root, which this updater does not keep.

Artifacts live under `<install_root>/AetherData/temp/desk_update`: the staged
ZIP, the `staging/` folder, and one `run-<pid>-<n>/` directory per attempt
holding the helper copy. The next startup deletes the ZIP and `staging/`; a run
directory stays while its helper is still running and is deleted on a later
startup once it is an hour old (`cleanup_stale_artifacts`).

There are two independent ways to test it: the swap half alone against a
throwaway install, with no GitHub and no release; and the whole flow on the test
channel, from a built ZIP to a published prerelease.

## Test the swap locally (no GitHub)

This exercises everything after extraction: root validation, the wait for the
old exe, the rename, the merge, the cleanup and the relaunch. It needs a
portable build from `build_desk.cmd` and the release exe that build left in the
Cargo target folder; the variables below point at both.

```powershell
# Run from the repository root.
$repo  = (Get-Location).Path
$src   = Join-Path $repo 'AetherDesk\build\portable\AetherDesk'
$built = Join-Path $repo 'AetherDesk\src-tauri\target\release\AetherDesk.exe'
$test  = Join-Path $env:USERPROFILE 'Desktop\updater-test'

# 1. A throwaway install: the portable folder plus user data.
Remove-Item -Recurse -Force "$test\install" -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force "$test\install" | Out-Null
Copy-Item -Recurse -Force "$src\*" "$test\install"
New-Item -ItemType Directory -Force "$test\install\AetherData" | Out-Null
Set-Content "$test\install\AetherData\keep.txt" "user data must survive the swap"

# 2. Staging: the freshly built exe plus a file only the merge can bring in.
Remove-Item -Recurse -Force "$test\staging" -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force "$test\staging" | Out-Null
Copy-Item -Force $built "$test\staging\AetherDesk.exe"
Set-Content "$test\staging\swap-marker.txt" "staged by the updater test"

# 3. Run the swap from a copy of the installed exe.
Copy-Item -Force "$test\install\AetherDesk.exe" "$env:TEMP\aether_upd.exe"
& "$env:TEMP\aether_upd.exe" --apply-update "$test\staging" "$test\install"
"exit code: $LASTEXITCODE"
```

Both the app and its copy carry the `requireAdministrator` manifest, so
PowerShell asks for elevation before the swap runs, exactly as the real update
does.

Check the result:

```powershell
Test-Path "$test\staging"                                                    # False: staging removed
Test-Path "$test\install\swap-marker.txt"                                    # True: the merge ran
Get-Content "$test\install\AetherData\keep.txt"                              # user data untouched
Test-Path "$test\install\AetherDesk.exe.old"                                 # False
(Get-FileHash "$test\install\AetherDesk.exe").Hash -eq (Get-FileHash $built).Hash   # True: exe replaced
Get-Process AetherDesk | Select-Object Id, Path                              # the relaunched app
```

The relaunched window belongs to the throwaway install. Close it before running
the test again: while it holds the install exe, the next helper waits 60 seconds
for the lock, then logs `Giving up on <path>: still locked after 60s` and
relaunches the previous build instead of leaving the folder half-swapped.

A refusal is equally cheap to check — point the helper at a protected folder and
read its exit code:

```powershell
& "$env:TEMP\aether_upd.exe" --apply-update "$test\staging" "$env:USERPROFILE\Desktop"
"exit code: $LASTEXITCODE"   # 1
```

The helper writes `Update failed: <reason>` to
`<install_root>/AetherData/logs/desk.log` (the validator is shared with the
portable uninstaller, hence the word "uninstall" in the protected-root message).
Nothing is printed to a console: the real update runs with no console attached,
so the log is the only place its lines can survive. The suffix names what
happened next: `relaunched <path>`, `could not relaunch <path>: <error>`, or —
when the root stopped validating — `relaunching whatever is installed`, followed
by one of the first two.

The helper appends without rotating, but the app it relaunches rotates
`desk.log` to `desk.log.last` on startup. A failed swap is therefore read from
`<install_root>/AetherData/logs/desk.log.last` afterwards, not from the fresh
`desk.log`.

What this covers: the apply half end to end, including the `AetherData` skip and
the relaunch. What it does not cover: GitHub release discovery, the version gate,
the ZIP download, extraction (which locates the app root inside the archive),
`schedule_restart` and the helper staging it performs.

## Test the whole flow on the test channel

1. Run `Tools\bump_version.cmd`, choose `1` (AetherDesk) and enter the new
   version. The script updates the five files that carry it: `package.json`,
   `package-lock.json`, `tauri.conf.json`, `Cargo.toml` and `Cargo.lock`.
   Option `2` does the same for AetherDLL (`CMakeLists.txt`).

   The installed version the updater compares against is the one Tauri reads
   from `AetherDesk/src-tauri/tauri.conf.json`; the script keeps the other
   copies in sync.

   The script can also cut the release. It asks `Commit and push the release?`
   and then whether the tag belongs to the test channel;
   `Tools/bump_version.ps1` takes `-Push`, `-Test` and `-Yes` for the same
   choices without a prompt, and `-Commit` to stop after the commit. It refuses
   to continue when the tree is dirty, the branch is not `main`, `main` differs
   from `origin/main`, the version does not increase or the tag already exists.
   The commit is a single line (`desk: from 1.5.2 to 1.6.0`) and the tag is
   `desk-<version>` or `dll-<version>`, prefixed with `t` on the test channel.

2. Build from the repository root with `build_desk.cmd`. It writes the portable
   folder and the ZIP beside it, named after `tauri.conf.json`:
   `AetherDesk/build/portable/AetherDesk-<version>.zip`.

3. Publish the test release. A `tdesk-<version>` tag pushed by the script
   already started the workflow: approve the `release-desk` environment and the
   draft becomes the test release, with the ZIP the workflow built. When you
   build locally instead, create the release yourself; the tag carries the test
   prefix and the asset keeps the name the build gave it:

   ```powershell
   $v   = "1.4.4"
   $zip = Join-Path (Get-Location).Path "AetherDesk\build\portable\AetherDesk-$v.zip"
   gh release create "tdesk-$v" $zip `
     --prerelease --title "AetherDesk test $v" --notes "Updater test build"
   ```

4. Turn on Settings → Aether → "Enable test updates" (the `enable_test_updates`
   field in `AetherDesk/src-tauri/src/core/settings_model.rs`).

5. Run the check. It runs at startup, so open the app (or restart it) and look
   at the Aether view: the AetherDesk "Update" button carries the test dot.
   Clicking it downloads the ZIP, exits the app, lets the helper swap the files
   and relaunches the new build. Verify the version label and that `AetherData`
   kept its contents.

6. Delete the release when you are done:

   ```powershell
   gh release delete "tdesk-$v" --yes
   ```

The version gate applies here exactly as it does for stable: a tag that is not
newer than the installed build is reported as up to date (`... is not newer than
installed version ...` in the log) and nothing is offered. Rebuilding the same
version produces a ZIP the updater ignores, so the bump in step 1 is what makes
the release an update. Stable users never see these releases: the stable lookup
filters by the `desk-` prefix, and the `tdesk-` probe only runs with test updates
enabled.

## Slow links, stalls and answers that are not a ZIP

The updater downloads the whole portable ZIP (about 18 MB, more with the tools),
so duration is not a failure: a healthy 200 KB/s link takes about 90 seconds and
must succeed. What is bounded is *silence*, in `updater/http.rs`:

| Budget | Value | Bounds |
|---|---|---|
| connect timeout | 10 s | DNS, TCP and TLS before the first byte of the response |
| idle (read) timeout | 30 s | the longest gap tolerated between two body chunks |

There is deliberately no total-request timeout. A stalled connection therefore
fails within about 30 seconds of going quiet with
`Failed to read downloaded bytes: ... timed out`, well before the user starts
wondering whether the app froze; the panel keeps counting seconds until then.

A `200 OK` whose `Content-Type` is `text/html` — a captive portal, a proxy login
page, a rate-limit page — is refused before extraction, with
`Download server returned a web page, not an update ZIP (text/html). ...` and no
file left at the ZIP path. Without that check the page would reach the unzip step
and the failure would name the archive format instead of the cause.

The full body is written to `aetherdesk_update.tmp` and renamed into place only
after `sync_all`: a disk-full or access-denied error mid-download leaves nothing
at the final path, so a retry starts from a clean file. A leftover `.tmp` from a
hard crash is deleted on the next startup.

To reproduce a slow link by hand, publish a `tdesk-*` release in which the ZIP is
replaced by a large filler file of the same name: the download reports the
`Content-Length` of the filler, the bar fills the 3-75 band, and extraction
fails afterwards with a message naming the ZIP. Throttle the connection (or copy
a multi-gigabyte file) to watch the bar move with the bytes instead of sitting
still.

## Troubleshooting

Logs are in the app's Log view, or in `AetherData/logs/desk.log` under the
install folder. The `--apply-update` helper appends to that same file: it runs
from a copy in `%TEMP%`, so it is told the install root explicitly and must not
rotate the log the running instance just wrote.

| What you see | Cause |
|---|---|
| `Update failed: ... Refusing protected uninstall root ...` | The install root is exactly home, Desktop, Downloads, Documents, AppData roaming/local, or config. Point it at a folder of its own. |
| `Update failed: ... AetherDesk.exe does not match this helper in ...` | The helper is not a copy of the exe in the install folder: the freshly built exe was run directly, or the install was rebuilt after the copy. |
| `Update failed: ... requires an absolute install path`, `Refusing linked/reparse path` | A relative path, or a junction/symlink anywhere in the path chain. |
| `Failed to read downloaded bytes: ... timed out` | The connection went silent for longer than the 30 s idle budget. Check the network; the app is still running and the update can be retried. |
| `Download server returned a web page, not an update ZIP (text/html)` | A captive portal, proxy page or rate-limit page answered instead of the asset. Sign in to the network or retry later. |
| `Update failed: ...; relaunched <path>` | The swap failed; the previous exe was put back and started. Read `desk.log.last` — the relaunched app rotated it away. The same line carries the failing path. |
| `Update failed: ...; could not relaunch <path>: ...` | The swap failed and the relaunch did not start: the path is gone, or launching it was refused. Install the build again from the ZIP. |
| `Still waiting for <path> to unlock after ...` every 5 s, then `Giving up on ... after 60s` | Something still holds the exe: a second instance, a scanner, or the throwaway app from the local test. Close it and retry. |
| `AetherDesk test release tdesk-x is not newer than installed version y` | The version was not bumped, or was bumped only in `package.json`/`Cargo.toml` while `tauri.conf.json` stayed behind. |
| `Could not find a portable .zip asset in AetherDesk release tdesk-x` | The release has no `.zip`, or the asset was renamed while uploading. |
| `No tdesk-* release published`, or the check answers with the stable channel | The release is a draft, or the tag lacks the `tdesk-` prefix. A `desk-*` release marked prerelease is invisible on the stable stream as well. |
| A test build reaches stable users, or stays invisible with test updates on | The tag uses the prefix of the other stream. `tdesk-*` is probed only with test updates enabled; `desk-*` is the stable channel. Publish under the prefix of the stream you mean to test. |
| `tdesk-* channel known empty (checked recently)` | The app remembers an empty test channel for fifteen minutes. Restart it to probe again. |
| `Release lookup ... served from cache (origin=..., age_ms=...)` | Lookups are reused for a minute and an empty channel for half an hour. Wait, or restart the app. |
| `AetherDesk update check failed: GitHub API failed ... and public fallback failed ...` | No outbound HTTPS or DNS. Rule connectivity out first: the hubcap provider logs `API key validation network failure` when its key check cannot reach the server and `Manifest ZIP body read failed` when a download body ends early — the same class of failure that stops a release lookup or a ZIP download. |
| `AetherDesk.exe.old` left in the install folder | The apply process stopped between renaming the exe and putting it back. The log names the failing path; launch `AetherDesk.exe` and update again. |

## Related

- [`docs/quality-gates.md`](quality-gates.md) — what every build check blocks.
- [`docs/shared_contracts.md`](shared_contracts.md) — the on-disk layout,
  including `AetherData`.
- [`docs/INDEX.md`](INDEX.md) — every document, with "read it when".
- [`AGENTS.md`](../AGENTS.md#build-test-lint) — build commands.
