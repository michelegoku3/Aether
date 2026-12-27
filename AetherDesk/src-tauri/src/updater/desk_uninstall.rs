//! Conservative portable uninstall: explicit files, never a recursive parent wipe.

use crate::core::paths::LocalAppPaths;
use crate::external_tools::manifest::{read_manifest, TOOL_MANIFEST_FILE};
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::Duration;

/// Managed tool subdirectories under `ExternalTools/`.
const MANAGED_TOOL_DIRS: &[&str] = &["ExternalTools/Steamless", "ExternalTools/UCOnline2"];

pub(crate) fn hash_file(path: &Path) -> Result<String, String> {
    crate::util::fs::sha256_file(path)
}

/// Refuses a path that is itself a link/reparse point. Ancestors are NOT
/// checked: a redirected Desktop or Documents folder (OneDrive Known Folder
/// Move) is a normal junction above a valid install, and the caller writes to
/// the canonical path it resolves to.
fn check_no_links(path: &Path) -> Result<(), String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("inspect {}: {error}", path.display())),
    };
    if crate::util::fs::is_symlink_or_reparse_point(&metadata) {
        return Err(format!("Refusing linked/reparse path {}", path.display()));
    }
    Ok(())
}

fn validate_root(
    root: &Path,
    expected_exe_hash: &str,
    protected: &[PathBuf],
) -> Result<PathBuf, String> {
    if !root.is_absolute() {
        return Err("Uninstall requires an absolute install path".into());
    }
    check_no_links(root)?;
    let root = fs::canonicalize(root).map_err(|e| format!("resolve {}: {e}", root.display()))?;
    if root.parent().is_none() || protected.iter().any(|p| p == &root) {
        return Err(format!(
            "Refusing protected uninstall root {}",
            root.display()
        ));
    }
    let exe = root.join("AetherDesk.exe");
    check_no_links(&exe)?;
    if hash_file(&exe)? != expected_exe_hash {
        return Err(format!(
            "AetherDesk.exe does not match this helper in {}",
            root.display()
        ));
    }
    Ok(root)
}

/// Result of checking whether AetherDesk runs from a dedicated folder instead
/// of a shared user folder (Desktop, Downloads, Documents, Home, AppData) or a
/// drive root.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallLocationStatus {
    pub valid: bool,
    pub install_root: String,
    pub protected_folder: Option<String>,
}

/// Strips the Windows verbatim prefix (`\\?\`) so user-facing paths stay readable.
fn strip_verbatim_prefix(path: &Path) -> String {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        text.to_string()
    }
}

/// Returns canonicalized protected user directories paired with a human label.
/// Deduplicates by canonical path while keeping the first label so redirected
/// OneDrive Desktops still report as `Desktop`.
fn protected_folders() -> Vec<(PathBuf, &'static str)> {
    let candidates = [
        ("Home", dirs::home_dir()),
        ("Desktop", dirs::desktop_dir()),
        ("Desktop", dirs::home_dir().map(|h| h.join("Desktop"))),
        ("Downloads", dirs::download_dir()),
        ("Documents", dirs::document_dir()),
        ("AppData", dirs::data_dir()),
        ("AppData", dirs::data_local_dir()),
        ("AppData", dirs::config_dir()),
    ];
    let mut folders: Vec<(PathBuf, &'static str)> = Vec::new();
    for (label, maybe_path) in candidates {
        let Some(path) = maybe_path else {
            continue;
        };
        let Ok(canonical) = fs::canonicalize(path) else {
            continue;
        };
        if !folders.iter().any(|(existing, _)| existing == &canonical) {
            folders.push((canonical, label));
        }
    }
    folders
}

pub(crate) fn check_install_location_with(
    root: &Path,
    protected: &[(PathBuf, &'static str)],
) -> InstallLocationStatus {
    let canonical = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let install_root = strip_verbatim_prefix(root);
    if canonical.parent().is_none() {
        return InstallLocationStatus {
            valid: false,
            install_root,
            protected_folder: Some("drive root".to_string()),
        };
    }
    if let Some((_, label)) = protected.iter().find(|(path, _)| path == &canonical) {
        return InstallLocationStatus {
            valid: false,
            install_root,
            protected_folder: Some((*label).to_string()),
        };
    }
    InstallLocationStatus {
        valid: true,
        install_root,
        protected_folder: None,
    }
}

pub(crate) fn check_install_location() -> InstallLocationStatus {
    check_install_location_with(
        &crate::core::paths::LocalAppPaths::install_root(),
        &protected_folders(),
    )
}

pub(crate) fn protected_install_error_message(status: &InstallLocationStatus) -> String {
    let folder = status
        .protected_folder
        .as_deref()
        .unwrap_or("a protected folder");
    format!(
        "AetherDesk is running directly from {folder} ({}). Move AetherDesk.exe (and AetherData, if present) into a folder named AetherDesk and reopen it from there. If you want a shortcut for your Desktop or anywhere else, click the Shortcut button in Settings -> Aether.",
        status.install_root
    )
}

pub(crate) fn validate_target(root: &Path) -> Result<PathBuf, String> {
    let helper = std::env::current_exe().map_err(|e| e.to_string())?;
    let protected: Vec<PathBuf> = protected_folders()
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    validate_root(root, &hash_file(&helper)?, &protected)
}

fn validate_tree(root: &Path) -> Result<(), String> {
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        check_no_links(&path)?;
        let metadata = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        if metadata.is_dir() {
            for entry in fs::read_dir(&path).map_err(|e| e.to_string())? {
                pending.push(entry.map_err(|e| e.to_string())?.path());
            }
        } else if !metadata.is_file() {
            return Err(format!("Refusing special file {}", path.display()));
        }
    }
    Ok(())
}

fn remove_verified_file(path: &Path, expected: &str) -> Result<(), String> {
    for attempt in 0..50 {
        check_no_links(path)?;
        if !path.try_exists().map_err(|e| e.to_string())? {
            return Ok(());
        }
        if hash_file(path)? != expected {
            return Err(format!("File changed before removal: {}", path.display()));
        }
        match fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied && attempt < 49 => {
                thread::sleep(Duration::from_millis(200));
            }
            Err(error) => return Err(format!("remove {}: {error}", path.display())),
        }
    }
    unreachable!("the final removal attempt returns")
}

/// Collects owned files from each on-demand external tool's `.aether-manifest.json`.
///
/// Only byte-identical files recorded by AetherDesk at install time are owned;
/// modified or unknown files remain untouched.
fn collect_installed_tool_files(root: &Path) -> Result<Vec<(PathBuf, String)>, String> {
    let mut files = Vec::new();
    let tools_root = root.join("ExternalTools");
    check_no_links(&tools_root)?;
    if !tools_root.try_exists().map_err(|e| e.to_string())? {
        return Ok(files);
    }

    for &relative_dir in MANAGED_TOOL_DIRS {
        let tool_dir = root.join(relative_dir);
        check_no_links(&tool_dir)?;
        if !tool_dir.try_exists().map_err(|e| e.to_string())? {
            continue;
        }
        let manifest_path = tool_dir.join(TOOL_MANIFEST_FILE);
        check_no_links(&manifest_path)?;
        let Some(manifest) = read_manifest(&tool_dir)? else {
            continue;
        };
        for entry in manifest.files {
            let path = tool_dir.join(&entry.path);
            for ancestor in path.ancestors().take_while(|p| *p != tool_dir) {
                check_no_links(ancestor)?;
            }
            if path.try_exists().map_err(|e| e.to_string())? && hash_file(&path)? == entry.sha256 {
                files.push((path, entry.sha256));
            }
        }
        files.push((manifest_path.clone(), hash_file(&manifest_path)?));
    }

    Ok(files)
}

fn remove_owned_files(root: &Path, delete_user_data: bool, exe_hash: &str) -> Result<(), String> {
    let mut files = collect_installed_tool_files(root)?;
    // Check the full opted-in data tree before any removal. Kept data is never moved.
    let data = root.join("AetherData");
    check_no_links(&data)?;
    if data.try_exists().map_err(|e| e.to_string())? {
        validate_tree(&data)?;
    }
    if delete_user_data && data.exists() {
        check_no_links(&data)?;
        fs::remove_dir_all(&data).map_err(|e| format!("remove {}: {e}", data.display()))?;
    }
    files.push((root.join("AetherDesk.exe"), exe_hash.to_string()));
    let mut directories = BTreeSet::new();
    for (path, expected) in files {
        remove_verified_file(&path, &expected)?;
        for parent in path.ancestors().skip(1).take_while(|p| *p != root) {
            directories.insert(parent.to_path_buf());
        }
    }
    let mut directories: Vec<_> = directories.into_iter().collect();
    directories.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    directories.push(root.to_path_buf());
    for directory in directories {
        check_no_links(&directory)?;
        match fs::remove_dir(&directory) {
            Ok(()) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                ) => {}
            Err(error) => return Err(format!("remove empty {}: {error}", directory.display())),
        }
    }
    Ok(())
}

pub(super) fn uninstall(root: &Path, delete_user_data: bool) -> Result<(), String> {
    let root = validate_target(root)?;
    let helper = std::env::current_exe().map_err(|e| e.to_string())?;
    remove_owned_files(&root, delete_user_data, &hash_file(&helper)?)
}

// ---------------------------------------------------------------------------
// Portable self-uninstall
// ---------------------------------------------------------------------------
//
// Same constraint as the updater: a running `.exe` cannot delete its own
// directory on Windows. We stage a copy of the binary in the *system* temp
// folder (never inside install_root / AetherData — both may be deleted) and
// launch it with `--uninstall-desk` to remove only verified application files.
// Unknown files and kept AetherData stay in place. The install root is removed
// only when empty; neither Rust nor a shell recursively removes the parent.

const UNINSTALL_HELPER_NAME: &str = "aether_uninstaller.exe";

fn create_unique_uninstall_helper_path() -> Result<PathBuf, String> {
    let base = std::env::temp_dir();
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    for attempt in 0..16u32 {
        let dir = base.join(format!("aether-uninstall-{pid}-{nanos}-{attempt}"));
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir.join(UNINSTALL_HELPER_NAME)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(format!(
                    "Failed to create isolated uninstaller temp dir: {e}"
                ))
            }
        }
    }
    Err("Failed to allocate unique uninstaller temp dir".to_string())
}

/// Stages and launches the external uninstaller helper.
///
/// The caller **must** hard-exit the running instance afterwards so the install
/// folder (and `AetherDesk.exe`) become deletable.
///
/// - `delete_user_data = true`  → also remove the verified AetherData subtree
/// - `delete_user_data = false` → leave AetherData in place
///
/// Unknown/modified files are retained for manual review.
pub fn schedule_uninstall(delete_user_data: bool) -> Result<(), String> {
    let current_exe =
        std::env::current_exe().map_err(|e| format!("Failed to resolve current exe: {e}"))?;
    let install_root = validate_target(&LocalAppPaths::install_root())?;
    let helper = create_unique_uninstall_helper_path()?;
    let expected_sha256 = crate::util::fs::sha256_file(&current_exe)?;
    fs::copy(&current_exe, &helper)
        .map_err(|e| format!("Failed to stage uninstaller helper: {e}"))?;
    if let Err(error) = crate::updater::github::verify_file_sha256(
        &helper,
        Some(&expected_sha256),
        "uninstall_helper",
    ) {
        let _ = fs::remove_file(&helper);
        return Err(error);
    }

    let mut cmd = Command::new(&helper);
    // Run from system temp so the helper's cwd cannot lock install_root.
    if let Some(temp_parent) = helper.parent() {
        cmd.current_dir(temp_parent);
    }
    cmd.arg("--uninstall-desk")
        .arg(install_root.to_string_lossy().as_ref());
    if delete_user_data {
        cmd.arg("--delete-user-data");
    } else {
        cmd.arg("--keep-user-data");
    }

    // Detach helper so it survives the hard exit of the parent process.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;
        const DETACHED_PROCESS: u32 = 0x00000008;
        cmd.creation_flags(
            CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS | crate::util::process::CREATE_NO_WINDOW,
        );
    }

    cmd.spawn()
        .map_err(|e| format!("Failed to launch uninstaller helper: {e}"))?;

    crate::desk_log_info!(
        "lifecycle",
        "Scheduled portable uninstall (delete_user_data={}, install_root={})",
        delete_user_data,
        install_root.display()
    );
    Ok(())
}

/// Runs as the external `--uninstall-desk` helper (from system temp).
// Headless CLI uninstall mode reports errors to stderr.
#[allow(clippy::print_stderr)]
pub fn run_uninstall(install_root: &Path, delete_user_data: bool) -> i32 {
    // Validate even direct CLI invocations before any side effects.
    let install_root = match validate_target(install_root) {
        Ok(root) => root,
        Err(error) => {
            eprintln!("[AetherDesk] refusing uninstall: {error}");
            return 1;
        }
    };
    thread::sleep(Duration::from_millis(800));
    if let Err(error) = uninstall(&install_root, delete_user_data) {
        eprintln!("[AetherDesk] uninstall incomplete: {error}");
        return 1;
    }
    if let Err(error) = restore_default_icon_after_uninstall() {
        eprintln!("[AetherDesk] failed to restore default shell icon: {error}");
    }
    eprintln!(
        "[AetherDesk] verified app files removed; retained files/data stay in {}",
        install_root.display()
    );
    schedule_helper_self_delete();
    0
}

/// Keep the official shortcut icon in a durable app-specific cache. Never
/// write into the install root or retained user-data paths during uninstall.
fn restore_default_icon_after_uninstall() -> Result<(), String> {
    let cache = dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("AetherDesk");
    fs::create_dir_all(&cache).map_err(|e| format!("Failed to create icon cache folder: {e}"))?;
    let dest = cache.join("shell.ico");
    fs::write(&dest, crate::core::custom_css::DEFAULT_AETHER_ICON)
        .map_err(|e| format!("Failed to write default shell.ico: {e}"))?;
    crate::core::shell_shortcuts::sync_windows_shortcuts(&dest);
    Ok(())
}

/// Best-effort delayed self-delete of the helper sitting in its isolated temp dir.
fn schedule_helper_self_delete() {
    let Ok(helper) = std::env::current_exe() else {
        return;
    };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // Pass paths via environment variables so cmd.exe expands them without
        // shell-escaping hazards from spaces, ampersands, or carets.
        // ping ≈ 3s delay without needing timeout.exe / PowerShell policies.
        let mut cmd = Command::new("cmd");
        cmd.env("AETHER_SELF_DEL_EXE", &helper);
        let cmdline = if let Some(parent) = helper.parent() {
            cmd.env("AETHER_SELF_DEL_DIR", parent);
            "ping 127.0.0.1 -n 4 > nul & del /F /Q \"%AETHER_SELF_DEL_EXE%\" & rd /Q \"%AETHER_SELF_DEL_DIR%\""
        } else {
            "ping 127.0.0.1 -n 4 > nul & del /F /Q \"%AETHER_SELF_DEL_EXE%\""
        };
        let _ = cmd
            .args(["/C", cmdline])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = fs::remove_file(&helper);
        if let Some(parent) = helper.parent() {
            let _ = fs::remove_dir(parent);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external_tools::manifest::{build_manifest_for_dir, write_manifest};
    use tempfile::TempDir;

    fn installation() -> (TempDir, PathBuf, String) {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("mixed");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("AetherDesk.exe"), b"owned executable").unwrap();
        fs::write(root.join("sentinel.txt"), b"unrelated").unwrap();
        fs::create_dir_all(root.join("AetherData/config")).unwrap();
        fs::write(root.join("AetherData/config/sentinel.txt"), b"user data").unwrap();
        let hash = hash_file(&root.join("AetherDesk.exe")).unwrap();
        (temp, root, hash)
    }

    #[test]
    fn uninstall_keeps_unrelated_files_and_retained_data_in_place() {
        let (_temp, root, hash) = installation();
        let root = validate_root(&root, &hash, &[]).unwrap();
        remove_owned_files(&root, false, &hash).unwrap();
        assert!(!root.join("AetherDesk.exe").exists());
        assert_eq!(fs::read(root.join("sentinel.txt")).unwrap(), b"unrelated");
        assert_eq!(
            fs::read(root.join("AetherData/config/sentinel.txt")).unwrap(),
            b"user data"
        );
    }

    #[test]
    fn uninstall_deletes_opted_in_data_but_not_unrelated_files() {
        let (_temp, root, hash) = installation();
        let root = validate_root(&root, &hash, &[]).unwrap();
        remove_owned_files(&root, true, &hash).unwrap();
        assert!(!root.join("AetherData").exists());
        assert!(!root.join("AetherDesk.exe").exists());
        assert_eq!(fs::read(root.join("sentinel.txt")).unwrap(), b"unrelated");
    }

    #[test]
    fn modified_tool_is_not_owned_and_is_kept() {
        let (_temp, root, hash) = installation();
        let tool_dir = root.join("ExternalTools/UCOnline2");
        fs::create_dir_all(&tool_dir).unwrap();
        let version = tool_dir.join("VERSION");
        fs::write(&version, b"v1.19.8\n").unwrap();
        let manifest = build_manifest_for_dir("uco2", "v1.19.8", &tool_dir).unwrap();
        write_manifest(&tool_dir, &manifest).unwrap();

        // User modifies VERSION after install: uninstall must leave it intact.
        fs::write(&version, b"unrelated modified file").unwrap();
        remove_owned_files(&root, false, &hash).unwrap();
        assert_eq!(fs::read(version).unwrap(), b"unrelated modified file");
    }

    #[test]
    fn protected_and_mismatched_roots_are_rejected_before_removal() {
        let (_temp, root, hash) = installation();
        let root = fs::canonicalize(root).unwrap();
        assert!(validate_root(&root, &hash, std::slice::from_ref(&root)).is_err());
        assert!(validate_root(&root, "different executable", &[]).is_err());
        assert_eq!(fs::read(root.join("sentinel.txt")).unwrap(), b"unrelated");
        assert!(root.join("AetherDesk.exe").is_file());
    }

    #[test]
    fn unchanged_manifest_tool_is_removed_and_empty_install_directory_is_removed() {
        let (_temp, root, hash) = installation();
        fs::remove_file(root.join("sentinel.txt")).unwrap();
        let tool_dir = root.join("ExternalTools/UCOnline2");
        fs::create_dir_all(tool_dir.join("x64")).unwrap();
        fs::write(tool_dir.join("VERSION"), b"v1.19.8\n").unwrap();
        fs::write(tool_dir.join("x64/steam_api64.dll"), b"dll-bytes").unwrap();
        let manifest = build_manifest_for_dir("uco2", "v1.19.8", &tool_dir).unwrap();
        write_manifest(&tool_dir, &manifest).unwrap();

        remove_owned_files(&root, true, &hash).unwrap();
        assert!(!root.exists());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn linked_data_aborts_without_touching_external_sentinels() {
        let (_temp, root, hash) = installation();
        fs::remove_dir_all(root.join("AetherData")).unwrap();
        let outside = root.parent().unwrap().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("sentinel.txt"), b"outside").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, root.join("AetherData")).unwrap();
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(root.join("AetherData"))
            .arg(&outside)
            .status()
            .unwrap()
            .success());
        assert!(remove_owned_files(&root, true, &hash).is_err());
        assert!(root.join("AetherDesk.exe").is_file());
        assert_eq!(fs::read(outside.join("sentinel.txt")).unwrap(), b"outside");
    }

    #[test]
    fn check_install_location_accepts_dedicated_folder_and_strips_verbatim_prefix() {
        let (_temp, root, _hash) = installation();
        let canonical = fs::canonicalize(&root).unwrap();
        let protected = vec![(root.parent().unwrap().to_path_buf(), "Desktop")];

        let status = check_install_location_with(&canonical, &protected);

        assert!(status.valid);
        assert_eq!(status.protected_folder, None);
        assert!(!status.install_root.starts_with(r"\\?\"));
    }

    #[test]
    fn check_install_location_rejects_protected_folder_with_label() {
        let (_temp, root, _hash) = installation();
        let canonical = fs::canonicalize(&root).unwrap();
        let protected = vec![(canonical.clone(), "Desktop")];

        let status = check_install_location_with(&canonical, &protected);

        assert!(!status.valid);
        assert_eq!(status.protected_folder.as_deref(), Some("Desktop"));
        assert!(!status.install_root.starts_with(r"\\?\"));
    }

    #[test]
    fn check_install_location_rejects_drive_root() {
        #[cfg(windows)]
        let drive_root = PathBuf::from(r"C:\");
        #[cfg(not(windows))]
        let drive_root = PathBuf::from("/");

        let status = check_install_location_with(&drive_root, &[]);

        assert!(!status.valid);
        assert_eq!(status.protected_folder.as_deref(), Some("drive root"));
    }

    #[test]
    fn protected_install_error_message_guides_user_clearly() {
        let status = InstallLocationStatus {
            valid: false,
            install_root: r"C:\Users\Giulia\Desktop".to_string(),
            protected_folder: Some("Desktop".to_string()),
        };

        let message = protected_install_error_message(&status);

        assert!(message.contains("Desktop"), "{message}");
        assert!(message.contains(r"C:\Users\Giulia\Desktop"), "{message}");
        assert!(message.contains("AetherDesk.exe"), "{message}");
        assert!(message.contains("Shortcut"), "{message}");
        assert!(message.contains("Settings"), "{message}");
    }
}
