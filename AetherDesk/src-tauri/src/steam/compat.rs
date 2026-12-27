use crate::manifest::package::ManifestPackageFile;
use crate::manifest::resolver::depotcache_commit_gate;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone)]
pub struct SteamCompat {
    steam_path: PathBuf,
}

type PreviousFileSnapshot = (PathBuf, Option<Vec<u8>>);

struct StagedFileEntry<'a> {
    target: PathBuf,
    temp: PathBuf,
    bytes: &'a [u8],
    verify_exact_bytes: bool,
    label: String,
}

fn normalize_manifest_batch<'a>(
    manifests: &'a [ManifestPackageFile],
    strict_filenames: bool,
) -> Result<BTreeMap<String, &'a [u8]>, String> {
    let mut files: BTreeMap<String, &'a [u8]> = BTreeMap::new();
    for manifest in manifests {
        let Some(file_name) = Path::new(&manifest.file_name)
            .file_name()
            .and_then(|name| name.to_str())
        else {
            if strict_filenames {
                return Err("Hubcap package contains an invalid manifest filename".to_string());
            }
            continue;
        };
        if !file_name.to_ascii_lowercase().ends_with(".manifest") {
            if strict_filenames {
                return Err(format!(
                    "Hubcap package contains a non-manifest file: {file_name}"
                ));
            }
            continue;
        }
        if manifest.bytes.is_empty() {
            return Err(format!("Refusing to install empty manifest {file_name}"));
        }
        if let Some(previous) = files.insert(file_name.to_string(), manifest.bytes.as_slice()) {
            if previous != manifest.bytes.as_slice() {
                let prefix = if strict_filenames {
                    "Hubcap package"
                } else {
                    "Manifest batch"
                };
                return Err(format!(
                    "{prefix} contains conflicting copies of {file_name}"
                ));
            }
        }
    }
    Ok(files)
}

fn rollback_staged_files(
    log_context: &str,
    committed: &[PathBuf],
    old_files: &[PreviousFileSnapshot],
    staged: &[StagedFileEntry<'_>],
    error: &str,
) {
    crate::desk_log_warn!(
        "steam",
        "Rolling back {log_context} committed={} reason={error}",
        committed.len()
    );
    for target in committed {
        let _ = fs::remove_file(target);
    }
    for (target, previous) in old_files {
        if let Some(bytes) = previous {
            let _ = fs::write(target, bytes);
        }
    }
    for entry in staged {
        let _ = fs::remove_file(&entry.temp);
    }
}

fn commit_staged_files(
    log_context: &str,
    staged: &[StagedFileEntry<'_>],
) -> Result<Vec<PreviousFileSnapshot>, String> {
    for (index, entry) in staged.iter().enumerate() {
        if let Err(e) = fs::write(&entry.temp, entry.bytes) {
            for prev in &staged[..=index] {
                let _ = fs::remove_file(&prev.temp);
            }
            return Err(format!("Failed to stage {}: {e}", entry.label));
        }
    }

    let old_files: Vec<PreviousFileSnapshot> = staged
        .iter()
        .map(|entry| (entry.target.clone(), fs::read(&entry.target).ok()))
        .collect();
    let mut committed: Vec<PathBuf> = Vec::new();

    // Verify every staged temp file BEFORE replacing any existing target.
    for entry in staged {
        let staged_len = fs::metadata(&entry.temp).map(|m| m.len()).unwrap_or(0);
        if staged_len != entry.bytes.len() as u64 {
            let error = format!(
                "Staged {} failed pre-rename verification (expected {} bytes, found {})",
                entry.label,
                entry.bytes.len(),
                staged_len
            );
            rollback_staged_files(log_context, &committed, &old_files, staged, &error);
            return Err(error);
        }
    }

    // Rename in caller-specified order (manifests first, Lua last per Contract §3).
    for entry in staged {
        if let Err(e) = fs::rename(&entry.temp, &entry.target) {
            let error = format!("Failed to commit {}: {e}", entry.label);
            rollback_staged_files(log_context, &committed, &old_files, staged, &error);
            return Err(error);
        }
        committed.push(entry.target.clone());
    }

    for entry in staged {
        let installed_len = match fs::metadata(&entry.target) {
            Ok(meta) => meta.len(),
            Err(e) => {
                let error = format!("Failed to verify committed {}: {e}", entry.label);
                rollback_staged_files(log_context, &committed, &old_files, staged, &error);
                return Err(error);
            }
        };
        if installed_len != entry.bytes.len() as u64 {
            let error = format!(
                "Committed {} is incomplete (expected {} bytes, found {})",
                entry.label,
                entry.bytes.len(),
                installed_len
            );
            rollback_staged_files(log_context, &committed, &old_files, staged, &error);
            return Err(error);
        }
        if entry.verify_exact_bytes {
            let installed = match fs::read(&entry.target) {
                Ok(bytes) => bytes,
                Err(e) => {
                    let error = format!("Failed to verify committed {}: {e}", entry.label);
                    rollback_staged_files(log_context, &committed, &old_files, staged, &error);
                    return Err(error);
                }
            };
            if installed != entry.bytes {
                let error = format!(
                    "Committed {} differs from the downloaded package",
                    entry.label
                );
                rollback_staged_files(log_context, &committed, &old_files, staged, &error);
                return Err(error);
            }
        }
    }

    Ok(old_files)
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

        let files = normalize_manifest_batch(manifests, false)?;
        if files.is_empty() {
            return Ok(0);
        }

        let pid = std::process::id();
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let staged: Vec<StagedFileEntry<'_>> = files
            .iter()
            .enumerate()
            .map(|(index, (file_name, bytes))| StagedFileEntry {
                target: depotcache_dir.join(file_name),
                temp: depotcache_dir.join(format!(".{pid}.{nonce}.{index}.manifest.tmp")),
                bytes,
                verify_exact_bytes: false,
                label: format!("manifest {file_name}"),
            })
            .collect();

        commit_staged_files("manifest batch install", &staged)?;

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

        let files = normalize_manifest_batch(manifests, true)?;
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();

        // Commit order matters: MANIFESTS FIRST, LUA LAST (§3).
        let mut staged: Vec<StagedFileEntry<'_>> = files
            .iter()
            .enumerate()
            .map(|(index, (name, bytes))| StagedFileEntry {
                target: depotcache_dir.join(name),
                temp: depotcache_dir.join(format!(".{app_id}.{nonce}.{index}.manifest.tmp")),
                bytes,
                verify_exact_bytes: false,
                label: format!("manifest {name}"),
            })
            .collect();
        staged.push(StagedFileEntry {
            target: plugin_dir.join(format!("{app_id}.lua")),
            temp: plugin_dir.join(format!(".{app_id}.{nonce}.lua.tmp")),
            bytes: lua_content.as_bytes(),
            verify_exact_bytes: true,
            label: format!("plugin Lua {app_id}.lua"),
        });

        let context = format!("package install app_id={app_id}");
        let old_files = commit_staged_files(&context, &staged)?;

        if let Some(previous_lua) = old_files.last().and_then(|(_, bytes)| bytes.as_deref()) {
            match crate::core::backup::GameBackup::for_app(app_id)
                .and_then(|backup| backup.store_history_version(app_id, previous_lua))
            {
                Ok(_) => {}
                Err(err) => crate::desk_log_warn!(
                    "steam",
                    "Failed to archive previous Lua history version for app_id={app_id}: {err}"
                ),
            }
        }
        let manifest_count = files.len();
        crate::desk_log_info!(
            "steam",
            "Atomically installed package app_id={} lua=true manifests={}",
            app_id,
            manifest_count
        );
        Ok(manifest_count)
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

    #[test]
    fn commit_staged_files_rolls_back_previous_targets_on_failure() {
        let dir = tempfile::tempdir().expect("temp dir");
        let first_target = dir.path().join("first.manifest");
        fs::write(&first_target, b"original-first").expect("seed first target");
        let missing_dir = dir.path().join("nonexistent");
        let staged = vec![
            StagedFileEntry {
                target: first_target.clone(),
                temp: dir.path().join(".first.tmp"),
                bytes: b"replacement-first",
                verify_exact_bytes: false,
                label: "first.manifest".to_string(),
            },
            StagedFileEntry {
                target: missing_dir.join("second.lua"),
                temp: dir.path().join(".second.tmp"),
                bytes: b"new-lua",
                verify_exact_bytes: true,
                label: "second.lua".to_string(),
            },
        ];

        commit_staged_files("test rollback", &staged)
            .expect_err("rename into missing directory must fail");
        assert_eq!(
            fs::read(&first_target).expect("read restored target"),
            b"original-first"
        );
        assert!(!dir.path().join(".first.tmp").exists());
        assert!(!dir.path().join(".second.tmp").exists());
    }
}
