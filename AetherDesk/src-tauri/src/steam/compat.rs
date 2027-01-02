use crate::manifest::package::ManifestPackageFile;
use crate::manifest::resolver::depotcache_commit_gate;
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Third-party scripts in `Steam/config/stplug-in` that conflict with AetherDLL
/// by overriding global Lua bindings (e.g. `setManifestid`) ahead of `<appid>.lua`.
/// Kept in sync with `AetherDLL/AetherCore/scripting/ConflictingScripts.h`.
pub const CONFLICTING_PLUGIN_SCRIPTS: &[&str] = &["00_letupdate_override.lua"];

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ConflictingScriptCleanupReport {
    pub removed: usize,
    pub failed: usize,
    pub removed_files: Vec<String>,
}

/// Returns true when `file_name` matches a known conflicting third-party plugin
/// script (ASCII case-insensitive).
pub fn is_conflicting_plugin_script(file_name: &str) -> bool {
    if file_name.is_empty() {
        return false;
    }
    CONFLICTING_PLUGIN_SCRIPTS
        .iter()
        .any(|candidate| file_name.eq_ignore_ascii_case(candidate))
}

/// Best-effort removal of known conflicting third-party scripts from
/// `<steam_path>/config/stplug-in`. Safe against concurrent deletion races with
/// AetherDLL (`NotFound` is ignored), read-only attributes (cleared once before
/// retrying), and directories sharing a matching name.
pub fn cleanup_conflicting_plugin_scripts(
    steam_path: &Path,
    trigger: &str,
) -> ConflictingScriptCleanupReport {
    let mut report = ConflictingScriptCleanupReport::default();
    if steam_path.as_os_str().is_empty() {
        return report;
    }
    let plugin_dir = steam_path.join("config").join("stplug-in");
    let entries = match fs::read_dir(&plugin_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return report,
        Err(error) => {
            crate::desk_log_debug!(
                "steam",
                "Could not scan stplug-in for conflicting scripts ({}): {} ({})",
                trigger,
                plugin_dir.display(),
                error
            );
            return report;
        }
    };

    let targets: Vec<(PathBuf, String)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_conflicting_plugin_script(&name) {
                Some((entry.path(), name))
            } else {
                None
            }
        })
        .collect();

    for (path, name) in targets {
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => {
                crate::desk_log_warn!(
                    "steam",
                    "Skipped directory matching conflicting plugin script name ({}): {}",
                    trigger,
                    path.display()
                );
                continue;
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                crate::desk_log_debug!(
                    "steam",
                    "Conflicting plugin script already removed concurrently ({}): {}",
                    trigger,
                    path.display()
                );
                continue;
            }
            Err(error) => {
                crate::desk_log_warn!(
                    "steam",
                    "Failed to inspect conflicting plugin script ({}): {} ({})",
                    trigger,
                    path.display(),
                    error
                );
                report.failed += 1;
                continue;
            }
            Ok(_) => {}
        }

        let remove_result = match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                if let Ok(meta) = fs::metadata(&path) {
                    let mut perms = meta.permissions();
                    if perms.readonly() {
                        #[allow(clippy::permissions_set_readonly_false)]
                        perms.set_readonly(false);
                        let _ = fs::set_permissions(&path, perms);
                    }
                }
                fs::remove_file(&path)
            }
            Err(error) => Err(error),
        };

        match remove_result {
            Ok(()) => {
                crate::desk_log_warn!(
                    "steam",
                    "Removed conflicting third-party plugin script ({}): {}",
                    trigger,
                    path.display()
                );
                report.removed += 1;
                report.removed_files.push(name);
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                crate::desk_log_debug!(
                    "steam",
                    "Conflicting plugin script already removed concurrently ({}): {}",
                    trigger,
                    path.display()
                );
            }
            Err(error) => {
                crate::desk_log_warn!(
                    "steam",
                    "Failed to remove conflicting third-party plugin script ({}): {} ({})",
                    trigger,
                    path.display(),
                    error
                );
                report.failed += 1;
            }
        }
    }

    report
}

#[derive(Clone)]
pub struct SteamCompat {
    steam_path: PathBuf,
}

impl SteamCompat {
    pub fn new(steam_path: &str) -> Self {
        // Normalize at the boundary so quoted/padded-but-valid paths work.
        Self {
            steam_path: PathBuf::from(crate::steam::resolve::normalize_steam_path(steam_path)),
        }
    }

    /// Validated installation root. Every mutating operation resolves through
    /// here first: a typo'd path fails with an actionable error instead of
    /// scattering `config/stplug-in` or `depotcache` folders at wrong locations.
    fn validated_root(&self) -> Result<PathBuf, String> {
        let raw = self.steam_path.to_string_lossy();
        crate::steam::resolve::resolve_steam_path(&raw).map_err(|error| error.message(&raw))
    }

    /// Returns the path to Steam's main plugin directory
    pub fn get_plugin_dir(&self) -> PathBuf {
        self.steam_path.join("config").join("stplug-in")
    }

    /// Returns the path to Steam's main depotcache directory (where manifests live)
    pub fn get_depotcache_dir(&self) -> PathBuf {
        self.steam_path.join("depotcache")
    }

    #[cfg(test)]
    pub fn read_lua_config(&self, app_id: u32) -> Result<String, String> {
        let path = self
            .validated_root()?
            .join("config")
            .join("stplug-in")
            .join(format!("{}.lua", app_id));
        fs::read_to_string(&path)
            .map_err(|e| format!("Failed to read plugin Lua {}: {}", path.display(), e))
    }

    /// Atomically writes a batch of Steam depot `.manifest` files to
    /// `Steam/depotcache` with pre-rename verification and rollback on failure.
    pub fn install_manifest_files(
        &self,
        manifests: &[ManifestPackageFile],
    ) -> Result<usize, String> {
        if manifests.is_empty() {
            return Ok(0);
        }
        let _install_guard = depotcache_commit_gate()
            .lock()
            .map_err(|_| "Manifest installation scheduler is unavailable".to_string())?;

        let depotcache_dir = self.validated_root()?.join("depotcache");
        fs::create_dir_all(&depotcache_dir)
            .map_err(|e| format!("Failed to create depotcache directory: {}", e))?;

        // Validate every entry up front so an invalid or empty manifest never
        // leaves earlier entries partially committed.
        let mut files: BTreeMap<String, &[u8]> = BTreeMap::new();
        for manifest in manifests {
            let Some(file_name) = Path::new(&manifest.file_name)
                .file_name()
                .and_then(|name| name.to_str())
            else {
                continue;
            };
            if !file_name.to_ascii_lowercase().ends_with(".manifest") {
                continue;
            }
            if manifest.bytes.is_empty() {
                return Err(format!("Refusing to install empty manifest {}", file_name));
            }
            if let Some(previous) = files.insert(file_name.to_string(), manifest.bytes.as_slice()) {
                if previous != manifest.bytes.as_slice() {
                    return Err(format!(
                        "Manifest batch contains conflicting copies of {}",
                        file_name
                    ));
                }
            }
        }
        if files.is_empty() {
            return Ok(0);
        }

        let pid = std::process::id();
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let mut staged: Vec<(PathBuf, PathBuf, usize)> = Vec::with_capacity(files.len());
        for (index, (file_name, bytes)) in files.iter().enumerate() {
            let target_path = depotcache_dir.join(file_name);
            let temp_path = depotcache_dir.join(format!(".{pid}.{nonce}.{index}.manifest.tmp"));
            if let Err(e) = fs::write(&temp_path, bytes) {
                let _ = fs::remove_file(&temp_path);
                for (_, path, _) in &staged {
                    let _ = fs::remove_file(path);
                }
                return Err(format!(
                    "Failed to stage temporary manifest {}: {}",
                    file_name, e
                ));
            }
            let staged_len = fs::metadata(&temp_path).map(|m| m.len()).unwrap_or(0);
            if staged_len != bytes.len() as u64 {
                let _ = fs::remove_file(&temp_path);
                for (_, path, _) in &staged {
                    let _ = fs::remove_file(path);
                }
                return Err(format!(
                    "Staged manifest {} failed pre-rename verification (expected {} bytes, found {})",
                    file_name,
                    bytes.len(),
                    staged_len
                ));
            }
            staged.push((target_path, temp_path, bytes.len()));
        }

        let old_files: Vec<(PathBuf, Option<Vec<u8>>)> = staged
            .iter()
            .map(|(target, _, _)| (target.clone(), fs::read(target).ok()))
            .collect();
        let mut committed: Vec<PathBuf> = Vec::new();
        macro_rules! rollback_batch {
            ($error:expr) => {{
                crate::desk_log_warn!(
                    "steam",
                    "Rolling back manifest batch install committed={} reason={}",
                    committed.len(),
                    $error
                );
                for target in &committed {
                    let _ = fs::remove_file(target);
                }
                for (target, previous) in &old_files {
                    if let Some(bytes) = previous {
                        let _ = fs::write(target, bytes);
                    }
                }
                for (_, temporary, _) in &staged {
                    let _ = fs::remove_file(temporary);
                }
                return Err($error);
            }};
        }

        for (target_path, temp_path, expected_len) in &staged {
            if let Err(e) = fs::rename(temp_path, target_path) {
                rollback_batch!(format!(
                    "Failed to install manifest {}: {}",
                    target_path.display(),
                    e
                ));
            }
            committed.push(target_path.clone());
            let installed_len = match fs::metadata(target_path) {
                Ok(meta) => meta.len(),
                Err(e) => rollback_batch!(format!(
                    "Failed to verify installed manifest {}: {}",
                    target_path.display(),
                    e
                )),
            };
            if installed_len != *expected_len as u64 {
                rollback_batch!(format!(
                    "Installed manifest {} is incomplete (expected {} bytes, found {})",
                    target_path.display(),
                    expected_len,
                    installed_len
                ));
            }
        }

        crate::desk_log_info!(
            "steam",
            "Installed {} manifest file(s) atomically into Steam depotcache ({})",
            staged.len(),
            depotcache_dir.display()
        );
        Ok(staged.len())
    }

    /// Commits a complete Hubcap package as one guarded filesystem
    /// transaction. Every file is staged beside its final target, verified,
    /// and then atomically renamed; if any commit or post-commit check fails,
    /// the previous Lua/manifests are restored. This prevents a new Lua from
    /// ever being left pointing at a partially published manifest set.
    pub fn install_lua_and_manifest_files(
        &self,
        app_id: u32,
        lua_content: &str,
        manifests: &[ManifestPackageFile],
    ) -> Result<usize, String> {
        if lua_content.trim().is_empty() {
            return Err("Refusing to install an empty Lua package".to_string());
        }
        // Syntax gate only: it is conservative and catches a body the DLL's Lua
        // VM would reject, which otherwise publishes cleanly and shows up later
        // as a game with no depots. Pin-level validation stays where it is
        // (reading an installed file) so a package that installs today keeps
        // installing.
        crate::manifest::pins::LuaManifestPins::validate_syntax(lua_content)
            .map_err(|error| format!("Refusing to install a malformed Lua package: {error}"))?;
        let _install_guard = depotcache_commit_gate()
            .lock()
            .map_err(|_| "Manifest installation scheduler is unavailable".to_string())?;
        let root = self.validated_root()?;
        let plugin_dir = root.join("config").join("stplug-in");
        let depotcache_dir = root.join("depotcache");
        fs::create_dir_all(&plugin_dir)
            .map_err(|error| format!("Failed to create plugin directory: {error}"))?;
        fs::create_dir_all(&depotcache_dir)
            .map_err(|error| format!("Failed to create depotcache directory: {error}"))?;

        // Normalize and validate the package before touching an existing file.
        let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        for manifest in manifests {
            let Some(name) = Path::new(&manifest.file_name)
                .file_name()
                .and_then(|value| value.to_str())
            else {
                return Err("Hubcap package contains an invalid manifest filename".to_string());
            };
            if !name.to_ascii_lowercase().ends_with(".manifest") {
                return Err(format!(
                    "Hubcap package contains a non-manifest file: {name}"
                ));
            }
            if manifest.bytes.is_empty() {
                return Err(format!("Refusing to install empty manifest {name}"));
            }
            if let Some(previous) = files.insert(name.to_string(), manifest.bytes.clone()) {
                if previous != manifest.bytes {
                    return Err(format!(
                        "Hubcap package contains conflicting copies of {name}"
                    ));
                }
            }
        }

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let lua_target = plugin_dir.join(format!("{app_id}.lua"));
        let lua_temp = plugin_dir.join(format!(".{app_id}.{nonce}.lua.tmp"));
        fs::write(&lua_temp, lua_content)
            .map_err(|error| format!("Failed to stage plugin Lua: {error}"))?;

        let mut staged: Vec<(PathBuf, PathBuf)> = Vec::new();
        for (index, (name, bytes)) in files.iter().enumerate() {
            let target = depotcache_dir.join(name);
            let temporary = depotcache_dir.join(format!(".{app_id}.{nonce}.{index}.manifest.tmp"));
            if let Err(error) = fs::write(&temporary, bytes) {
                let _ = fs::remove_file(&lua_temp);
                for (_, path) in &staged {
                    let _ = fs::remove_file(path);
                }
                return Err(format!("Failed to stage manifest {name}: {error}"));
            }
            staged.push((target, temporary));
        }

        let mut old_files: Vec<(PathBuf, Option<Vec<u8>>)> = Vec::with_capacity(staged.len() + 1);
        old_files.push((lua_target.clone(), fs::read(&lua_target).ok()));
        for (target, _) in &staged {
            old_files.push((target.clone(), fs::read(target).ok()));
        }
        let mut committed: Vec<PathBuf> = Vec::new();
        macro_rules! rollback {
            ($error:expr) => {{
                crate::desk_log_warn!(
                    "steam",
                    "Rolling back package install app_id={} committed={} reason={}",
                    app_id,
                    committed.len(),
                    $error
                );
                for target in &committed {
                    let _ = fs::remove_file(target);
                }
                for (target, previous) in &old_files {
                    if let Some(bytes) = previous {
                        let _ = fs::write(target, bytes);
                    }
                }
                let _ = fs::remove_file(&lua_temp);
                for (_, temporary) in &staged {
                    let _ = fs::remove_file(temporary);
                }
                return Err($error);
            }};
        }

        // Verify staged files BEFORE replacing any existing target on disk.
        let staged_lua_len = fs::metadata(&lua_temp).map(|m| m.len()).unwrap_or(0);
        if staged_lua_len != lua_content.len() as u64 {
            rollback!(format!(
                "Staged plugin Lua failed pre-rename verification (expected {} bytes, found {})",
                lua_content.len(),
                staged_lua_len
            ));
        }
        for (target, temporary) in &staged {
            let expected = files
                .get(
                    target
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or_default(),
                )
                .map(Vec::len)
                .unwrap_or(0);
            let actual = fs::metadata(temporary)
                .map(|metadata| metadata.len())
                .unwrap_or(0);
            if expected == 0 || actual != expected as u64 {
                rollback!(format!(
                    "Staged manifest {} failed pre-rename verification",
                    target.display()
                ));
            }
        }

        // Commit order matters: MANIFESTS FIRST, LUA LAST (§3). Rename directly
        // over existing targets (atomic replace on Windows and POSIX) so a
        // crash can never leave targets deleted before their replacements land.
        for (target, temporary) in &staged {
            if let Err(error) = fs::rename(temporary, target) {
                rollback!(format!(
                    "Failed to commit manifest {}: {error}",
                    target.display()
                ));
            }
            committed.push(target.clone());
        }
        for (target, _) in &staged {
            let expected = files
                .get(
                    target
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or_default(),
                )
                .map(Vec::len)
                .unwrap_or(0);
            let actual = fs::metadata(target)
                .map(|metadata| metadata.len())
                .unwrap_or(0);
            if expected == 0 || actual != expected as u64 {
                rollback!(format!(
                    "Committed manifest {} failed verification",
                    target.display()
                ));
            }
        }

        if let Err(error) = fs::rename(&lua_temp, &lua_target) {
            rollback!(format!("Failed to commit plugin Lua: {error}"));
        }
        committed.push(lua_target.clone());
        let installed_lua = match fs::read_to_string(&lua_target) {
            Ok(content) => content,
            Err(error) => rollback!(format!("Failed to verify committed Lua: {error}")),
        };
        if installed_lua != lua_content {
            rollback!("Committed Lua differs from the downloaded package".to_string());
        }

        if old_files[0].1.is_some() {
            if let Ok(backup) = crate::core::backup::GameBackup::for_app(app_id) {
                let _ = backup
                    .store_history_version(app_id, &old_files[0].1.clone().unwrap_or_default());
            }
        }
        crate::desk_log_info!(
            "steam",
            "Atomically installed package app_id={} lua=true manifests={}",
            app_id,
            staged.len()
        );
        Ok(staged.len())
    }

    /// Removes leftover `steamapps/downloading/<app_id>` state across every
    /// library folder. Failed Steam downloads leave dirty partial chunks
    /// there; when Aether then commits a fresh Lua (the DLL hot-reload trigger
    /// that makes Steam reconcile at once), Steam would RESUME that dirty
    /// state instead of starting clean — the stalled-download/phantom-size
    /// symptom. Best-effort by design: failures are logged, never fatal, and
    /// the folders are Steam-managed scratch space that Steam recreates.
    pub fn clear_residual_download_state(&self, app_id: u32) {
        let scanner = crate::steam::library::SteamLibraryScanner::new(self.steam_path.clone());
        for library in scanner.discover_library_paths() {
            let residual = library
                .join("steamapps")
                .join("downloading")
                .join(app_id.to_string());
            if !residual.exists() {
                continue;
            }
            match fs::remove_dir_all(&residual) {
                Ok(()) => crate::desk_log_info!(
                    "steam",
                    "Cleared residual download state {}",
                    residual.display()
                ),
                Err(error) => crate::desk_log_warn!(
                    "steam",
                    "Could not clear residual download state {}: {}",
                    residual.display(),
                    error
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_steam_root() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("temp steam dir");
        fs::write(dir.path().join("steam.exe"), b"fake-steam").expect("steam.exe");
        dir
    }

    #[test]
    fn install_manifest_files_rejects_empty_entry_without_partial_commit() {
        let steam = fake_steam_root();
        let compat = SteamCompat::new(&steam.path().display().to_string());
        let manifests = vec![
            ManifestPackageFile {
                file_name: "111_1001.manifest".to_string(),
                bytes: b"manifest-one".to_vec(),
            },
            ManifestPackageFile {
                file_name: "222_2002.manifest".to_string(),
                bytes: Vec::new(),
            },
        ];

        let err = compat
            .install_manifest_files(&manifests)
            .expect_err("empty manifest in batch must fail");
        assert!(err.contains("empty"), "unexpected error: {err}");
        assert!(
            !steam
                .path()
                .join("depotcache")
                .join("111_1001.manifest")
                .exists(),
            "first manifest must not remain partially committed when a later entry fails"
        );
    }

    #[test]
    fn install_lua_and_manifest_files_replaces_atomically_and_leaves_no_temps() {
        let steam = fake_steam_root();
        let compat = SteamCompat::new(&steam.path().display().to_string());
        let lua_v1 = "addappid(100)\nsetManifestid(101, \"1001\")\n";
        let manifests_v1 = vec![ManifestPackageFile {
            file_name: "101_1001.manifest".to_string(),
            bytes: b"v1-bytes".to_vec(),
        }];

        let count = compat
            .install_lua_and_manifest_files(100, lua_v1, &manifests_v1)
            .expect("v1 install succeeds");
        assert_eq!(count, 1);

        // Malformed v2 Lua must leave v1 completely intact.
        let bad_lua = "addappid(100\n";
        compat
            .install_lua_and_manifest_files(100, bad_lua, &manifests_v1)
            .expect_err("malformed lua must fail");
        assert_eq!(compat.read_lua_config(100).expect("v1 lua intact"), lua_v1);

        // Valid v2 replaces v1 in place without leaving temp files behind.
        let lua_v2 = "addappid(100)\nsetManifestid(101, \"1001\")\n-- updated\n";
        let manifests_v2 = vec![ManifestPackageFile {
            file_name: "101_1001.manifest".to_string(),
            bytes: b"v2-bytes-longer".to_vec(),
        }];
        compat
            .install_lua_and_manifest_files(100, lua_v2, &manifests_v2)
            .expect("v2 replace succeeds");
        assert_eq!(
            compat.read_lua_config(100).expect("v2 lua installed"),
            lua_v2
        );
        assert_eq!(
            fs::read(steam.path().join("depotcache").join("101_1001.manifest"))
                .expect("v2 manifest installed"),
            b"v2-bytes-longer"
        );
        let leftover_tmps = fs::read_dir(steam.path().join("depotcache"))
            .expect("read depotcache")
            .filter_map(Result::ok)
            .any(|e| e.file_name().to_string_lossy().ends_with(".tmp"));
        assert!(!leftover_tmps, "no .tmp staging files should remain");
    }
}
