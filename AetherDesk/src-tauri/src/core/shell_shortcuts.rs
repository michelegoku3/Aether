//! Windows Start Menu / Desktop shortcuts and Explorer icon-cache refresh.
//!
//! The title-bar icon is set with `Window::set_icon`. Desktop, Start Menu and
//! Explorer folders show the icon of the `.lnk` (or of the `.exe` resource).
//! We keep those shortcuts pointed at a stable `config/icons/shell.ico` and
//! ask the shell to reload so Windows' icon cache updates without restarting Explorer.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const SHELL_ICO_NAME: &str = "shell.ico";
const SHORTCUT_FILE_NAME: &str = "AetherDesk.lnk";
const SHORTCUT_DESCRIPTION: &str = "AetherDesk - Steam Library Manager";

/// True while a desktop shortcut creation is already running so rapid clicks
/// cannot spawn two concurrent PowerShell COM calls against the same `.lnk`.
static SHORTCUT_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

struct ShortcutSlot(());

impl Drop for ShortcutSlot {
    fn drop(&mut self) {
        SHORTCUT_IN_FLIGHT.store(false, Ordering::SeqCst);
    }
}

fn claim_shortcut_slot() -> Option<ShortcutSlot> {
    SHORTCUT_IN_FLIGHT
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .ok()
        .map(|_| ShortcutSlot(()))
}

fn is_helper_exe_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(|n| {
            n.eq_ignore_ascii_case("aether_updater.exe")
                || n.eq_ignore_ascii_case("aether_uninstaller.exe")
        })
        .unwrap_or(false)
}

fn validate_shortcut_source(
    exe_path: &Path,
    location: &crate::updater::desk_uninstall::InstallLocationStatus,
) -> Result<(), String> {
    if is_helper_exe_name(exe_path) {
        return Err(format!(
            "Cannot create a shortcut pointing to helper executable {}",
            exe_path.display()
        ));
    }
    if !location.valid {
        return Err(crate::updater::desk_uninstall::protected_install_error_message(location));
    }
    Ok(())
}

/// Creates (or updates) `AetherDesk.lnk` on the user's Desktop pointing to the
/// running `AetherDesk.exe` with the active shell icon.
pub fn create_desktop_shortcut() -> Result<String, String> {
    let Some(_slot) = claim_shortcut_slot() else {
        crate::desk_log_warn!(
            "shortcuts",
            "Desktop shortcut creation refused: another request is already in progress"
        );
        return Err("Desktop shortcut creation is already in progress.".to_string());
    };

    let exe_path =
        std::env::current_exe().map_err(|e| format!("Failed to resolve current exe: {e}"))?;
    let location = crate::updater::desk_uninstall::check_install_location();
    if let Err(error) = validate_shortcut_source(&exe_path, &location) {
        crate::desk_log_warn!("shortcuts", "Refusing desktop shortcut: {error}");
        return Err(error);
    }

    let desktop_dir =
        dirs::desktop_dir().ok_or_else(|| "Failed to locate the Desktop folder.".to_string())?;
    let shortcut_path = desktop_dir.join(SHORTCUT_FILE_NAME);
    let icon_ico = if shell_ico_path().is_file() {
        shell_ico_path()
    } else {
        materialize_shell_ico(None)?
    };

    #[cfg(target_os = "windows")]
    {
        windows_impl::create_shortcut(&shortcut_path, &exe_path, &icon_ico)?;
        crate::desk_log_info!(
            "shortcuts",
            "Created desktop shortcut {} -> {} (icon={})",
            shortcut_path.display(),
            exe_path.display(),
            icon_ico.display()
        );
        Ok("Desktop shortcut created.".to_string())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (shortcut_path, icon_ico);
        Err("Desktop shortcuts are only supported on Windows.".to_string())
    }
}

pub fn shell_ico_path() -> PathBuf {
    crate::core::custom_css::icons_dir().join(SHELL_ICO_NAME)
}

/// Write the ICO used by shortcuts. Overwrites in place; the shell is then
/// notified so the cache picks up the new bytes.
///
/// `source = None` always materialises the **official** bundled AetherDesk icon
/// (never a leftover custom file). Callers that disable custom icons or run
/// uninstall must pass `None` so Start Menu / Desktop return to stock.
pub fn materialize_shell_ico(source: Option<&Path>) -> Result<PathBuf, String> {
    let dest = shell_ico_path();
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create icons folder: {}", e))?;
    }

    // Always rewrite shell.ico so a previous custom icon cannot stick around
    // after the user disables custom icons or uninstalls.
    match source {
        Some(src) if is_ico(src) => {
            fs::copy(src, &dest)
                .map_err(|e| format!("Failed to copy icon to {}: {}", dest.display(), e))?;
        }
        Some(src) => {
            let bytes =
                fs::read(src).map_err(|e| format!("Failed to read {}: {}", src.display(), e))?;
            write_decoded_ico(&bytes, &dest)?;
        }
        None => {
            write_decoded_ico(crate::core::custom_css::DEFAULT_AETHER_ICON, &dest).or_else(
                |_| {
                    fs::write(&dest, crate::core::custom_css::DEFAULT_AETHER_ICON)
                        .map_err(|e| format!("Failed to write default shell.ico: {}", e))
                },
            )?;
        }
    }

    Ok(dest)
}

fn is_ico(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("ico"))
        .unwrap_or(false)
}

fn write_decoded_ico(bytes: &[u8], dest: &Path) -> Result<(), String> {
    let decoded =
        image::load_from_memory(bytes).map_err(|e| format!("Unsupported icon format: {}", e))?;
    let mut out = Vec::new();
    decoded
        .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Ico)
        .map_err(|e| format!("Failed to encode ICO: {}", e))?;
    fs::write(dest, out).map_err(|e| format!("Failed to write {}: {}", dest.display(), e))
}

/// Create/update Start Menu + existing Desktop shortcuts and refresh Explorer.
pub fn sync_windows_shortcuts(icon_ico: &Path) {
    #[cfg(target_os = "windows")]
    windows_impl::sync(icon_ico);
    #[cfg(not(target_os = "windows"))]
    let _ = icon_ico;
}

#[cfg(target_os = "windows")]
mod windows_impl {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    use crate::util::process::CREATE_NO_WINDOW;

    pub fn sync(icon_ico: &Path) {
        let Ok(exe_path) = std::env::current_exe() else {
            return;
        };
        if is_helper_exe_name(&exe_path) {
            return;
        }
        let Some(work_dir) = exe_path.parent() else {
            return;
        };

        let mut targets = Vec::new();
        if let Ok(appdata) = std::env::var("APPDATA") {
            let programs = Path::new(&appdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs");
            let _ = fs::create_dir_all(&programs);
            targets.push(programs.join(SHORTCUT_FILE_NAME));
        }
        if let Some(desktop_dir) = dirs::desktop_dir() {
            let desktop = desktop_dir.join(SHORTCUT_FILE_NAME);
            if desktop.exists() {
                targets.push(desktop);
            }
        }
        if let Ok(userprofile) = std::env::var("USERPROFILE") {
            let desktop = Path::new(&userprofile)
                .join("Desktop")
                .join(SHORTCUT_FILE_NAME);
            if desktop.exists() && !targets.contains(&desktop) {
                targets.push(desktop);
            }
        }
        if let Ok(public) = std::env::var("PUBLIC") {
            let desktop = Path::new(&public).join("Desktop").join(SHORTCUT_FILE_NAME);
            if desktop.exists() && !targets.contains(&desktop) {
                targets.push(desktop);
            }
        }

        let exe = ps_quote(&exe_path);
        let work = ps_quote(work_dir);
        let icon = ps_quote(icon_ico);

        for shortcut in targets {
            let create_if_missing = shortcut
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.eq_ignore_ascii_case("AetherDesk.lnk"))
                .unwrap_or(false)
                && shortcut
                    .parent()
                    .map(|p| p.ends_with("Programs"))
                    .unwrap_or(false);

            if !shortcut.exists() && !create_if_missing {
                continue;
            }

            let lnk = ps_quote(&shortcut);
            let script = format!(
                "$ws = New-Object -ComObject WScript.Shell; $s = $ws.CreateShortcut({lnk}); $s.TargetPath = {exe}; $s.WorkingDirectory = {work}; $s.Description = 'AetherDesk - Steam Library Manager'; $s.IconLocation = {icon} + ',0'; $s.Save();",
                lnk = lnk,
                exe = exe,
                work = work,
                icon = icon,
            );
            let _ = Command::new("powershell.exe")
                .args([
                    "-NoProfile",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-Command",
                    &script,
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }

        refresh_icon_cache();
    }

    pub fn create_shortcut(
        shortcut_path: &Path,
        exe_path: &Path,
        icon_ico: &Path,
    ) -> Result<(), String> {
        let work_dir = exe_path
            .parent()
            .ok_or_else(|| "Failed to resolve AetherDesk folder.".to_string())?;
        let lnk = ps_quote(shortcut_path);
        let exe = ps_quote(exe_path);
        let work = ps_quote(work_dir);
        let icon = ps_quote(icon_ico);
        let script = format!(
            "$ws = New-Object -ComObject WScript.Shell; $s = $ws.CreateShortcut({lnk}); $s.TargetPath = {exe}; $s.WorkingDirectory = {work}; $s.Description = '{SHORTCUT_DESCRIPTION}'; $s.IconLocation = {icon} + ',0'; $s.Save();",
        );
        let output = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                &script,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("Failed to invoke PowerShell: {e}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let detail = if stderr.is_empty() {
                format!("exit code {}", output.status)
            } else {
                stderr
            };
            crate::desk_log_error!(
                "shortcuts",
                "PowerShell shortcut creation failed for {}: {}",
                shortcut_path.display(),
                detail
            );
            return Err(format!("PowerShell failed to create shortcut: {detail}"));
        }
        if !shortcut_path.is_file() {
            crate::desk_log_error!(
                "shortcuts",
                "PowerShell exited successfully but {} was not created",
                shortcut_path.display()
            );
            return Err(format!(
                "Shortcut file was not created at {}",
                shortcut_path.display()
            ));
        }
        refresh_icon_cache();
        Ok(())
    }

    fn ps_quote(path: &Path) -> String {
        format!("'{}'", path.display().to_string().replace('\'', "''"))
    }

    fn refresh_icon_cache() {
        // Lightweight: tells Explorer to rebuild per-user icons without killing it.
        let _ = Command::new("ie4uinit.exe")
            .arg("-show")
            .creation_flags(CREATE_NO_WINDOW)
            .status();

        // SAFETY: SHChangeNotify is invoked with SHCNF_IDLIST and two null
        // pointers: the documented combination for a global association-change
        // notification. No buffer is passed, so there are no aliasing or
        // lifetime requirements.
        unsafe {
            windows_sys::Win32::UI::Shell::SHChangeNotify(
                // windows-sys 0.59: SHCNE_* is u32, SHChangeNotify.wEventId is i32
                windows_sys::Win32::UI::Shell::SHCNE_ASSOCCHANGED as i32,
                windows_sys::Win32::UI::Shell::SHCNF_IDLIST,
                std::ptr::null(),
                std::ptr::null(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::updater::desk_uninstall::InstallLocationStatus;

    #[test]
    fn helper_exe_detection_matches_updater_and_uninstaller_case_insensitively() {
        assert!(is_helper_exe_name(Path::new(r"C:\tmp\aether_updater.exe")));
        assert!(is_helper_exe_name(Path::new(
            r"C:\tmp\AETHER_UNINSTALLER.EXE"
        )));
        assert!(!is_helper_exe_name(Path::new(
            r"C:\AetherDesk\AetherDesk.exe"
        )));
    }

    #[test]
    fn shortcut_slot_allows_only_one_in_flight_creation() {
        let first = claim_shortcut_slot();
        assert!(first.is_some());
        assert!(claim_shortcut_slot().is_none());
        drop(first);
        assert!(claim_shortcut_slot().is_some());
    }

    #[test]
    fn validate_shortcut_source_rejects_helpers_and_protected_roots() {
        let valid_location = InstallLocationStatus {
            valid: true,
            install_root: r"C:\Games\AetherDesk".to_string(),
            protected_folder: None,
        };
        let protected_location = InstallLocationStatus {
            valid: false,
            install_root: r"C:\Users\Giulia\Desktop".to_string(),
            protected_folder: Some("Desktop".to_string()),
        };

        assert!(
            validate_shortcut_source(Path::new(r"C:\tmp\aether_updater.exe"), &valid_location)
                .is_err()
        );
        assert!(validate_shortcut_source(
            Path::new(r"C:\Users\Giulia\Desktop\AetherDesk.exe"),
            &protected_location
        )
        .is_err());
        assert!(validate_shortcut_source(
            Path::new(r"C:\Games\AetherDesk\AetherDesk.exe"),
            &valid_location
        )
        .is_ok());
    }
}
