//! Steam process lifecycle helpers shared by the `start_steam` /
//! `restart_steam` commands, the AetherDLL file operations and the runtime
//! monitor.
//!
//! Single owner of "how do we spawn/kill/wait for Steam" so callers stay thin
//! and behave identically (DRY / high cohesion):
//!   * `start_steam`  -> spawn only, never kills;
//!   * `restart_steam`-> ask Steam to exit cleanly (`steam.exe -shutdown`) so
//!     it tears down its client pipes, CEF helpers and `ActiveProcess` registry
//!     state itself; fall back to killing the whole family only if the graceful
//!     budget expires; WAIT until a fresh snapshot has held no member for two
//!     consecutive polls, then spawn. Waiting prevents both the double-spawn
//!     race and `CClientPipe` / `stalled cross-thread pipe` aborts on relaunch;
//!     a family that survives the kill budget is reported, never spawned onto;
//!   * AetherDLL install/uninstall/reset -> `close_steam` after the user
//!     accepted the close-Steam popup: close the running Steam games, terminate
//!     the whole Steam family and wait until the main process releases the
//!     Steam folder.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Minimal process refresh: PID + name only, avoiding disk/network/exe-path
/// queries that can stall on hung processes or waste CPU on the 1 s poller.
pub(crate) fn refresh_process_names(sys: &mut sysinfo::System) {
    sys.refresh_processes_specifics(sysinfo::ProcessRefreshKind::new());
}

/// Process refresh that also resolves executable paths (used only to match
/// running games under `<library>/steamapps/common`).
fn refresh_process_exes(sys: &mut sysinfo::System) {
    sys.refresh_processes_specifics(
        sysinfo::ProcessRefreshKind::new().with_exe(sysinfo::UpdateKind::OnlyIfNotSet),
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KillStage {
    OpenProcess,
    TerminateProcess,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KillOutcome {
    Terminated,
    AlreadyExited,
    AlreadyTerminating,
    AccessDenied,
    Failed(u32),
}

impl KillOutcome {
    fn as_tag(self) -> String {
        match self {
            Self::Terminated => "terminated".to_string(),
            Self::AlreadyExited => "already_exited".to_string(),
            Self::AlreadyTerminating => "already_terminating".to_string(),
            Self::AccessDenied => "access_denied".to_string(),
            Self::Failed(code) => format!("err_{code}"),
        }
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn classify_win32_kill_error(stage: KillStage, err: u32) -> KillOutcome {
    const ERROR_ACCESS_DENIED: u32 = 5;
    const ERROR_INVALID_PARAMETER: u32 = 87;

    match (stage, err) {
        (KillStage::OpenProcess, ERROR_INVALID_PARAMETER) => KillOutcome::AlreadyExited,
        (KillStage::OpenProcess, ERROR_ACCESS_DENIED) => KillOutcome::AccessDenied,
        (KillStage::TerminateProcess, ERROR_ACCESS_DENIED) => KillOutcome::AlreadyTerminating,
        (_, code) => KillOutcome::Failed(code),
    }
}

#[cfg(target_os = "windows")]
fn terminate_process(process: &sysinfo::Process) -> KillOutcome {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError};
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};

    let pid = process.pid().as_u32();
    // SAFETY: OpenProcess / TerminateProcess / CloseHandle are standard Win32
    // process APIs taking a POD PID and returning a handle checked for null
    // before use and always closed before returning.
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if handle.is_null() {
            return classify_win32_kill_error(KillStage::OpenProcess, GetLastError());
        }
        let ok = TerminateProcess(handle, 1);
        let err = if ok == 0 { GetLastError() } else { 0 };
        CloseHandle(handle);
        if ok != 0 {
            KillOutcome::Terminated
        } else {
            classify_win32_kill_error(KillStage::TerminateProcess, err)
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn terminate_process(process: &sysinfo::Process) -> KillOutcome {
    if process.kill() {
        KillOutcome::Terminated
    } else {
        KillOutcome::AlreadyExited
    }
}

const KILL_SETTLE: Duration = Duration::from_millis(600);
const GRACEFUL_SETTLE: Duration = Duration::from_millis(300);
const GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(6000);
const GONE_TIMEOUT: Duration = Duration::from_millis(8000);
/// Game processes are terminated directly (not asked to quit), so this only
/// covers the OS reaping them; a survivor is a real failure worth reporting.
const GAME_GONE_TIMEOUT: Duration = Duration::from_secs(3);
const GONE_POLL: Duration = Duration::from_millis(250);
/// Consecutive clean polls required before the Steam family counts as gone.
///
/// A single clean poll is not enough: the client can spawn a helper between the
/// kill and the poll, and a client started against that helper aborts on
/// `stalled cross-thread pipe` seconds later. Two polls a `GONE_POLL` apart
/// prove the family stayed empty across a real time window.
const GONE_CLEAN_POLLS: u32 = 2;
/// Budget for the kill loop: long enough to catch the helper a dying client
/// spawns after the first snapshot.
const KILL_TIMEOUT: Duration = Duration::from_millis(4000);

fn is_steam_process_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower == "steam.exe" || lower == "steam"
}

/// Steam web helpers. They also live in the Steam folder, so a full close
/// terminates them too. `steamservice.exe` (the Windows service) is deliberately
/// not included.
fn is_steam_helper_process_name(name: &str) -> bool {
    name.to_lowercase() == "steamwebhelper.exe"
}

fn is_steam_family_process_name(name: &str) -> bool {
    is_steam_process_name(name) || is_steam_helper_process_name(name)
}

/// True when a `System` snapshot contains a Steam main process.
pub fn snapshot_has_steam(sys: &sysinfo::System) -> bool {
    sys.processes()
        .values()
        .any(|p| is_steam_process_name(p.name()))
}

/// True when a `System` snapshot still holds any member of the Steam family: the
/// client plus its web helpers. The CEF children share the helper's image name,
/// so one name covers them all.
pub fn snapshot_has_steam_family(sys: &sysinfo::System) -> bool {
    names_have_steam_family(sys.processes().values().map(|p| p.name().to_string()))
}

/// Pure predicate behind [`snapshot_has_steam_family`]: the wait must keep
/// polling while *any* family member is alive, so this is what the tests pin.
fn names_have_steam_family(names: impl IntoIterator<Item = String>) -> bool {
    names
        .into_iter()
        .any(|name| is_steam_family_process_name(&name))
}

/// Pure decision behind [`wait_steam_family_gone`]: counts consecutive polls
/// that saw no family member and reports when the run is long enough to spawn.
#[derive(Debug, Default)]
struct GoneWatch {
    clean: u32,
}

impl GoneWatch {
    /// Records one snapshot. Returns true when the family is gone for good.
    fn observe(&mut self, family_present: bool) -> bool {
        if family_present {
            self.clean = 0;
            false
        } else {
            self.clean += 1;
            self.clean >= GONE_CLEAN_POLLS
        }
    }
}

/// Names and pids of the family members in a snapshot, for the timeout log.
fn family_names(sys: &sysinfo::System) -> Vec<String> {
    let mut names: Vec<String> = sys
        .processes()
        .values()
        .filter(|process| is_steam_family_process_name(process.name()))
        .map(|process| format!("{}({})", process.name(), process.pid().as_u32()))
        .collect();
    names.sort();
    names
}

/// Fresh process snapshot for destructive migrations and DLL changes.
pub fn is_steam_running_fresh() -> bool {
    let mut sys = sysinfo::System::new();
    refresh_process_names(&mut sys);
    snapshot_has_steam(&sys)
}

/// Fresh process snapshot checking the whole Steam family (client + helpers).
pub fn is_steam_family_running_fresh() -> bool {
    let mut sys = sysinfo::System::new();
    refresh_process_names(&mut sys);
    snapshot_has_steam_family(&sys)
}

/// What a destructive Steam-side operation must do about a running Steam.
#[derive(Debug, PartialEq, Eq)]
pub enum SteamGate {
    /// No consent and Steam is not running: nothing to close.
    Proceed,
    /// Steam is running and the user never consented to closing it.
    Refuse,
    /// The user consented to closing Steam and running games before writing.
    CloseSteam,
}

pub fn decide_steam_gate(steam_running: bool, allow_steam_kill: bool) -> SteamGate {
    if allow_steam_kill {
        SteamGate::CloseSteam
    } else if steam_running {
        SteamGate::Refuse
    } else {
        SteamGate::Proceed
    }
}

/// Ensures Steam is not running before writing to protected Steam-owned files.
/// Refuses with `refuse_message` unless `allow_steam_kill` is true.
pub fn ensure_steam_closed_with_message(
    steam_root: &Path,
    allow_steam_kill: bool,
    refuse_message: &str,
    operation_label: &str,
) -> Result<(), String> {
    match decide_steam_gate(is_steam_running_fresh(), allow_steam_kill) {
        SteamGate::Proceed => Ok(()),
        SteamGate::Refuse => Err(refuse_message.to_string()),
        SteamGate::CloseSteam => {
            let started = Instant::now();
            crate::desk_log_info!(
                "lifecycle",
                "Closing Steam and any running game before {operation_label} (elevated={})",
                crate::core::elevation::is_elevated()
            );
            close_steam(steam_root)?;
            crate::core::steam_monitor::mark(false);
            crate::desk_log_info!(
                "lifecycle",
                "Steam close step finished in {} ms; continuing with {operation_label}",
                started.elapsed().as_millis()
            );
            Ok(())
        }
    }
}

/// What the kill loop does after one pass.
#[derive(Debug, PartialEq, Eq)]
enum KillStep {
    /// The snapshot held no match: the kill is complete.
    Done,
    /// Someone is still alive and the budget allows another pass.
    Again,
    /// Someone survived the whole budget: report them instead of spinning.
    GiveUp,
}

/// Pure termination rule for [`kill_matching`], so a survivor can never turn
/// the loop into a hang.
fn kill_step(alive: usize, elapsed: Duration, budget: Duration) -> KillStep {
    if alive == 0 {
        KillStep::Done
    } else if elapsed >= budget {
        KillStep::GiveUp
    } else {
        KillStep::Again
    }
}

/// Whether the caller may spawn a new client after a kill attempt.
///
/// A kill that signalled someone but left a family member behind is the exact
/// state that makes the next client abort on `stalled cross-thread pipe`: the
/// caller must refuse and report, never "proceed anyway".
pub fn spawn_allowed(killed: bool, family_gone: bool) -> bool {
    !killed || family_gone
}

/// Terminate every process matching `matches`, re-snapshotting until none is
/// left. Returns true when at least one was signalled.
///
/// One pass is not enough: a dying client can spawn a helper after the first
/// snapshot, and that helper is exactly what makes the next client abort on
/// `stalled cross-thread pipe`. The pass repeats until a fresh snapshot is
/// empty, mirroring `close_running_games`.
fn kill_matching(matches: impl Fn(&str) -> bool) -> bool {
    let started = Instant::now();
    let mut sys = sysinfo::System::new();
    let mut signalled: BTreeMap<String, KillOutcome> = BTreeMap::new();
    let mut passes = 0u32;
    loop {
        refresh_process_names(&mut sys);
        passes += 1;
        let mut alive: BTreeMap<String, KillOutcome> = BTreeMap::new();
        for process in sys.processes().values() {
            if matches(process.name()) {
                let label = format!("{}({})", process.name(), process.pid().as_u32());
                let outcome = terminate_process(process);
                alive.insert(label.clone(), outcome);
                signalled.insert(label, outcome);
            }
        }
        match kill_step(alive.len(), started.elapsed(), KILL_TIMEOUT) {
            KillStep::Done => break,
            KillStep::GiveUp => {
                let summary = alive
                    .into_iter()
                    .map(|(label, outcome)| format!("{label}[{}]", outcome.as_tag()))
                    .collect::<Vec<_>>()
                    .join(", ");
                crate::desk_log_warn!(
                    "lifecycle",
                    "Steam family kill: still present after {} ms ({} pass(es), elevated={}): {}",
                    started.elapsed().as_millis(),
                    passes,
                    crate::core::elevation::is_elevated(),
                    summary
                );
                break;
            }
            KillStep::Again => std::thread::sleep(GONE_POLL),
        }
    }
    if !signalled.is_empty() {
        let summary = signalled
            .iter()
            .map(|(label, outcome)| format!("{label}[{}]", outcome.as_tag()))
            .collect::<Vec<_>>()
            .join(", ");
        crate::desk_log_info!(
            "lifecycle",
            "Steam family kill: signalled {} process(es) in {} pass(es) ({} ms, elevated={}): {}",
            signalled.len(),
            passes,
            started.elapsed().as_millis(),
            crate::core::elevation::is_elevated(),
            summary
        );
        // Give the OS a moment to release the pipe and cache handles, not just
        // to drop the processes from the snapshot.
        std::thread::sleep(KILL_SETTLE);
    }
    !signalled.is_empty()
}

/// Outcome of stopping Steam before relaunching it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownOutcome {
    /// No Steam client or web helper was running.
    NotRunning,
    /// `steam.exe -shutdown` closed the whole family cleanly.
    ExitedGracefully,
    /// Graceful shutdown did not finish in time; force kill closed the family.
    KilledAndExited,
    /// A family member survived even after the force-kill budget.
    TimedOut,
}

impl ShutdownOutcome {
    pub fn may_spawn(self) -> bool {
        !matches!(self, Self::TimedOut)
    }
}

/// Ask Steam to exit cleanly via `steam.exe -shutdown`. Returns true when the
/// shutdown command was dispatched.
fn request_graceful_steam_shutdown(steam_dir: &Path) -> bool {
    let raw = steam_dir.to_string_lossy();
    let Ok(root) = crate::steam::resolve::resolve_steam_path(&raw) else {
        return false;
    };
    let steam_exe = root.join("steam.exe");
    let mut cmd = std::process::Command::new(&steam_exe);
    cmd.arg("-shutdown").current_dir(&root);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: do not flash a console window for the shutdown signal.
        cmd.creation_flags(0x08000000);
    }
    match cmd.spawn() {
        Ok(_) => true,
        Err(e) => {
            crate::desk_log_warn!(
                "lifecycle",
                "Graceful Steam shutdown spawn failed ({}): {e}",
                steam_exe.display()
            );
            false
        }
    }
}

/// Stop Steam for a restart: try a clean `steam.exe -shutdown` first so Steam
/// closes its client pipes and helpers gracefully, and fall back to force-kill
/// only if the graceful window expires.
pub fn shutdown_steam_for_restart(steam_dir: &Path) -> ShutdownOutcome {
    let mut initial_sys = sysinfo::System::new();
    refresh_process_names(&mut initial_sys);
    let initial = family_names(&initial_sys);
    if initial.is_empty() {
        return ShutdownOutcome::NotRunning;
    }
    crate::desk_log_info!(
        "lifecycle",
        "shutdown_steam_for_restart: initial family (elevated={}): {}",
        crate::core::elevation::is_elevated(),
        initial.join(", ")
    );
    if request_graceful_steam_shutdown(steam_dir) {
        crate::desk_log_info!(
            "lifecycle",
            "Graceful Steam shutdown requested via steam.exe -shutdown (timeout {} ms)",
            GRACEFUL_SHUTDOWN_TIMEOUT.as_millis()
        );
        if wait_steam_family_gone_for(GRACEFUL_SHUTDOWN_TIMEOUT) {
            std::thread::sleep(GRACEFUL_SETTLE);
            crate::desk_log_info!("lifecycle", "Steam family exited gracefully");
            return ShutdownOutcome::ExitedGracefully;
        }
        crate::desk_log_warn!(
            "lifecycle",
            "Graceful Steam shutdown timed out; falling back to force kill"
        );
    }

    let killed = kill_steam_family();
    let gone = if killed {
        wait_steam_family_gone()
    } else {
        !is_steam_family_running_fresh()
    };
    if spawn_allowed(killed, gone) {
        ShutdownOutcome::KilledAndExited
    } else {
        ShutdownOutcome::TimedOut
    }
}

/// Waits for the Steam process family to stay absent after `-forcesteamupdate`
/// exits, falling back to a full shutdown if a child or relaunched process
/// lingers. Refuses to continue when processes survive the shutdown budget so
/// callers never mutate `steam.cfg` or inspect files while Steam is active.
pub fn settle_steam_after_bootstrapper(steam_dir: &Path) -> Result<ShutdownOutcome, String> {
    let started = Instant::now();
    if wait_steam_family_gone() {
        crate::desk_log_info!(
            "lifecycle",
            "settle_steam_after_bootstrapper: Steam family already gone ({} ms)",
            started.elapsed().as_millis()
        );
        return Ok(ShutdownOutcome::NotRunning);
    }

    crate::desk_log_warn!(
        "lifecycle",
        "settle_steam_after_bootstrapper: Steam family still active after {} ms; shutting down",
        started.elapsed().as_millis()
    );
    let outcome = shutdown_steam_for_restart(steam_dir);
    crate::desk_log_info!(
        "lifecycle",
        "settle_steam_after_bootstrapper: outcome={:?} ({} ms)",
        outcome,
        started.elapsed().as_millis()
    );
    if outcome == ShutdownOutcome::TimedOut {
        Err(
            "Steam processes did not exit after the client sync; aborting before modifying steam.cfg."
                .to_string(),
        )
    } else {
        Ok(outcome)
    }
}

/// Kill every process of the Steam family (client + web helpers). Returns true
/// when at least one was signalled.
///
/// The helpers are part of the kill, not an afterthought: one left alive keeps
/// the client pipe and the CEF cache handshake, so the next client would start
/// against a half-dead peer.
pub fn kill_steam_family() -> bool {
    kill_matching(is_steam_family_process_name)
}

/// Directories a Steam game runs from: `<library>/steamapps/common` for the
/// main install and every extra library.
///
/// This also covers the tools Steam keeps there (Common Redistributables,
/// SteamVR): they only run while the user is using Steam, and closing them is
/// the same "Steam is going away" outcome.
fn game_roots(steam_root: &Path) -> Vec<PathBuf> {
    let roots: Vec<PathBuf> = crate::steam::library::SteamLibraryScanner::new(steam_root)
        .discover_library_paths()
        .into_iter()
        .map(|library| library.join("steamapps").join("common"))
        .filter(|path| path.is_dir())
        .collect();
    crate::desk_log_info!(
        "lifecycle",
        "Steam game roots: {}",
        roots
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
    roots
}

fn normalized_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_lowercase()
}

/// True when `exe` lives under one of the game roots. Component-aware: a
/// sibling folder whose name merely starts with the same text does not match.
fn is_under_game_root(exe: &Path, roots: &[PathBuf]) -> bool {
    let exe = normalized_path(exe);
    roots.iter().any(|root| {
        let root = normalized_path(root);
        exe.len() > root.len()
            && exe.starts_with(&root)
            && exe.as_bytes().get(root.len()) == Some(&b'/')
    })
}

fn capture_acf_installdir(content: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("\"installdir\"") else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(after_quote) = rest.strip_prefix('"') else {
            continue;
        };
        let Some(value) = after_quote.split('"').next() else {
            continue;
        };
        let value = value.trim();
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

/// Locate the installed folder for `app_id` by checking `appmanifest_<app_id>.acf`
/// across all configured Steam libraries.
fn find_game_install_dir(steam_root: &Path, app_id: u32) -> Option<PathBuf> {
    let manifest_name = format!("appmanifest_{app_id}.acf");
    for library in
        crate::steam::library::SteamLibraryScanner::new(steam_root).discover_library_paths()
    {
        let acf_path = library.join("steamapps").join(&manifest_name);
        let Ok(content) = std::fs::read_to_string(&acf_path) else {
            continue;
        };
        let Some(install_dir) = capture_acf_installdir(&content) else {
            continue;
        };
        let game_dir = library.join("steamapps").join("common").join(install_dir);
        if game_dir.is_dir() {
            return Some(game_dir);
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn is_game_running_in_steam_registry(app_id: u32) -> Option<&'static str> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let app_key_path = format!(r"Software\Valve\Steam\Apps\{app_id}");
    if let Ok(app_key) = hkcu.open_subkey(&app_key_path) {
        if let Ok(running) = app_key.get_value::<u32, _>("Running") {
            if running == 1 {
                return Some("steam_registry:Apps/Running");
            }
        }
    }
    if let Ok(steam_key) = hkcu.open_subkey(r"Software\Valve\Steam") {
        if let Ok(running_app_id) = steam_key.get_value::<u32, _>("RunningAppID") {
            if running_app_id == app_id {
                return Some("steam_registry:RunningAppID");
            }
        }
    }
    None
}

#[cfg(not(target_os = "windows"))]
fn is_game_running_in_steam_registry(_app_id: u32) -> Option<&'static str> {
    None
}

/// Pure testable matcher returning the first process whose executable lives
/// under `game_root` (component-aware, case-insensitive).
fn match_process_under_game_dir<'a>(
    game_root: &Path,
    processes: impl IntoIterator<Item = (&'a str, u32, &'a Path)>,
) -> Option<(String, u32, PathBuf)> {
    let roots = [game_root.to_path_buf()];
    for (name, pid, exe) in processes {
        if is_under_game_root(exe, &roots) {
            return Some((name.to_string(), pid, exe.to_path_buf()));
        }
    }
    None
}

fn find_running_game_process(game_root: &Path) -> Option<(String, u32, PathBuf)> {
    let mut sys = sysinfo::System::new();
    refresh_process_exes(&mut sys);
    match_process_under_game_dir(
        game_root,
        sys.processes().values().filter_map(|process| {
            let exe = process.exe()?;
            Some((process.name(), process.pid().as_u32(), exe))
        }),
    )
}

/// Combines Steam's registry signal with the on-disk process scan.
///
/// Steam's `HKCU\Software\Valve\Steam\Apps\<id>\Running` and `RunningAppID`
/// keys can remain stuck at `1` / `<id>` after Steam crashes or is force-closed,
/// so the registry signal is only trusted while `steam.exe` is actually running.
/// Direct `.exe` launches under the game's install directory are always caught.
fn resolve_running_game_signal(
    steam_running: bool,
    registry_signal: Option<&'static str>,
    dir_process: Option<(String, u32, PathBuf)>,
) -> Option<String> {
    if steam_running {
        if let Some(signal) = registry_signal {
            return Some(signal.to_string());
        }
    }
    dir_process.map(|(name, pid, exe)| format!("{name} ({pid}) [{}]", exe.display()))
}

fn detect_running_game(steam_root: &Path, app_id: u32) -> Option<String> {
    if app_id == 0 {
        return None;
    }
    let steam_running = is_steam_running_fresh();
    let registry_signal = if steam_running {
        is_game_running_in_steam_registry(app_id)
    } else {
        None
    };
    if let Some(signal) = resolve_running_game_signal(steam_running, registry_signal, None) {
        return Some(signal);
    }
    let dir_process =
        find_game_install_dir(steam_root, app_id).and_then(|dir| find_running_game_process(&dir));
    resolve_running_game_signal(steam_running, None, dir_process)
}

fn format_game_running_error(app_id: u32, game_name: Option<&str>) -> String {
    let label = game_name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Game {app_id}"));
    format!("{label} is currently running. Close the game and try again.")
}

/// True when `app_id` is running according to Steam's registry OR has an active
/// process whose executable resides under the game's install directory (covers
/// direct `.exe` launches and OnlineFix/Spacewar sessions).
pub fn is_game_running(steam_root: &Path, app_id: u32) -> bool {
    match detect_running_game(steam_root, app_id) {
        Some(signal) => {
            crate::desk_log_info!(
                "lifecycle",
                "Detected running game for AppID {}: {}",
                app_id,
                signal
            );
            true
        }
        None => {
            crate::desk_log_debug!(
                "lifecycle",
                "Running-game check passed for AppID {} (not running)",
                app_id
            );
            false
        }
    }
}

/// Refuses a mutating operation while the target game is running.
pub fn ensure_game_not_running(
    steam_root: &Path,
    app_id: u32,
    game_name: Option<&str>,
) -> Result<(), String> {
    if let Some(signal) = detect_running_game(steam_root, app_id) {
        crate::desk_log_warn!(
            "lifecycle",
            "Blocked operation for AppID {}: game is running ({})",
            app_id,
            signal
        );
        return Err(format_game_running_error(app_id, game_name));
    }
    Ok(())
}

/// Close every process whose executable lives under a Steam game folder and
/// wait until they are gone. Returns the names that were matched.
///
/// The kill is retried on every poll: a bootstrapper can spawn the real game
/// executable after the first snapshot, and a self-restarting Steam helper must
/// not block the operation. A process that survives the whole window is named
/// in the error: the popup promised the game would close, so silently
/// continuing would hide the failure.
fn close_running_games(roots: &[PathBuf]) -> Result<Vec<String>, String> {
    if roots.is_empty() {
        return Ok(Vec::new());
    }
    let deadline = Instant::now() + GAME_GONE_TIMEOUT;
    let mut sys = sysinfo::System::new();
    let mut matched = BTreeSet::new();
    loop {
        refresh_process_exes(&mut sys);
        let mut alive = BTreeSet::new();
        for process in sys.processes().values() {
            let Some(exe) = process.exe() else {
                continue;
            };
            if !is_under_game_root(exe, roots) {
                continue;
            }
            let name = process.name().to_string();
            matched.insert(name.clone());
            alive.insert(name);
            let outcome = terminate_process(process);
            if matches!(outcome, KillOutcome::AccessDenied | KillOutcome::Failed(_)) {
                crate::desk_log_warn!(
                    "lifecycle",
                    "Game kill {}({}) -> {}",
                    process.name(),
                    process.pid().as_u32(),
                    outcome.as_tag()
                );
            }
        }
        if alive.is_empty() {
            return Ok(matched.into_iter().collect());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "These processes did not close: {}. Close them and try again.",
                alive.into_iter().collect::<Vec<_>>().join(", ")
            ));
        }
        std::thread::sleep(GONE_POLL);
    }
}

/// Close Steam completely and wait until the Steam folder is free again.
/// Used before replacing files in the Steam folder, where the UI has already
/// asked the user for consent.
///
/// A game launched from a Steam library is its own process and survives a Steam
/// exit, so it is closed first (the consent popup warns the user to save). The
/// web helpers are terminated and waited for like the client: they keep cache
/// and pipe state inside the same folder, so their exit is part of "closed".
pub fn close_steam(steam_root: &Path) -> Result<(), String> {
    let roots = game_roots(steam_root);
    let closed = close_running_games(&roots)?;
    if !closed.is_empty() {
        crate::desk_log_info!(
            "lifecycle",
            "Closed {} game process(es) before Steam: {}",
            closed.len(),
            closed.join(", ")
        );
    }

    kill_matching(is_steam_family_process_name);
    // The wait covers the helpers too: they hold the very files being replaced,
    // so "steam.exe is gone" alone is not a closed Steam.
    if !wait_steam_family_gone() {
        return Err("Steam did not close in time. Close Steam and try again.".to_string());
    }

    // One last sweep: a game can finish bootstrapping while Steam shuts down,
    // after the pre-kill snapshot was clean.
    let late = close_running_games(&roots)?;
    if !late.is_empty() {
        crate::desk_log_info!(
            "lifecycle",
            "Closed {} game process(es) spawned during the Steam shutdown: {}",
            late.len(),
            late.join(", ")
        );
    }
    Ok(())
}

/// Block until no member of the Steam family is visible for
/// [`GONE_CLEAN_POLLS`] consecutive polls, up to `GONE_TIMEOUT`.
pub fn wait_steam_family_gone() -> bool {
    wait_steam_family_gone_for(GONE_TIMEOUT)
}

fn wait_steam_family_gone_for(timeout: Duration) -> bool {
    let started = Instant::now();
    let deadline = started + timeout;
    let mut sys = sysinfo::System::new();
    let mut watch = GoneWatch::default();
    loop {
        refresh_process_names(&mut sys);
        let present = snapshot_has_steam_family(&sys);
        if watch.observe(present) {
            crate::desk_log_info!(
                "lifecycle",
                "wait_steam_family_gone: gone after {} ms ({} clean polls).",
                started.elapsed().as_millis(),
                GONE_CLEAN_POLLS
            );
            return true;
        }
        if Instant::now() >= deadline {
            crate::desk_log_warn!(
                "lifecycle",
                "wait_steam_family_gone: still present after {} ms: {}",
                started.elapsed().as_millis(),
                family_names(&sys).join(", ")
            );
            return false;
        }
        std::thread::sleep(GONE_POLL);
    }
}

#[cfg(target_os = "windows")]
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
#[cfg(target_os = "windows")]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// True when the Windows Explorer desktop shell is active (`Shell_TrayWnd`
/// exists), so passing an `.exe` path to `explorer.exe` delegates launch to
/// the running shell instead of starting a new desktop session.
#[cfg(target_os = "windows")]
fn explorer_shell_active() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW;
    static CLASS_NAME: [u16; 14] = [
        b'S' as u16,
        b'h' as u16,
        b'e' as u16,
        b'l' as u16,
        b'l' as u16,
        b'_' as u16,
        b'T' as u16,
        b'r' as u16,
        b'a' as u16,
        b'y' as u16,
        b'W' as u16,
        b'n' as u16,
        b'd' as u16,
        0,
    ];
    // SAFETY: CLASS_NAME is a static NUL-terminated UTF-16 string and a null
    // window title matches any window of that class.
    unsafe { !FindWindowW(CLASS_NAME.as_ptr(), std::ptr::null()).is_null() }
}

/// Spawn `steam.exe` from the given Steam root, fully detached from
/// AetherDesk's process tree and Windows Job Object.
///
/// Spawning `steam.exe` directly as a child process makes Steam and every
/// process it starts inherit AetherDesk's Job Object, so Windows Task Manager
/// keeps grouping Steam under `AetherDesk` even after AetherDesk exits.
/// Delegating to the active Explorer shell launches Steam as a direct child
/// of `explorer.exe` in its own Job Object; when Explorer is unavailable, we
/// break away from the current Job Object directly.
pub fn spawn_steam(steam_dir: &Path) -> Result<PathBuf, String> {
    let raw = steam_dir.to_string_lossy();
    let root =
        crate::steam::resolve::resolve_steam_path(&raw).map_err(|error| error.message(&raw))?;
    let steam_exe = root.join("steam.exe");
    if !steam_exe.is_file() {
        return Err(format!(
            "Steam executable not found at {}",
            steam_exe.display()
        ));
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;

        if explorer_shell_active()
            && std::process::Command::new("explorer.exe")
                .arg(&steam_exe)
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .is_ok()
        {
            return Ok(steam_exe);
        }

        let detached = std::process::Command::new(&steam_exe)
            .current_dir(&root)
            .creation_flags(CREATE_BREAKAWAY_FROM_JOB | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW)
            .spawn();
        if detached.is_ok() {
            return Ok(steam_exe);
        }

        std::process::Command::new(&steam_exe)
            .current_dir(&root)
            .creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("Failed to launch Steam process: {e}"))?;
        Ok(steam_exe)
    }

    #[cfg(not(target_os = "windows"))]
    {
        std::process::Command::new(&steam_exe)
            .current_dir(&root)
            .spawn()
            .map_err(|e| format!("Failed to launch Steam process: {e}"))?;
        Ok(steam_exe)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_family_matcher_covers_steam_and_its_helpers_but_not_the_service() {
        assert!(is_steam_family_process_name("steam.exe"));
        assert!(is_steam_family_process_name("Steam.exe"));
        assert!(is_steam_family_process_name("steamwebhelper.exe"));
        assert!(is_steam_family_process_name("SteamWebHelper.exe"));
        assert!(!is_steam_family_process_name("steamservice.exe"));
        assert!(!is_steam_family_process_name("game.exe"));
    }

    #[test]
    fn the_family_wait_stays_awake_while_a_web_helper_is_alive() {
        // The restart race: steam.exe is gone but a helper is still shutting
        // down, so the wait must not report the family as closed.
        assert!(names_have_steam_family(vec![
            "steamwebhelper.exe".to_string()
        ]));
        assert!(names_have_steam_family(vec![
            "explorer.exe".to_string(),
            "SteamWebHelper.exe".to_string(),
        ]));
        assert!(!names_have_steam_family(Vec::new()));
        // The Windows service outlives every client by design.
        assert!(!names_have_steam_family(vec![
            "steamservice.exe".to_string(),
            "explorer.exe".to_string(),
        ]));
    }

    #[test]
    fn a_game_process_is_recognised_by_its_library_common_folder() {
        let roots = vec![PathBuf::from(r"C:\SteamLibrary\steamapps\common")];

        assert!(is_under_game_root(
            Path::new(r"C:\SteamLibrary\steamapps\common\Skyrim\SkyrimSE.exe"),
            &roots
        ));
        // Windows paths arrive with either separator and any casing.
        assert!(is_under_game_root(
            Path::new(r"c:/steamlibrary/STEAMAPPS/Common/skyrim/SkyrimSE.exe"),
            &roots
        ));
        // A sibling folder whose name merely starts with the same text.
        assert!(!is_under_game_root(
            Path::new(r"C:\SteamLibrary\steamapps\common2\Skyrim\SkyrimSE.exe"),
            &roots
        ));
        assert!(!is_under_game_root(
            Path::new(r"C:\SteamLibrary\steamapps\common\Skyrim2\SkyrimSE.exe"),
            &[PathBuf::from(r"C:\SteamLibrary\steamapps\common\Skyrim")]
        ));
        assert!(!is_under_game_root(Path::new(r"C:\Games\game.exe"), &roots));
    }

    #[test]
    fn a_kill_pass_stops_on_an_empty_snapshot_or_on_the_deadline() {
        let budget = Duration::from_secs(4);
        assert_eq!(kill_step(0, Duration::ZERO, budget), KillStep::Done);
        assert_eq!(
            kill_step(1, Duration::from_secs(1), budget),
            KillStep::Again,
            "a survivor inside the budget earns another pass"
        );
        assert_eq!(
            kill_step(1, budget, budget),
            KillStep::GiveUp,
            "a survivor at the deadline is reported, not retried forever"
        );
    }

    #[test]
    fn a_new_client_is_spawned_only_when_the_previous_family_is_gone() {
        // Spawning onto a live family is the crash this module prevents: the
        // caller must refuse instead of "proceeding anyway".
        assert!(spawn_allowed(false, false), "Steam was not running");
        assert!(spawn_allowed(true, true), "the family was confirmed gone");
        assert!(
            !spawn_allowed(true, false),
            "kill signalled someone but the family is still present"
        );
        assert!(ShutdownOutcome::NotRunning.may_spawn());
        assert!(ShutdownOutcome::ExitedGracefully.may_spawn());
        assert!(ShutdownOutcome::KilledAndExited.may_spawn());
        assert!(!ShutdownOutcome::TimedOut.may_spawn());
    }

    #[test]
    fn one_clean_poll_does_not_count_the_steam_family_as_gone() {
        // The restart race: the client dies, the first poll sees nothing, and a
        // helper the dying client spawned shows up right after. Releasing the
        // spawn on that poll is what makes the new client abort on
        // "stalled cross-thread pipe"; the family must stay empty for two
        // polls a GONE_POLL apart.
        let mut watch = GoneWatch::default();
        assert!(
            !watch.observe(false),
            "the first clean poll must not release the spawn"
        );
        assert!(
            watch.observe(false),
            "two consecutive clean polls release the spawn"
        );
    }

    #[test]
    fn a_steam_member_seen_again_restarts_the_clean_poll_run() {
        let mut watch = GoneWatch::default();
        assert!(!watch.observe(false));
        assert!(
            !watch.observe(true),
            "a helper seen again must restart the run"
        );
        assert!(!watch.observe(false));
        assert!(watch.observe(false));
    }

    #[test]
    fn game_roots_cover_every_library_with_a_common_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let steam = tmp.path().join("Steam");
        let extra = tmp.path().join("Library");
        let empty = tmp.path().join("Empty");
        std::fs::create_dir_all(steam.join("steamapps").join("common")).unwrap();
        std::fs::create_dir_all(extra.join("steamapps").join("common")).unwrap();
        std::fs::create_dir_all(empty.join("steamapps")).unwrap();
        std::fs::write(
            steam.join("steamapps").join("libraryfolders.vdf"),
            format!(
                "\"libraryfolders\"\n{{\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n\t\"2\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n}}\n",
                extra.display(),
                empty.display()
            ),
        )
        .unwrap();

        let roots = game_roots(&steam);

        assert!(roots.contains(&steam.join("steamapps").join("common")));
        assert!(roots.contains(&extra.join("steamapps").join("common")));
        // A library without a common folder contributes nothing.
        assert_eq!(roots.len(), 2);
    }

    #[test]
    fn win32_kill_errors_distinguish_elevation_from_already_terminating_process() {
        const ERROR_ACCESS_DENIED: u32 = 5;
        const ERROR_INVALID_PARAMETER: u32 = 87;

        // OpenProcess denied = privilege boundary (e.g. elevated Steam).
        assert_eq!(
            classify_win32_kill_error(KillStage::OpenProcess, ERROR_ACCESS_DENIED),
            KillOutcome::AccessDenied
        );
        // OpenProcess invalid parameter = PID disappeared between snapshot and open.
        assert_eq!(
            classify_win32_kill_error(KillStage::OpenProcess, ERROR_INVALID_PARAMETER),
            KillOutcome::AlreadyExited
        );
        // OpenProcess succeeded, TerminateProcess denied = process already in
        // STATUS_PROCESS_IS_TERMINATING (kernel/WER teardown).
        assert_eq!(
            classify_win32_kill_error(KillStage::TerminateProcess, ERROR_ACCESS_DENIED),
            KillOutcome::AlreadyTerminating
        );
        assert_eq!(
            classify_win32_kill_error(KillStage::TerminateProcess, 1234),
            KillOutcome::Failed(1234)
        );
    }

    #[test]
    fn match_process_under_game_dir_handles_casing_separators_and_siblings() {
        let game_root = Path::new(r"C:\Program Files (x86)\Steam\steamapps\common\Big Walk");
        let matched = match_process_under_game_dir(
            game_root,
            [
                (
                    "other.exe",
                    10,
                    Path::new(r"C:\Program Files (x86)\Steam\steamapps\common\Big Walk 2\game.exe"),
                ),
                (
                    "notepad.exe",
                    20,
                    Path::new(r"C:\Windows\System32\notepad.exe"),
                ),
                (
                    "BigWalk.exe",
                    30,
                    Path::new(
                        "c:/program files (x86)/steam/steamapps/common/big walk/Bin/BigWalk.exe",
                    ),
                ),
            ],
        );
        assert_eq!(
            matched,
            Some((
                "BigWalk.exe".to_string(),
                30,
                PathBuf::from(
                    "c:/program files (x86)/steam/steamapps/common/big walk/Bin/BigWalk.exe"
                ),
            ))
        );

        let sibling_only = match_process_under_game_dir(
            game_root,
            [(
                "other.exe",
                10,
                Path::new(r"C:\Program Files (x86)\Steam\steamapps\common\Big Walk 2\game.exe"),
            )],
        );
        assert_eq!(sibling_only, None);
    }

    #[test]
    fn find_game_install_dir_reads_acf_across_libraries() {
        let tmp = tempfile::tempdir().unwrap();
        let steam = tmp.path().join("Steam");
        let extra = tmp.path().join("ExtraLib");
        let game_dir = extra.join("steamapps").join("common").join("Big Walk");
        std::fs::create_dir_all(steam.join("steamapps")).unwrap();
        std::fs::create_dir_all(&game_dir).unwrap();
        std::fs::write(
            steam.join("steamapps").join("libraryfolders.vdf"),
            format!(
                "\"libraryfolders\"\n{{\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n}}\n",
                extra.display()
            ),
        )
        .unwrap();
        std::fs::write(
            extra.join("steamapps").join("appmanifest_12345.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\t\"12345\"\n\t\"installdir\"\t\t\"Big Walk\"\n}\n",
        )
        .unwrap();

        assert_eq!(find_game_install_dir(&steam, 12345), Some(game_dir));
        assert_eq!(find_game_install_dir(&steam, 99999), None);
    }

    #[test]
    fn resolve_running_game_signal_ignores_stale_registry_when_steam_closed() {
        assert_eq!(
            resolve_running_game_signal(false, Some("steam_registry:Apps/Running"), None),
            None
        );
        assert_eq!(
            resolve_running_game_signal(true, Some("steam_registry:Apps/Running"), None),
            Some("steam_registry:Apps/Running".to_string())
        );
        assert_eq!(
            resolve_running_game_signal(
                false,
                Some("steam_registry:Apps/Running"),
                Some((
                    "Game.exe".to_string(),
                    42,
                    PathBuf::from(r"C:\Games\Game\Game.exe"),
                )),
            ),
            Some(r"Game.exe (42) [C:\Games\Game\Game.exe]".to_string())
        );
    }

    #[test]
    fn format_game_running_error_uses_name_or_appid_fallback() {
        assert_eq!(
            format_game_running_error(123, Some("Big Walk")),
            "Big Walk is currently running. Close the game and try again."
        );
        assert_eq!(
            format_game_running_error(123, Some("   ")),
            "Game 123 is currently running. Close the game and try again."
        );
        assert_eq!(
            format_game_running_error(123, None),
            "Game 123 is currently running. Close the game and try again."
        );
    }
}
