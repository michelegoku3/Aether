//! Aether-specific artifact sync (achievements, playtime, `.lua`, `.manifest`).
//!
//! Ludusavi only handles game saves. All Aether-managed artifacts flow through
//! this module so §2 (manifest backup/restore), §3 (manifest-first, Lua-last),
//! and §11.1 (Steam closed before stats/playtime writes, atomic 3-target commit)
//! remain strictly enforced.

use crate::achievements::schema::load_schema_for_app;
use crate::achievements::state::{
    backup_dir_for_app, backup_user_bin_path, backup_user_json_path, parse_backup_json,
    ParsedBackupJson,
};
use crate::achievements::store::{
    commit_achievement_changes_blocking, now_unix_seconds, AchievementChange,
};
use crate::cloud::playtime::{
    format_playtime_snapshot_json, merge_playtime_monotone, patch_localconfig_vdf,
    UserPlaytimeSnapshot,
};
use crate::cloud::types::CloudError;
use crate::core::state_io::write_atomic;
use crate::manifest::package::ManifestPackageFile;
use crate::steam::compat::SteamCompat;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

const RETRY_ATTEMPTS: usize = 3;
const RETRY_DELAY: Duration = Duration::from_millis(100);

/// Per-artifact opt-out flags mirrored from `AppSettings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArtifactSyncOptions {
    pub include_achievements: bool,
    pub include_playtime: bool,
    pub include_lua_manifests: bool,
}

impl Default for ArtifactSyncOptions {
    fn default() -> Self {
        Self {
            include_achievements: true,
            include_playtime: true,
            include_lua_manifests: true,
        }
    }
}

/// Discovered local Aether artifacts ready to be staged for upload.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CollectedArtifacts {
    pub lua_file: Option<PathBuf>,
    pub manifest_files: Vec<PathBuf>,
    pub achievement_json: Option<PathBuf>,
    pub achievement_bin: Option<PathBuf>,
    pub playtime_json: Option<PathBuf>,
}

/// Reads a file with short retries to tolerate transient sharing violations
/// when `AetherDLL` is concurrently updating a mirror file.
pub fn read_bytes_with_retry(path: &Path) -> Result<Vec<u8>, CloudError> {
    let mut last_err = None;
    for attempt in 0..RETRY_ATTEMPTS {
        match fs::read(path) {
            Ok(bytes) => return Ok(bytes),
            Err(err) => {
                let retryable = matches!(
                    err.kind(),
                    ErrorKind::PermissionDenied | ErrorKind::WouldBlock | ErrorKind::Interrupted
                ) || err.raw_os_error() == Some(32); // ERROR_SHARING_VIOLATION
                if retryable && attempt + 1 < RETRY_ATTEMPTS {
                    last_err = Some(err);
                    thread::sleep(RETRY_DELAY);
                    continue;
                }
                return Err(CloudError::Io(format!("read {}: {err}", path.display())));
            }
        }
    }
    Err(CloudError::Io(format!(
        "read {}: {}",
        path.display(),
        last_err.map_or_else(|| "unknown error".to_string(), |e| e.to_string())
    )))
}

fn find_first_matching_file(dir: &Path, prefix: &str, suffix: &str) -> Option<PathBuf> {
    let mut matches: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| name.starts_with(prefix) && name.ends_with(suffix))
        })
        .collect();
    matches.sort();
    matches.into_iter().next()
}

/// Collects local Aether artifacts for `app_id` according to `opts`.
pub fn collect_app_artifacts(
    data_root: &Path,
    app_id: u32,
    account_id: Option<u32>,
    opts: ArtifactSyncOptions,
) -> CollectedArtifacts {
    collect_app_artifacts_with_steam(data_root, None, app_id, account_id, opts)
}

/// Collects local Aether artifacts for `app_id`, falling back to
/// `Steam/config/stplug-in/<app_id>.lua` when `AetherData/backup/<app_id>/lua/`
/// has not been populated yet.
pub fn collect_app_artifacts_with_steam(
    data_root: &Path,
    steam_root: Option<&Path>,
    app_id: u32,
    account_id: Option<u32>,
    opts: ArtifactSyncOptions,
) -> CollectedArtifacts {
    let mut out = CollectedArtifacts::default();

    if opts.include_lua_manifests {
        let lua_dir = data_root
            .join("backup")
            .join(app_id.to_string())
            .join("lua");
        let lua_path = lua_dir.join(format!("{app_id}.lua"));
        if lua_path.is_file()
            && fs::metadata(&lua_path)
                .map(|m| m.len() > 0)
                .unwrap_or(false)
        {
            out.lua_file = Some(lua_path);
        } else if let Some(steam) = steam_root {
            let live_lua = steam
                .join("config")
                .join("stplug-in")
                .join(format!("{app_id}.lua"));
            if live_lua.is_file()
                && fs::metadata(&live_lua)
                    .map(|m| m.len() > 0)
                    .unwrap_or(false)
            {
                out.lua_file = Some(live_lua);
            }
        }
        if let Ok(entries) = fs::read_dir(&lua_dir) {
            let mut manifests: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.extension()
                            .and_then(|ext| ext.to_str())
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("manifest"))
                        && fs::metadata(p).map(|m| m.len() > 0).unwrap_or(false)
                })
                .collect();
            manifests.sort();
            out.manifest_files = manifests;
        }
    }

    if opts.include_achievements {
        let ach_dir = backup_dir_for_app(data_root, app_id);
        if let Some(acc) = account_id.filter(|&id| id != 0) {
            let json_path = backup_user_json_path(data_root, acc, app_id);
            if json_path.is_file() {
                out.achievement_json = Some(json_path);
            }
            let bin_path = backup_user_bin_path(data_root, acc, app_id);
            if bin_path.is_file() {
                out.achievement_bin = Some(bin_path);
            }
        } else {
            out.achievement_json =
                find_first_matching_file(&ach_dir, "UserGameStats_", &format!("_{app_id}.json"));
            out.achievement_bin =
                find_first_matching_file(&ach_dir, "UserGameStats_", &format!("_{app_id}.bin"));
        }
    }

    if opts.include_playtime {
        let playtime_dir = data_root.join("backup").join("playtime");
        if let Some(acc) = account_id.filter(|&id| id != 0) {
            let path = playtime_dir.join(format!("UserPlaytime_{acc}.json"));
            if path.is_file() {
                out.playtime_json = Some(path);
            }
        } else {
            out.playtime_json = find_first_matching_file(&playtime_dir, "UserPlaytime_", ".json");
        }
    }

    out
}

/// Computes a deterministic SHA-256 fingerprint over the per-app Aether
/// artifacts enabled by `opts` (`.lua`, `.manifest`, and achievement mirrors).
///
/// Returns `None` when none of the enabled artifact files exist locally.
pub fn hash_collected_artifacts(
    collected: &CollectedArtifacts,
    opts: ArtifactSyncOptions,
) -> Option<String> {
    let mut hasher = Sha256::new();
    let mut file_count = 0usize;

    let mut feed_file = |tag: &str, path: &Path| {
        if let Ok(bytes) = read_bytes_with_retry(path) {
            hasher.update(tag.as_bytes());
            hasher.update([0u8]);
            hasher.update((bytes.len() as u64).to_le_bytes());
            hasher.update(&bytes);
            file_count += 1;
        }
    };

    if opts.include_lua_manifests {
        if let Some(lua) = &collected.lua_file {
            feed_file("lua", lua);
        }
        for manifest in &collected.manifest_files {
            if let Some(name) = manifest.file_name().and_then(|n| n.to_str()) {
                feed_file(&format!("manifest/{name}"), manifest);
            }
        }
    }

    if opts.include_achievements {
        if let Some(ach_json) = &collected.achievement_json {
            feed_file("achievements/json", ach_json);
        }
        if let Some(ach_bin) = &collected.achievement_bin {
            feed_file("achievements/bin", ach_bin);
        }
    }

    if file_count == 0 {
        return None;
    }
    Some(format!("{:x}", hasher.finalize()))
}

/// Returns human-readable labels for the artifact categories present in `collected`.
pub fn describe_collected_artifacts(
    collected: &CollectedArtifacts,
    opts: ArtifactSyncOptions,
) -> Vec<&'static str> {
    let mut parts = Vec::new();
    if opts.include_lua_manifests
        && (collected.lua_file.is_some() || !collected.manifest_files.is_empty())
    {
        parts.push("Lua/manifests");
    }
    if opts.include_achievements
        && (collected.achievement_json.is_some() || collected.achievement_bin.is_some())
    {
        parts.push("achievements");
    }
    if opts.include_playtime && collected.playtime_json.is_some() {
        parts.push("playtime");
    }
    parts
}

/// Copies collected artifacts into separate staging roots for immutable
/// manifests (`manifests_root/apps/<app_id>/manifests/`) and mutable artifacts
/// (`mutable_root/apps/<app_id>/{lua,achievements}/`, `mutable_root/playtime/`).
pub fn stage_artifacts_split(
    collected: &CollectedArtifacts,
    manifests_root: &Path,
    mutable_root: &Path,
    app_id: u32,
) -> Result<usize, CloudError> {
    let mutable_app_root = mutable_root.join("apps").join(app_id.to_string());
    let manifests_app_root = manifests_root.join("apps").join(app_id.to_string());
    let mut staged_count = 0usize;

    if let Some(lua_src) = &collected.lua_file {
        let dst = mutable_app_root.join("lua").join(format!("{app_id}.lua"));
        let bytes = read_bytes_with_retry(lua_src)?;
        write_atomic(&dst, &bytes)
            .map_err(|e| CloudError::Io(format!("stage {}: {e}", dst.display())))?;
        staged_count += 1;
    }

    for manifest_src in &collected.manifest_files {
        let Some(file_name) = manifest_src.file_name() else {
            continue;
        };
        let bytes = read_bytes_with_retry(manifest_src)?;
        if bytes.is_empty() {
            continue;
        }
        let dst = manifests_app_root.join("manifests").join(file_name);
        write_atomic(&dst, &bytes)
            .map_err(|e| CloudError::Io(format!("stage {}: {e}", dst.display())))?;
        staged_count += 1;
    }

    for ach_src in [
        collected.achievement_json.as_ref(),
        collected.achievement_bin.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        let Some(file_name) = ach_src.file_name() else {
            continue;
        };
        let bytes = read_bytes_with_retry(ach_src)?;
        let dst = mutable_app_root.join("achievements").join(file_name);
        write_atomic(&dst, &bytes)
            .map_err(|e| CloudError::Io(format!("stage {}: {e}", dst.display())))?;
        staged_count += 1;
    }

    if let Some(playtime_src) = &collected.playtime_json {
        if let Some(file_name) = playtime_src.file_name() {
            let bytes = read_bytes_with_retry(playtime_src)?;
            let dst = mutable_root.join("playtime").join(file_name);
            write_atomic(&dst, &bytes)
                .map_err(|e| CloudError::Io(format!("stage {}: {e}", dst.display())))?;
            staged_count += 1;
        }
    }

    Ok(staged_count)
}

/// Copies collected artifacts into an isolated staging directory before upload.
pub fn stage_collected_artifacts(
    collected: &CollectedArtifacts,
    staging_aether_root: &Path,
    app_id: u32,
) -> Result<usize, CloudError> {
    stage_artifacts_split(collected, staging_aether_root, staging_aether_root, app_id)
}

/// Monotone merge of two achievement mirrors: union of unlocked IDs (earliest
/// non-zero unlock timestamp wins) and field-wise `max` of stats.
pub fn merge_achievement_mirrors_monotone(
    local: &ParsedBackupJson,
    remote: &ParsedBackupJson,
) -> ParsedBackupJson {
    let mut unlocks: BTreeMap<u32, u32> = local.unlocks.clone();
    for (&id, &ts) in &remote.unlocks {
        unlocks
            .entry(id)
            .and_modify(|existing| {
                if ts != 0 && (*existing == 0 || ts < *existing) {
                    *existing = ts;
                }
            })
            .or_insert(ts);
    }

    let mut stats: BTreeMap<u32, u32> = local.stats.clone();
    for (&sid, &val) in &remote.stats {
        stats
            .entry(sid)
            .and_modify(|existing| *existing = (*existing).max(val))
            .or_insert(val);
    }

    ParsedBackupJson { unlocks, stats }
}

/// Restores `.lua` and `.manifest` files via `SteamCompat::install_lua_and_manifest_files`
/// (enforcing §3 "Manifest first, Lua last" and §2 non-empty manifest validation).
pub fn restore_lua_and_manifests(
    steam_root: &Path,
    data_root: &Path,
    app_id: u32,
    lua_path: &Path,
    manifest_paths: &[PathBuf],
) -> Result<usize, CloudError> {
    let lua_content = fs::read_to_string(lua_path)
        .map_err(|e| CloudError::Io(format!("read {}: {e}", lua_path.display())))?;
    if lua_content.trim().is_empty() {
        return Err(CloudError::InvalidData(format!(
            "Refusing to restore empty Lua file for app {app_id}"
        )));
    }

    let mut packages = Vec::with_capacity(manifest_paths.len());
    for path in manifest_paths {
        let Some(file_name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
        else {
            continue;
        };
        let bytes =
            fs::read(path).map_err(|e| CloudError::Io(format!("read {}: {e}", path.display())))?;
        if bytes.is_empty() {
            return Err(CloudError::InvalidData(format!(
                "Refusing to restore 0-byte manifest {file_name}"
            )));
        }
        packages.push(ManifestPackageFile { file_name, bytes });
    }

    let compat = SteamCompat::new(steam_root.to_string_lossy().as_ref());
    let installed_manifests = compat
        .install_lua_and_manifest_files(app_id, &lua_content, &packages)
        .map_err(CloudError::InvalidData)?;

    // Keep local backup coherent with restored files (§2).
    let backup_lua_dir = data_root
        .join("backup")
        .join(app_id.to_string())
        .join("lua");
    let _ = fs::create_dir_all(&backup_lua_dir);
    let _ = write_atomic(
        &backup_lua_dir.join(format!("{app_id}.lua")),
        lua_content.as_bytes(),
    );
    for pkg in &packages {
        let dst = backup_lua_dir.join(&pkg.file_name);
        if !dst.is_file() || fs::metadata(&dst).map(|m| m.len() == 0).unwrap_or(true) {
            let _ = write_atomic(&dst, &pkg.bytes);
        }
    }

    Ok(installed_manifests)
}

/// Restores achievements for `app_id` onto `target_account_id` using monotone merge
/// and the 3-target atomic commit layer (§11.1).
///
/// Refuses with `STEAM_RUNNING:` when Steam is running and `allow_steam_kill` is false.
pub fn restore_achievements_monotone(
    steam_root: &Path,
    data_root: &Path,
    app_id: u32,
    target_account_id: u32,
    remote_json_path: &Path,
    allow_steam_kill: bool,
    steam_gate_fn: fn(&Path, bool) -> Result<(), String>,
) -> Result<usize, CloudError> {
    steam_gate_fn(steam_root, allow_steam_kill).map_err(|msg| {
        if msg.starts_with("STEAM_RUNNING:") {
            CloudError::SteamRunning(msg.trim_start_matches("STEAM_RUNNING:").trim().to_string())
        } else {
            CloudError::ProcessFailed {
                tool: "steam".to_string(),
                detail: msg,
            }
        }
    })?;

    let remote_text = fs::read_to_string(remote_json_path)
        .map_err(|e| CloudError::Io(format!("read {}: {e}", remote_json_path.display())))?;
    let remote = parse_backup_json(&remote_text).map_err(CloudError::InvalidData)?;

    let local_json_path = backup_user_json_path(data_root, target_account_id, app_id);
    let local = fs::read_to_string(&local_json_path)
        .ok()
        .and_then(|txt| parse_backup_json(&txt).ok())
        .unwrap_or_default();

    let merged = merge_achievement_mirrors_monotone(&local, &remote);
    if merged.unlocks.is_empty() {
        return Ok(0);
    }

    // When a schema is available locally, commit atomically across all 3 targets (§11.1).
    if load_schema_for_app(steam_root, data_root, app_id).is_ok() {
        let now = now_unix_seconds();
        let changes: Vec<AchievementChange> = merged
            .unlocks
            .iter()
            .map(|(&id, &ts)| AchievementChange {
                id,
                unlocked: true,
                unlock_time: Some(if ts == 0 { now } else { ts }),
            })
            .collect();
        let report = commit_achievement_changes_blocking(
            steam_root,
            data_root,
            app_id,
            target_account_id,
            &changes,
            allow_steam_kill,
            now,
            steam_gate_fn,
        )
        .map_err(|msg| {
            if msg.starts_with("STEAM_RUNNING:") {
                CloudError::SteamRunning(
                    msg.trim_start_matches("STEAM_RUNNING:").trim().to_string(),
                )
            } else {
                CloudError::InvalidData(msg)
            }
        })?;
        return Ok(report.unlocked_after);
    }

    // Fallback when Steam has not cached the game's schema yet: persist the
    // merged mirror JSON under the target account so AetherDLL adopts it on launch.
    let mut ach_entries = Vec::with_capacity(merged.unlocks.len());
    for (id, unlock_time) in &merged.unlocks {
        ach_entries.push(serde_json::json!({ "id": id, "unlock_time": unlock_time }));
    }
    let mut stat_entries = Vec::with_capacity(merged.stats.len());
    for (sid, value) in &merged.stats {
        stat_entries.push(serde_json::json!({ "sid": sid, "value": value }));
    }
    let mirror = serde_json::json!({
        "_format": "aether-achievement-mirror-v1",
        "account_id": target_account_id,
        "appid": app_id,
        "achievements": ach_entries,
        "stats": stat_entries,
    });
    let serialized = serde_json::to_string_pretty(&mirror)
        .map_err(|e| CloudError::InvalidData(format!("serialize achievement mirror: {e}")))?;
    write_atomic(&local_json_path, serialized.as_bytes())
        .map_err(|e| CloudError::Io(format!("write {}: {e}", local_json_path.display())))?;

    Ok(merged.unlocks.len())
}

/// Restores playtime for `target_account_id` via monotone merge and lossless
/// `localconfig.vdf` patching (requires Steam to be closed).
pub fn restore_playtime_monotone<F>(
    steam_root: &Path,
    data_root: &Path,
    target_account_id: u32,
    remote_playtime_path: &Path,
    is_steam_running: F,
) -> Result<usize, CloudError>
where
    F: Fn() -> bool,
{
    if is_steam_running() {
        return Err(CloudError::SteamRunning(
            "Steam must be closed before restoring playtime.".to_string(),
        ));
    }

    let remote_text = fs::read_to_string(remote_playtime_path)
        .map_err(|e| CloudError::Io(format!("read {}: {e}", remote_playtime_path.display())))?;
    let remote: UserPlaytimeSnapshot = serde_json::from_str(&remote_text)
        .map_err(|e| CloudError::InvalidData(format!("parse remote playtime JSON: {e}")))?;

    let local_path = data_root
        .join("backup")
        .join("playtime")
        .join(format!("UserPlaytime_{target_account_id}.json"));
    let local = fs::read_to_string(&local_path)
        .ok()
        .and_then(|txt| serde_json::from_str::<UserPlaytimeSnapshot>(&txt).ok())
        .unwrap_or_else(|| UserPlaytimeSnapshot::empty_for_account(target_account_id));

    let merged = merge_playtime_monotone(&local, &remote);
    let formatted = format_playtime_snapshot_json(&merged);
    write_atomic(&local_path, formatted.as_bytes())
        .map_err(|e| CloudError::Io(format!("write {}: {e}", local_path.display())))?;

    let vdf_path = steam_root
        .join("userdata")
        .join(target_account_id.to_string())
        .join("config")
        .join("localconfig.vdf");
    if vdf_path.is_file() {
        patch_localconfig_vdf(&vdf_path, &merged.apps, is_steam_running)
    } else {
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn seed_backup_tree(data_root: &Path, app_id: u32, account_id: u32) {
        let lua_dir = data_root
            .join("backup")
            .join(app_id.to_string())
            .join("lua");
        fs::create_dir_all(&lua_dir).unwrap();
        fs::write(lua_dir.join(format!("{app_id}.lua")), "addappid(620)\n").unwrap();
        fs::write(lua_dir.join("621_12345.manifest"), b"MANIFEST_BYTES").unwrap();
        fs::write(lua_dir.join("622_00000.manifest"), b"").unwrap(); // 0-byte ignored

        let ach_dir = backup_dir_for_app(data_root, app_id);
        fs::create_dir_all(&ach_dir).unwrap();
        fs::write(
            ach_dir.join(format!("UserGameStats_{account_id}_{app_id}.json")),
            r#"{"achievements":[{"id":1,"unlock_time":100}],"stats":[{"sid":2,"value":5}]}"#,
        )
        .unwrap();
        fs::write(
            ach_dir.join(format!("UserGameStats_{account_id}_{app_id}.bin")),
            b"BIN",
        )
        .unwrap();

        let pt_dir = data_root.join("backup").join("playtime");
        fs::create_dir_all(&pt_dir).unwrap();
        fs::write(
            pt_dir.join(format!("UserPlaytime_{account_id}.json")),
            r#"{"_format":"aether-playtime-mirror-v1","account_id":100,"apps":[]}"#,
        )
        .unwrap();
    }

    #[test]
    fn collect_app_artifacts_respects_all_opt_out_combinations() {
        let tmp = TempDir::new().unwrap();
        seed_backup_tree(tmp.path(), 620, 100);

        let all = collect_app_artifacts(tmp.path(), 620, Some(100), ArtifactSyncOptions::default());
        assert!(all.lua_file.is_some());
        assert_eq!(all.manifest_files.len(), 1); // 0-byte placeholder skipped
        assert!(all.achievement_json.is_some());
        assert!(all.achievement_bin.is_some());
        assert!(all.playtime_json.is_some());

        let no_ach = collect_app_artifacts(
            tmp.path(),
            620,
            Some(100),
            ArtifactSyncOptions {
                include_achievements: false,
                include_playtime: true,
                include_lua_manifests: true,
            },
        );
        assert!(no_ach.achievement_json.is_none());
        assert!(no_ach.achievement_bin.is_none());
        assert!(no_ach.lua_file.is_some());
        assert!(no_ach.playtime_json.is_some());

        let none = collect_app_artifacts(
            tmp.path(),
            620,
            Some(100),
            ArtifactSyncOptions {
                include_achievements: false,
                include_playtime: false,
                include_lua_manifests: false,
            },
        );
        assert!(none.lua_file.is_none());
        assert!(none.manifest_files.is_empty());
        assert!(none.achievement_json.is_none());
        assert!(none.playtime_json.is_none());
    }

    #[test]
    fn merge_achievement_mirrors_monotone_unions_unlocks_and_maxes_stats() {
        let pc_a = ParsedBackupJson {
            unlocks: BTreeMap::from([(1, 1000), (2, 2000)]),
            stats: BTreeMap::from([(10, 50), (11, 20)]),
        };
        let pc_b = ParsedBackupJson {
            unlocks: BTreeMap::from([(2, 1500), (3, 3000)]),
            stats: BTreeMap::from([(10, 80), (11, 10), (12, 5)]),
        };

        let merged = merge_achievement_mirrors_monotone(&pc_a, &pc_b);
        assert_eq!(
            merged.unlocks,
            BTreeMap::from([(1, 1000), (2, 1500), (3, 3000)])
        );
        assert_eq!(merged.stats, BTreeMap::from([(10, 80), (11, 20), (12, 5)]));
    }

    #[test]
    fn restore_lua_and_manifests_rejects_empty_manifest_and_installs_valid_package() {
        let tmp = TempDir::new().unwrap();
        let steam_root = tmp.path().join("Steam");
        let data_root = tmp.path().join("AetherData");
        let src_dir = tmp.path().join("incoming");
        fs::create_dir_all(steam_root.join("config").join("stplug-in")).unwrap();
        fs::create_dir_all(steam_root.join("depotcache")).unwrap();
        fs::write(steam_root.join("steam.exe"), b"MZ").unwrap();
        fs::create_dir_all(&src_dir).unwrap();

        let lua_path = src_dir.join("620.lua");
        fs::write(&lua_path, "addappid(620)\nsetManifestid(621, \"12345\")\n").unwrap();

        // 0-byte manifest must be rejected (§2)
        let empty_manifest = src_dir.join("621_12345.manifest");
        fs::write(&empty_manifest, b"").unwrap();
        let err = restore_lua_and_manifests(
            &steam_root,
            &data_root,
            620,
            &lua_path,
            std::slice::from_ref(&empty_manifest),
        )
        .unwrap_err();
        assert!(err.to_string().contains("0-byte manifest"));
        assert!(!steam_root
            .join("config")
            .join("stplug-in")
            .join("620.lua")
            .exists());

        // Valid manifest installs both depotcache manifest and stplug-in lua (§3)
        fs::write(&empty_manifest, b"VALID_MANIFEST_PAYLOAD").unwrap();
        let count =
            restore_lua_and_manifests(&steam_root, &data_root, 620, &lua_path, &[empty_manifest])
                .unwrap();
        assert_eq!(count, 1);
        assert!(steam_root
            .join("depotcache")
            .join("621_12345.manifest")
            .is_file());
        assert!(steam_root
            .join("config")
            .join("stplug-in")
            .join("620.lua")
            .is_file());
    }

    #[test]
    fn restore_achievements_and_playtime_refuse_when_steam_running() {
        let tmp = TempDir::new().unwrap();
        let steam_root = tmp.path().join("Steam");
        let data_root = tmp.path().join("AetherData");
        fs::create_dir_all(&steam_root).unwrap();
        fs::create_dir_all(&data_root).unwrap();

        let ach_json = tmp.path().join("remote_ach.json");
        fs::write(
            &ach_json,
            r#"{"achievements":[{"id":1,"unlock_time":100}],"stats":[]}"#,
        )
        .unwrap();

        let steam_running_gate: fn(&Path, bool) -> Result<(), String> = |_, allow| {
            if allow {
                Ok(())
            } else {
                Err("STEAM_RUNNING: Close Steam first".to_string())
            }
        };

        let ach_err = restore_achievements_monotone(
            &steam_root,
            &data_root,
            620,
            100,
            &ach_json,
            false,
            steam_running_gate,
        )
        .unwrap_err();
        assert!(ach_err.to_string().starts_with("STEAM_RUNNING:"));

        let pt_json = tmp.path().join("remote_pt.json");
        fs::write(
            &pt_json,
            r#"{"_format":"aether-playtime-mirror-v1","account_id":100,"apps":[]}"#,
        )
        .unwrap();
        let pt_err =
            restore_playtime_monotone(&steam_root, &data_root, 100, &pt_json, || true).unwrap_err();
        assert!(pt_err.to_string().starts_with("STEAM_RUNNING:"));
    }

    #[test]
    fn stage_artifacts_split_separates_manifests_and_mutable_files() {
        let tmp = TempDir::new().unwrap();
        let data_root = tmp.path().join("data");
        seed_backup_tree(&data_root, 620, 100);

        let collected =
            collect_app_artifacts(&data_root, 620, Some(100), ArtifactSyncOptions::default());
        let manifests_root = tmp.path().join("batch_manifests");
        let mutable_root = tmp.path().join("batch_mutable");

        let count = stage_artifacts_split(&collected, &manifests_root, &mutable_root, 620).unwrap();
        assert_eq!(count, 5);

        assert!(manifests_root
            .join("apps")
            .join("620")
            .join("manifests")
            .join("621_12345.manifest")
            .is_file());
        assert!(!manifests_root.join("apps").join("620").join("lua").exists());

        assert!(mutable_root
            .join("apps")
            .join("620")
            .join("lua")
            .join("620.lua")
            .is_file());
        assert!(mutable_root
            .join("apps")
            .join("620")
            .join("achievements")
            .join("UserGameStats_100_620.json")
            .is_file());
        assert!(mutable_root
            .join("apps")
            .join("620")
            .join("achievements")
            .join("UserGameStats_100_620.bin")
            .is_file());
        assert!(mutable_root
            .join("playtime")
            .join("UserPlaytime_100.json")
            .is_file());
        assert!(!mutable_root
            .join("apps")
            .join("620")
            .join("manifests")
            .exists());
    }
}
