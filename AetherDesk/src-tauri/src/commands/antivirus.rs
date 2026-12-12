// Windows Defender exclusion helpers.
//
// AetherDesk applies crack files into Steam library folders, which Windows
// Defender may flag as false positives and silently quarantine. The exclusion
// set therefore covers:
//
//   1. The app processes (`AetherDesk.exe`, `aether_updater.exe`) excluded BY
//      NAME, so they are ignored regardless of where the portable folder lives
//      — the exclusion survives moving the folder around. This is the durable
//      fix for a portable distribution.
//   2. `steam.exe` excluded BY NAME: since Steam is the process that loads the
//      cracked games, this covers every library (main + extras on any drive)
//      without needing to enumerate paths one by one.
//   3. Every Steam library folder discovered from the configured Steam path
//      (main install + any extra libraries registered in libraryfolders.vdf),
//      excluded by absolute path as a second layer.
//
// AetherDesk runs unelevated by default. Adding Windows Defender exclusions
// (`Add-MpPreference`) strictly requires administrator privileges, so
// `apply_antivirus_exclusion` runs PowerShell directly when already elevated
// and requests on-demand UAC elevation (`runas`) otherwise.
use crate::core::elevation::{self, ElevationError};
use crate::core::paths::LocalAppPaths;
use crate::core::settings::SettingsManager;
use crate::steam::library::SteamLibraryScanner;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Whether the antivirus-exclusion prompt has already been handled by the user.
#[tauri::command]
pub fn get_antivirus_exclusion_done(app: tauri::AppHandle) -> Result<bool, String> {
    Ok(crate::core::settings::load_settings(&app).antivirus_exclusion_done)
}

/// Persist that the user has handled the exclusion (used by "I added it
/// manually" / when the automatic PowerShell succeeded).
#[tauri::command]
pub fn acknowledge_antivirus_exclusion(app: tauri::AppHandle) -> Result<(), String> {
    let manager = SettingsManager::new(&app);
    manager
        .update_or_reset("acknowledge-antivirus_exclusion_done", |settings| {
            settings.antivirus_exclusion_done = true;
            Ok(())
        })
        .map(|_| ())
}

/// Collect every folder that needs a Windows Defender exclusion.
///
/// Returns a de-duplicated list of folders to exclude by absolute path:
///   - The AetherDesk install root (covers the current folder; the durable,
///     location-independent protection comes from the process exclusions).
///   - The configured Steam path.
///   - Every extra Steam library discovered from `libraryfolders.vdf`.
fn collect_exclusion_paths(app: &tauri::AppHandle) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut paths = Vec::new();

    let mut push = |path: PathBuf| {
        if !path.is_dir() {
            return;
        }
        let key = path
            .to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_lowercase();
        if seen.insert(key) {
            paths.push(path);
        }
    };

    // 1. AetherDesk install folder.
    push(LocalAppPaths::install_root());

    // 2. Steam folders (main path + every library from libraryfolders.vdf).
    // Best-effort: when Steam is unconfigured/misconfigured the process-name
    // exclusions below still protect it wherever it lives.
    let settings = crate::core::settings::load_settings(app);
    match crate::steam::resolve::resolve_steam_path(&settings.steam_path) {
        Ok(steam_root) => {
            let scanner = SteamLibraryScanner::new(steam_root);
            for library in scanner.discover_library_paths() {
                push(library);
            }
        }
        Err(crate::steam::resolve::SteamPathError::Empty) => {}
        Err(error) => {
            crate::desk_log_warn!(
                "antivirus",
                "Skipping Steam path exclusions: {}",
                error.message(&settings.steam_path)
            );
        }
    }

    paths
}

/// The process names to exclude by name (not path). Excluding a process by its
/// *file name* makes Windows Defender ignore it **regardless of where it runs
/// from**, which is exactly what a portable app that can be moved between
/// folders needs: the exclusion stays valid no matter where the ZIP is unpacked.
///
/// - `AetherDesk.exe` / `aether_updater.exe`: the app and its temporary updater
///   copy (the latter runs from a temp path under AetherData).
/// - `steam.exe`: covers every game process Steam loads, so cracks / manifests /
///   DLLs written into **any** Steam library (including extra libraries on other
///   drives) are not flagged — the exclusion follows Steam regardless of where
///   each library lives.
const APP_PROCESS_EXCLUSIONS: [&str; 3] = ["AetherDesk.exe", "aether_updater.exe", "steam.exe"];

/// Try to add the relevant exclusions to Windows Defender via a hidden
/// PowerShell child. When AetherDesk is already elevated, PowerShell runs
/// directly; when unelevated, a single UAC prompt (`runas`) is requested for
/// the PowerShell call.
///
/// The exclusions are two kinds:
///   - *Process* exclusions (`AetherDesk.exe`, `aether_updater.exe`, `steam.exe`):
///     matched by file name, so they follow the app and Steam wherever they live
///     — no re-detection needed. This is the durable fix, and it covers every
///     Steam library (including extra ones on other drives).
///   - *Path* exclusions for the Steam library folders: a second layer where
///     crack / manifest / DLL files are written, so even files on disk (not just
///     ones being touched by a running process) are protected.
#[tauri::command]
pub fn apply_antivirus_exclusion(app: tauri::AppHandle) -> Result<String, String> {
    let folders = collect_exclusion_paths(&app);

    // Build a single PowerShell script that adds every exclusion in one hidden
    // invocation instead of spawning one child process per exclusion.
    let mut script = Vec::new();

    // 1. Process exclusions — location-independent, cover the app, updater and
    //    Steam.
    for process in &APP_PROCESS_EXCLUSIONS {
        script.push(format!(
            "Add-MpPreference -ExclusionProcess '{}' -ErrorAction Stop",
            process
        ));
    }

    // 2. Path exclusions — Steam library folders (and the current install root).
    for path in &folders {
        let escaped = path.to_string_lossy().replace('\'', "''");
        script.push(format!(
            "Add-MpPreference -ExclusionPath '{}' -ErrorAction Stop",
            escaped
        ));
    }

    let script = script.join("; ");
    crate::desk_log_info!(
        "antivirus",
        "Applying Windows Defender exclusions for {} folders and {} processes (elevated={})",
        folders.len(),
        APP_PROCESS_EXCLUSIONS.len(),
        elevation::is_elevated()
    );

    let outcome = if elevation::is_elevated() {
        run_direct_powershell(&script)
    } else {
        run_elevated_powershell(&script)
    };

    match outcome {
        Ok(()) => {
            acknowledge_antivirus_exclusion(app)?;
            crate::desk_log_info!(
                "antivirus",
                "Successfully applied Windows Defender exclusions"
            );
            Ok("Windows Defender exclusions added.".to_string())
        }
        Err(PowerShellOutcome::Cancelled) => {
            crate::desk_log_info!(
                "antivirus",
                "Windows Defender exclusion cancelled at UAC prompt"
            );
            Err("Administrator permission was cancelled. You can try again or add the exclusions manually in Windows Security.".to_string())
        }
        Err(PowerShellOutcome::LaunchFailed(msg)) => Err(msg),
        Err(PowerShellOutcome::Refused(stderr)) => {
            crate::desk_log_error!(
                "antivirus",
                "Failed to apply Windows Defender exclusions via PowerShell: {}",
                first_log_line(&stderr)
            );
            Err(format!(
                "Windows Defender refused the exclusion ({}). You can add the folders manually in Windows Security.",
                refusal_summary(&stderr)
            ))
        }
    }
}

enum PowerShellOutcome {
    Cancelled,
    LaunchFailed(String),
    Refused(String),
}

fn run_direct_powershell(script: &str) -> Result<(), PowerShellOutcome> {
    let mut command = Command::new("powershell.exe");
    command.args([
        "-NoProfile",
        "-WindowStyle",
        "Hidden",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        script,
    ]);
    hide_window(&mut command);

    let output = command.output().map_err(|error| {
        PowerShellOutcome::LaunchFailed(format!("Failed to launch PowerShell: {error}"))
    })?;

    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(PowerShellOutcome::Refused(stderr))
    }
}

/// Runs the exclusion script via an on-demand elevated PowerShell child.
///
/// `ShellExecuteExW` cannot capture stdout/stderr pipes directly, so the
/// wrapped script writes any terminating error to a unique temp file that is
/// always removed before returning.
fn run_elevated_powershell(script: &str) -> Result<(), PowerShellOutcome> {
    const ELEVATED_PS_TIMEOUT: Duration = Duration::from_secs(60);

    let nonce: u64 = rand::random();
    let pid = std::process::id();
    let temp_dir = std::env::temp_dir();
    let script_path = temp_dir.join(format!("aether_defender_{pid}_{nonce:016x}.ps1"));
    let err_path = temp_dir.join(format!("aether_defender_{pid}_{nonce:016x}.err"));

    let escaped_err = err_path.to_string_lossy().replace('\'', "''");
    let wrapped = format!(
        "try {{\r\n{script}\r\n}} catch {{\r\n  $_.Exception.Message | Out-File -LiteralPath '{escaped_err}' -Encoding UTF8\r\n  exit 1\r\n}}\r\n"
    );

    std::fs::write(&script_path, wrapped.as_bytes()).map_err(|error| {
        PowerShellOutcome::LaunchFailed(format!(
            "Failed to stage PowerShell exclusion script: {error}"
        ))
    })?;

    let args = format!(
        "-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File \"{}\"",
        script_path.display()
    );
    let result = elevation::run_elevated(
        Path::new("powershell.exe"),
        &args,
        None,
        true,
        Some(ELEVATED_PS_TIMEOUT),
    );

    let stderr = std::fs::read_to_string(&err_path)
        .unwrap_or_default()
        .trim_start_matches('\u{feff}')
        .trim()
        .to_string();
    let _ = std::fs::remove_file(&script_path);
    let _ = std::fs::remove_file(&err_path);

    match result {
        Ok(0) => Ok(()),
        Ok(_) => Err(PowerShellOutcome::Refused(stderr)),
        Err(ElevationError::Cancelled) => Err(PowerShellOutcome::Cancelled),
        Err(ElevationError::TimedOut(_)) => Err(PowerShellOutcome::LaunchFailed(
            "Windows Defender exclusion timed out.".to_string(),
        )),
        Err(ElevationError::Failed(msg)) => Err(PowerShellOutcome::LaunchFailed(format!(
            "Failed to launch elevated PowerShell: {msg}"
        ))),
    }
}

/// One-line, redacted summary for the UI: never forwards raw PowerShell
/// output (paths, policy text) to toasts. Known patterns map to fixed
/// messages; anything else becomes a generic failure.
fn refusal_summary(stderr: &str) -> String {
    if stderr.is_empty() {
        return "unknown error".to_string();
    }
    let lower = stderr.to_lowercase();
    if lower.contains("access is denied") || lower.contains("unauthorizedaccess") {
        return "access denied — run AetherDesk elevated".to_string();
    }
    if lower.contains("not recognized")
        || lower.contains("add-mppreference") && lower.contains("not found")
    {
        return "Defender PowerShell module unavailable".to_string();
    }
    "rejected by Windows Defender".to_string()
}

/// First line, capped, for the session log (single-line discipline).
fn first_log_line(stderr: &str) -> String {
    const MAX_CHARS: usize = 300;
    let first = stderr.lines().next().unwrap_or("").trim();
    if first.len() <= MAX_CHARS {
        return first.to_string();
    }
    // Cut on a char boundary, never mid-UTF-8.
    let mut end = MAX_CHARS;
    while !first.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &first[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusal_summary_never_forwards_raw_stderr() {
        let raw = "Add-MpPreference : Access is denied. At C:\\secret\\admin\\script.ps1:1 char:1";
        let summary = refusal_summary(raw);
        assert!(
            !summary.contains("C:\\secret"),
            "raw path leaked: {summary}"
        );
        assert!(summary.contains("elevated"));
        assert_eq!(refusal_summary(""), "unknown error");
        assert_eq!(
            refusal_summary("weird new failure mode xyz"),
            "rejected by Windows Defender"
        );
    }

    #[test]
    fn first_log_line_is_single_capped_line() {
        assert_eq!(first_log_line("a\nb\nc"), "a");
        let long = "x".repeat(500);
        assert!(first_log_line(&long).len() <= 303);
        // Multibyte-safe truncation (U+20AC spans 3 bytes in UTF-8).
        let euro = "€".repeat(400);
        let cut = first_log_line(&euro);
        assert!(cut.len() <= 303);
        assert!(cut.ends_with('…'));
    }
}

/// Open the Windows Security "Virus & threat protection" page so the user can
/// add the exclusion manually.
#[tauri::command]
pub fn open_windows_security() {
    crate::desk_log_info!("antivirus", "Opening Windows Security settings page");
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", "windowsdefender://threatsettings"])
        .spawn();
}

/// Open the app install folder in Explorer (handy for manual exclusions).
#[tauri::command]
pub fn open_app_folder() {
    let path = LocalAppPaths::install_root();
    crate::desk_log_info!(
        "antivirus",
        "Opening app install folder in Explorer: {}",
        path.display()
    );
    let _ = std::process::Command::new("explorer.exe").arg(path).spawn();
}

/// Configure a `Command` to hide its console window on Windows.
#[cfg(target_os = "windows")]
fn hide_window(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

/// No-op on non-Windows platforms.
#[cfg(not(target_os = "windows"))]
fn hide_window(_command: &mut Command) {}
