use regex::Regex;
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::SystemTime;

use crate::manifest::identity::manifest_content_size;
use crate::steam::library::SteamLibraryScanner;

/// Parses a VDF key line: `\t"buildid"\t\t"1234567"` → value "1234567".
/// VDF values are always double-quoted, so the regex is unambiguous.
static KEY_VALUE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^\s*"([^"]+)"\s+"([^"]*)""#).expect("static regex"));

/// Rewrites only the value of a VDF key line, preserving indentation,
/// key casing and any trailing content.
static VALUE_REWRITE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^(\s*"[^"]+"\s*)"[^"]*"(.*)$"#).expect("static regex"));

/// One `InstalledDepots[depot]` entry plus the line numbers of the values a
/// repair may rewrite.
struct AcfDepotEntry {
    depot_id: u32,
    manifest_line: usize,
    manifest_gid: String,
    size_line: Option<usize>,
    size: Option<u64>,
}

/// One local `depotcache` file that can back an `InstalledDepots` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalManifestCandidate {
    pub gid: String,
    /// Sum of the manifest's file sizes, when the file parses.
    pub content_size: Option<u64>,
    pub modified: Option<SystemTime>,
}

/// One `InstalledDepots[depot].manifest` GID that no local manifest backed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledDepotRepair {
    pub depot_id: u32,
    pub declared_gid: String,
    pub restored_gid: String,
}

/// Outcome of resetting a stuck `appmanifest_<app>.acf` update state offline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StuckUpdateReset {
    pub app_id: u32,
    pub acf_path: PathBuf,
    pub previous_state_flags: Option<String>,
    pub previous_target_build_id: Option<String>,
    pub changed: bool,
}

/// Pure output of [`SteamAcfEditor::reset_stuck_update_state_in`].
pub(crate) struct ResetUpdateStateOutcome {
    pub lines: Vec<String>,
    pub previous_state_flags: Option<String>,
    pub previous_target_build_id: Option<String>,
    pub changed: bool,
}

/// Counts of Steam download staging artifacts removed for one app.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StagingCleanupStats {
    pub dirs_removed: usize,
    pub files_removed: usize,
}

/// Owns minimal, safe edits of an existing `appmanifest_*.acf` file.
///
/// The only field it writes is `InstalledDepots`, and only to restore a GID
/// that exists locally ([`Self::repair_installed_depots`]). `buildid`,
/// `TargetBuildID`, the byte counters, `SizeOnDisk` and `StateFlags` describe
/// what Steam installed and are only read here: the Lua pins are the single
/// statement of which build the user wants, and a version apply writes nothing
/// else.
///
/// `InstalledDepots` in particular is never written from a pin: it records
/// which manifest Steam actually installed, and Steam computes the update
/// delta against exactly that GID. Writing a pinned GID there before its
/// content is installed claims an install Steam cannot read, so the depot's
/// manifest request fails forever (`Access Denied` from the CM, "No
/// connection" in the UI). When that mismatch already exists,
/// [`Self::repair_installed_depots`] restores the GID of the manifest on disk.
/// The repair writes atomically and preserves the read-only attribute Steam
/// leaves on some library files.
pub struct SteamAcfEditor {
    path: PathBuf,
}

impl SteamAcfEditor {
    pub fn for_app(library_path: impl AsRef<Path>, app_id: u32) -> Self {
        Self {
            path: library_path
                .as_ref()
                .join("steamapps")
                .join(format!("appmanifest_{}.acf", app_id)),
        }
    }

    pub fn read_raw(&self) -> Result<String, String> {
        fs::read_to_string(&self.path)
            .map_err(|e| format!("Failed to read {}: {}", self.path.display(), e))
    }

    /// `AppState.buildid` and `AppState.TargetBuildID` as Steam wrote them —
    /// the first line of each key, `None` when the key is absent. Pure parse,
    /// so the contract is pinned without touching a file.
    #[cfg(test)]
    fn read_build_fields(content: &str) -> (Option<String>, Option<String>) {
        let mut build_id = None;
        let mut target_build_id = None;
        for line in content.lines() {
            let Some(caps) = KEY_VALUE_RE.captures(line) else {
                continue;
            };
            if build_id.is_none() && caps[1].eq_ignore_ascii_case("buildid") {
                build_id = Some(caps[2].to_string());
            } else if target_build_id.is_none() && caps[1].eq_ignore_ascii_case("targetbuildid") {
                target_build_id = Some(caps[2].to_string());
            }
            if build_id.is_some() && target_build_id.is_some() {
                break;
            }
        }
        (build_id, target_build_id)
    }

    /// `InstalledDepots[depot_id].manifest`: the manifest GID Steam declares
    /// installed for one depot. `None` when the file is unreadable, the depot
    /// is not listed or the value is not a positive GID. This is Steam's own
    /// statement of what is on disk — the authoritative answer to "which
    /// version does the user actually have", independent of file mtimes in
    /// depotcache (which restores, stagings and abandoned updates can skew).
    pub fn installed_depot_manifest(&self, depot_id: u32) -> Option<String> {
        let content = self.read_raw().ok()?;
        let lines: Vec<String> = content.lines().map(str::to_string).collect();
        Self::installed_depot_manifest_in(&lines, depot_id)
    }

    /// DLC AppIDs currently disabled by the user in Steam's DLC tab
    /// (`UserConfig.DisabledDLC` preferred, `MountedConfig.DisabledDLC`
    /// fallback). Read-only; never mutated by AetherDesk.
    pub fn disabled_dlc_ids(&self) -> std::collections::BTreeSet<u32> {
        let Ok(content) = self.read_raw() else {
            return std::collections::BTreeSet::new();
        };
        Self::parse_disabled_dlc_ids(&content)
    }

    pub(crate) fn parse_disabled_dlc_ids(content: &str) -> std::collections::BTreeSet<u32> {
        let lines: Vec<String> = content.lines().map(str::to_string).collect();
        for section in ["\"UserConfig\"", "\"MountedConfig\""] {
            if let Some(raw) = Self::find_section_key(&lines, section, "DisabledDLC") {
                return raw
                    .split(',')
                    .filter_map(|token| token.trim().parse::<u32>().ok())
                    .filter(|&id| id > 0)
                    .collect();
            }
        }
        std::collections::BTreeSet::new()
    }

    fn find_section_key(lines: &[String], section_quoted: &str, key_name: &str) -> Option<String> {
        let start = lines
            .iter()
            .position(|line| line.trim().eq_ignore_ascii_case(section_quoted))?;
        let mut depth = 0i32;
        let mut opened = false;
        for line in lines.iter().skip(start + 1) {
            let trimmed = line.trim();
            if trimmed == "{" {
                depth += 1;
                opened = true;
                continue;
            }
            if trimmed == "}" {
                depth -= 1;
                if opened && depth <= 0 {
                    break;
                }
                continue;
            }
            if depth == 1 {
                if let Some(caps) = KEY_VALUE_RE.captures(line) {
                    if caps[1].eq_ignore_ascii_case(key_name) {
                        return Some(caps[2].trim().to_string());
                    }
                }
            }
        }
        None
    }

    /// All `(depot_id, manifest_gid)` pairs declared in `InstalledDepots` with
    /// a positive numeric manifest GID.
    pub fn installed_depot_manifests(&self) -> Vec<(u32, String)> {
        let Ok(content) = self.read_raw() else {
            return Vec::new();
        };
        let lines: Vec<String> = content.lines().map(str::to_string).collect();
        Self::installed_depot_entries(&lines)
            .into_iter()
            .filter(|entry| {
                entry
                    .manifest_gid
                    .parse::<u64>()
                    .map(|gid| gid > 0)
                    .unwrap_or(false)
            })
            .map(|entry| (entry.depot_id, entry.manifest_gid))
            .collect()
    }

    fn installed_depot_manifest_in(lines: &[String], depot_id: u32) -> Option<String> {
        Self::installed_depot_entries(lines)
            .into_iter()
            .find(|entry| entry.depot_id == depot_id)
            .map(|entry| entry.manifest_gid)
            .filter(|gid| gid.parse::<u64>().map(|gid| gid > 0).unwrap_or(false))
    }

    /// Every depot entry inside `InstalledDepots`, with the line numbers of the
    /// `manifest`/`size` values so a repair can rewrite them in place.
    fn installed_depot_entries(lines: &[String]) -> Vec<AcfDepotEntry> {
        let Some((block_start, block_end)) = Self::installed_depots_block(lines) else {
            return Vec::new();
        };
        let mut entries = Vec::new();
        let mut index = block_start + 1;
        while index < block_end {
            let Some(depot_id) = Self::standalone_depot_id(&lines[index]) else {
                index += 1;
                continue;
            };
            let mut cursor = index + 1;
            while cursor < block_end && lines[cursor].trim().is_empty() {
                cursor += 1;
            }
            if cursor >= block_end || lines[cursor].trim() != "{" {
                index += 1;
                continue;
            }
            let mut depth = 0i32;
            let mut manifest: Option<(usize, String)> = None;
            let mut size: Option<(usize, Option<u64>)> = None;
            let mut close = cursor;
            for (fill, line) in lines.iter().enumerate().take(block_end).skip(cursor) {
                let trimmed = line.trim();
                if trimmed == "{" {
                    depth += 1;
                    continue;
                }
                if trimmed == "}" {
                    depth -= 1;
                    if depth == 0 {
                        close = fill;
                        break;
                    }
                    continue;
                }
                let Some(caps) = KEY_VALUE_RE.captures(line) else {
                    continue;
                };
                if caps[1].eq_ignore_ascii_case("manifest") {
                    manifest = Some((fill, caps[2].trim().to_string()));
                }
                if caps[1].eq_ignore_ascii_case("size") {
                    size = Some((fill, caps[2].trim().parse::<u64>().ok()));
                }
            }
            if let Some((manifest_line, manifest_gid)) = manifest {
                let (size_line, size_value) = size.unwrap_or((0, None));
                entries.push(AcfDepotEntry {
                    depot_id,
                    manifest_line,
                    manifest_gid,
                    size_line: (size_line > 0).then_some(size_line),
                    size: size_value,
                });
            }
            index = close + 1;
        }
        entries
    }

    /// Line span of the `InstalledDepots` block: the key line and its closing
    /// brace. Scoped so a bare `"<depot>"` inside another block never matches
    /// (e.g. `SharedDepots` opens sub-blocks the same way).
    fn installed_depots_block(lines: &[String]) -> Option<(usize, usize)> {
        let start = lines
            .iter()
            .position(|line| line.trim().eq_ignore_ascii_case("\"InstalledDepots\""))?;
        let mut depth = 0i32;
        let mut opened = false;
        for (index, line) in lines.iter().enumerate().skip(start + 1) {
            match line.trim() {
                "{" => {
                    depth += 1;
                    opened = true;
                }
                "}" => {
                    depth -= 1;
                    if opened && depth <= 0 {
                        return Some((start, index));
                    }
                }
                _ => {}
            }
        }
        Some((start, lines.len()))
    }

    /// A standalone `\t"<depot>"` line (no value after it).
    fn standalone_depot_id(line: &str) -> Option<u32> {
        if KEY_VALUE_RE.captures(line).is_some() {
            return None;
        }
        line.trim()
            .strip_prefix('"')?
            .strip_suffix('"')?
            .parse::<u32>()
            .ok()
    }

    /// Restores every `InstalledDepots` entry whose declared GID has no local
    /// manifest file. Steam asks the CM for that exact GID before it can start
    /// a download or an update; when no file backs it the request is denied and
    /// the whole download dies. `depot_dirs` are the `depotcache` folders to
    /// look in (`<steam>/depotcache` and `<steam>/config/depotcache`).
    ///
    /// Selection: the manifest whose own content size equals the size Steam
    /// recorded for the depot wins — that is the file the installed content
    /// came from. Otherwise the newest local manifest for that depot is used:
    /// Steam re-verifies every chunk anyway, so a harmless extra verification
    /// beats a GID that cannot be fetched at all.
    pub fn repair_installed_depots(
        &self,
        depot_dirs: &[PathBuf],
    ) -> Result<Vec<InstalledDepotRepair>, String> {
        let content = self.read_raw()?;
        let lines: Vec<String> = content.lines().map(str::to_string).collect();
        let (repaired_lines, repairs) = Self::repair_installed_depots_in(
            &lines,
            |depot_id, gid| Self::manifest_on_disk(depot_dirs, depot_id, gid),
            |depot_id| Self::local_manifest_candidates(depot_dirs, depot_id),
        )?;
        if repairs.is_empty() {
            return Ok(repairs);
        }
        let line_ending = if content.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let mut rendered = repaired_lines.join(line_ending);
        if content.ends_with('\n') {
            rendered.push_str(line_ending);
        }
        self.write_content(&content, &rendered)?;
        Ok(repairs)
    }

    /// True when `<depot>_<gid>.manifest` is a non-empty file in one of the
    /// cache directories. Cheap existence probe: the sweep runs this for every
    /// managed depot, and the common answer is "already fine".
    fn manifest_on_disk(directories: &[PathBuf], depot_id: u32, gid: &str) -> bool {
        let name = format!("{depot_id}_{gid}.manifest");
        directories.iter().any(|directory| {
            fs::metadata(directory.join(&name))
                .map(|metadata| metadata.len() > 0)
                .unwrap_or(false)
        })
    }

    /// Pure half of [`Self::repair_installed_depots`]: both filesystem probes
    /// are callbacks so the decision matrix is testable without a directory.
    fn repair_installed_depots_in(
        lines: &[String],
        mut is_backed: impl FnMut(u32, &str) -> bool,
        mut candidates: impl FnMut(u32) -> Vec<LocalManifestCandidate>,
    ) -> Result<(Vec<String>, Vec<InstalledDepotRepair>), String> {
        let mut out = lines.to_vec();
        let mut repairs = Vec::new();
        for entry in Self::installed_depot_entries(lines) {
            if entry.manifest_gid.parse::<u64>().unwrap_or(0) == 0 {
                continue;
            }
            if is_backed(entry.depot_id, &entry.manifest_gid) {
                continue;
            }
            let available = candidates(entry.depot_id);
            if available
                .iter()
                .any(|candidate| candidate.gid == entry.manifest_gid)
            {
                continue;
            }
            let Some(chosen) = Self::select_local_manifest(&entry, &available) else {
                continue;
            };
            out[entry.manifest_line] =
                Self::rewrite_value(&out[entry.manifest_line], "manifest", &chosen.gid)?;
            if let (Some(size_line), Some(content_size)) = (entry.size_line, chosen.content_size) {
                out[size_line] =
                    Self::rewrite_value(&out[size_line], "size", &content_size.to_string())?;
            }
            repairs.push(InstalledDepotRepair {
                depot_id: entry.depot_id,
                declared_gid: entry.manifest_gid.clone(),
                restored_gid: chosen.gid,
            });
        }
        Ok((out, repairs))
    }

    fn select_local_manifest(
        entry: &AcfDepotEntry,
        candidates: &[LocalManifestCandidate],
    ) -> Option<LocalManifestCandidate> {
        if let Some(size) = entry.size.filter(|size| *size > 0) {
            if let Some(hit) = candidates
                .iter()
                .find(|candidate| candidate.content_size == Some(size))
            {
                return Some(hit.clone());
            }
        }
        candidates
            .iter()
            .max_by(|left, right| {
                left.modified
                    .cmp(&right.modified)
                    .then_with(|| left.gid.cmp(&right.gid))
            })
            .cloned()
    }

    fn local_manifest_candidates(
        directories: &[PathBuf],
        depot_id: u32,
    ) -> Vec<LocalManifestCandidate> {
        let mut found = Vec::new();
        for directory in directories {
            let Ok(entries) = fs::read_dir(directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                    continue;
                };
                let Some((parsed_depot, gid)) =
                    crate::manifest::resolver::parse_manifest_filename(name)
                else {
                    continue;
                };
                if parsed_depot != depot_id
                    || !gid.parse::<u64>().map(|gid| gid > 0).unwrap_or(false)
                {
                    continue;
                }
                let Ok(metadata) = fs::metadata(&path) else {
                    continue;
                };
                if metadata.len() == 0 {
                    continue;
                }
                let content_size = fs::read(&path)
                    .ok()
                    .and_then(|bytes| manifest_content_size(&bytes).ok());
                found.push(LocalManifestCandidate {
                    gid,
                    content_size,
                    modified: metadata.modified().ok(),
                });
            }
        }
        found
    }

    /// Repairs `app_id`'s ACF in whichever library declares it.
    pub fn repair_installed_depots_for_app(
        steam_path: &str,
        app_id: u32,
    ) -> Result<Vec<InstalledDepotRepair>, String> {
        let directories = Self::depot_cache_dirs(steam_path);
        let mut repairs = Vec::new();
        for library in SteamLibraryScanner::new(steam_path).discover_library_paths() {
            let editor = Self::for_app(&library, app_id);
            if !editor.path.exists() {
                continue;
            }
            repairs.extend(editor.repair_installed_depots(&directories)?);
        }
        Ok(repairs)
    }

    /// Returns every existing `appmanifest_<app_id>.acf` path across all Steam
    /// libraries.
    pub fn find_app_acf_paths(steam_path: &str, app_id: u32) -> Vec<PathBuf> {
        SteamLibraryScanner::new(steam_path)
            .discover_library_paths()
            .into_iter()
            .map(|library| Self::for_app(&library, app_id).path)
            .filter(|path| path.exists())
            .collect()
    }

    /// Resets a stuck ACF update state (`StateFlags` → `"6"`, `TargetBuildID` →
    /// `"0"`) so Steam re-evaluates the app as update-required on next start.
    ///
    /// Must only run while Steam is closed: Steam keeps ACFs in RAM and would
    /// overwrite an on-disk edit on its next flush.
    pub fn reset_stuck_update_state(
        &self,
        expected_app_id: u32,
    ) -> Result<StuckUpdateReset, String> {
        let content = self.read_raw()?;
        let lines: Vec<String> = content.lines().map(str::to_string).collect();
        let outcome = Self::reset_stuck_update_state_in(&lines, expected_app_id)?;

        if outcome.changed {
            let line_ending = if content.contains("\r\n") {
                "\r\n"
            } else {
                "\n"
            };
            let mut next = outcome.lines.join(line_ending);
            if content.ends_with('\n') {
                next.push_str(line_ending);
            }
            self.write_content(&content, &next)?;
        }

        Ok(StuckUpdateReset {
            app_id: expected_app_id,
            acf_path: self.path.clone(),
            previous_state_flags: outcome.previous_state_flags,
            previous_target_build_id: outcome.previous_target_build_id,
            changed: outcome.changed,
        })
    }

    /// Pure half of [`Self::reset_stuck_update_state`]: verifies the VDF
    /// document is complete and belongs to `expected_app_id`, then sets
    /// top-level `StateFlags` to `"6"` and `TargetBuildID` (when present) to
    /// `"0"` while preserving formatting byte-for-byte.
    pub(crate) fn reset_stuck_update_state_in(
        lines: &[String],
        expected_app_id: u32,
    ) -> Result<ResetUpdateStateOutcome, String> {
        let mut depth: i32 = 0;
        let mut saw_section = false;
        let mut state_flags_line: Option<(usize, String)> = None;
        let mut target_build_line: Option<(usize, String)> = None;
        let mut recorded_app_id: Option<u32> = None;

        for (index, line) in lines.iter().enumerate() {
            let trimmed = line.trim();
            if trimmed == "{" {
                depth += 1;
                saw_section = true;
                continue;
            }
            if trimmed == "}" {
                if depth == 0 {
                    return Err("App manifest VDF has unbalanced braces.".to_string());
                }
                depth -= 1;
                continue;
            }
            if depth != 1 {
                continue;
            }
            let Some(caps) = KEY_VALUE_RE.captures(line) else {
                continue;
            };
            let key = &caps[1];
            let value = caps[2].to_string();
            if recorded_app_id.is_none() && key.eq_ignore_ascii_case("appid") {
                recorded_app_id = value.parse::<u32>().ok();
            } else if state_flags_line.is_none() && key.eq_ignore_ascii_case("StateFlags") {
                state_flags_line = Some((index, value));
            } else if target_build_line.is_none() && key.eq_ignore_ascii_case("TargetBuildID") {
                target_build_line = Some((index, value));
            }
        }

        if !saw_section || depth != 0 {
            return Err("App manifest VDF is incomplete or truncated.".to_string());
        }
        if let Some(found_app_id) = recorded_app_id {
            if found_app_id != expected_app_id {
                return Err(format!(
                    "App manifest belongs to AppID {found_app_id}, expected {expected_app_id}."
                ));
            }
        }
        let Some((state_idx, prev_state)) = state_flags_line else {
            return Err("App manifest has no top-level StateFlags field.".to_string());
        };

        let mut out = lines.to_vec();
        let mut changed = false;
        if prev_state != "6" {
            out[state_idx] = Self::rewrite_value(&out[state_idx], "StateFlags", "6")?;
            changed = true;
        }
        let prev_target = if let Some((target_idx, prev)) = target_build_line {
            if prev != "0" {
                out[target_idx] = Self::rewrite_value(&out[target_idx], "TargetBuildID", "0")?;
                changed = true;
            }
            Some(prev)
        } else {
            None
        };

        Ok(ResetUpdateStateOutcome {
            lines: out,
            previous_state_flags: Some(prev_state),
            previous_target_build_id: prev_target,
            changed,
        })
    }

    fn depot_cache_dirs(steam_path: &str) -> Vec<PathBuf> {
        let root = PathBuf::from(steam_path);
        vec![
            root.join("depotcache"),
            root.join("config").join("depotcache"),
        ]
    }

    pub fn is_readonly(&self) -> Result<bool, String> {
        let metadata = fs::metadata(&self.path)
            .map_err(|e| format!("Failed to stat {}: {}", self.path.display(), e))?;
        Ok(metadata.permissions().readonly())
    }

    /// Atomic write with the read-only dance Steam leaves on some libraries.
    fn write_content(&self, current: &str, next: &str) -> Result<(), String> {
        let was_readonly = self.is_readonly()?;
        if was_readonly {
            let _ = self.set_readonly(false);
        }

        let write_result = crate::core::state_io::write_if_unchanged(
            &self.path,
            current.as_bytes(),
            next.as_bytes(),
        );

        if was_readonly {
            let _ = self.set_readonly(true);
        }
        write_result
    }

    fn set_readonly(&self, readonly: bool) -> Result<(), String> {
        let mut permissions = fs::metadata(&self.path)
            .map_err(|e| format!("Failed to stat {}: {}", self.path.display(), e))?
            .permissions();
        permissions.set_readonly(readonly);
        fs::set_permissions(&self.path, permissions).map_err(|e| {
            format!(
                "Failed to update permissions on {}: {}",
                self.path.display(),
                e
            )
        })
    }

    /// Replaces only the value of a VDF key line, keeping formatting.
    fn rewrite_value(line: &str, key: &str, new_value: &str) -> Result<String, String> {
        let caps = VALUE_REWRITE_RE
            .captures(line)
            .ok_or_else(|| format!("Line is not a valid VDF entry: {line:?}"))?;
        // Guard: never rewrite a different key than requested.
        let key_start = line.trim_start().trim_start_matches('"');
        if !key_start
            .to_ascii_lowercase()
            .starts_with(&key.to_ascii_lowercase())
        {
            return Err(format!(
                "VDF key mismatch: expected '{key}' in line {line:?}"
            ));
        }
        Ok(format!("{}\"{}\"{}", &caps[1], new_value, &caps[2]))
    }
}

/// Removes Steam download staging artifacts for `app_id` inside one
/// `steamapps` directory (`downloading/<app_id>`, `temp/<app_id>`, and
/// `downloading/state_<app_id>_*.patch`). Leaves installed game files under
/// `common/` and every other app's staging untouched.
pub fn clear_download_staging_in_steamapps(
    steamapps_dir: &Path,
    app_id: u32,
) -> Result<StagingCleanupStats, String> {
    let mut stats = StagingCleanupStats::default();
    let app_str = app_id.to_string();

    for sub in ["downloading", "temp"] {
        let target_dir = steamapps_dir.join(sub).join(&app_str);
        if target_dir.is_dir() {
            fs::remove_dir_all(&target_dir).map_err(|e| {
                format!(
                    "Failed to remove staging folder {}: {e}",
                    target_dir.display()
                )
            })?;
            stats.dirs_removed += 1;
        }
    }

    let downloading_dir = steamapps_dir.join("downloading");
    if downloading_dir.is_dir() {
        let patch_prefix = format!("state_{app_id}_");
        let entries = fs::read_dir(&downloading_dir).map_err(|e| {
            format!(
                "Failed to scan downloading folder {}: {e}",
                downloading_dir.display()
            )
        })?;
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            if lower.starts_with(&patch_prefix) && lower.ends_with(".patch") {
                fs::remove_file(&path).map_err(|e| {
                    format!("Failed to remove staging patch {}: {e}", path.display())
                })?;
                stats.files_removed += 1;
            }
        }
    }

    Ok(stats)
}

/// Clears download staging artifacts for `app_id` across every Steam library
/// folder (Steam may stage downloads in a different library than the install
/// target).
pub fn clear_download_staging_for_app(
    steam_path: &str,
    app_id: u32,
) -> Result<StagingCleanupStats, String> {
    let mut total = StagingCleanupStats::default();
    for library in SteamLibraryScanner::new(steam_path).discover_library_paths() {
        let steamapps = library.join("steamapps");
        if !steamapps.is_dir() {
            continue;
        }
        let part = clear_download_staging_in_steamapps(&steamapps, app_id)?;
        total.dirs_removed += part.dirs_removed;
        total.files_removed += part.files_removed;
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACF: &str = "\"AppState\"\n{\n\t\"appid\"\t\t\"730\"\n\t\"Universe\"\t\t\"1\"\n\t\"name\"\t\t\"Counter-Strike 2\"\n\t\"StateFlags\"\t\t\"4\"\n\t\"installdir\"\t\t\"Counter-Strike Global Offensive\"\n\t\"LastUpdated\"\t\t\"1723456789\"\n\t\"UpdateResult\"\t\t\"0\"\n\t\"SizeOnDisk\"\t\t\"38173519462\"\n\t\"buildid\"\t\t\"24537688\"\n\t\"TargetBuildID\"\t\t\"24537688\"\n\t\"LastOwner\"\t\t\"76561198000000000\"\n\t\"BytesToDownload\"\t\t\"0\"\n\t\"BytesDownloaded\"\t\t\"0\"\n\t\"AutoUpdateBehavior\"\t\t\"1\"\n\t\"AllowOtherDownloadsWhileRunning\"\t\t\"0\"\n\t\"ScheduledAutoUpdate\"\t\t\"0\"\n\t\"InstalledDepots\"\n\t{\n\t\t\"2347770\"\n\t\t{\n\t\t\t\"manifest\"\t\t\"2991528520052157173\"\n\t\t\t\"size\"\t\t\"38173519462\"\n\t\t}\n\t\t\"2347771\"\n\t\t{\n\t\t\t\"manifest\"\t\t\"8124921270987929782\"\n\t\t\t\"size\"\t\t\"0\"\n\t\t\t\"dlcappid\"\t\t\"0\"\n\t\t}\n\t}\n\t\"MountedDepots\"\n\t{\n\t\t\"2347770\"\t\t\"2991528520052157173\"\n\t}\n}\n";

    /// The build fields belong to Steam: a version apply states its target in
    /// the Lua pins only, and the ACF keeps describing what Steam installed.
    #[test]
    fn version_apply_has_no_acf_writer() {
        let content = "\"AppState\"\n{\n\t\"appid\"\t\t\"730\"\n\t\"buildid\"\t\t\"100\"\n\t\"TargetBuildID\"\t\t\"200\"\n}\n";
        let (build_id, target_build_id) = SteamAcfEditor::read_build_fields(content);
        assert_eq!(build_id.as_deref(), Some("100"));
        assert_eq!(target_build_id.as_deref(), Some("200"));

        // A manifest that never carried the keys reads as "absent", not as 0.
        let (build_id, target_build_id) =
            SteamAcfEditor::read_build_fields("\"AppState\"\n{\n\t\"appid\"\t\t\"730\"\n}\n");
        assert_eq!(build_id, None);
        assert_eq!(target_build_id, None);
    }

    #[test]
    fn reads_installed_depot_manifests_from_the_installed_depots_block() {
        let lines: Vec<String> = ACF.lines().map(str::to_string).collect();
        assert_eq!(
            SteamAcfEditor::installed_depot_manifest_in(&lines, 2347770).as_deref(),
            Some("2991528520052157173")
        );
        assert_eq!(
            SteamAcfEditor::installed_depot_manifest_in(&lines, 2347771).as_deref(),
            Some("8124921270987929782")
        );
        // Unknown depot → None; a "0" manifest never counts as installed.
        assert_eq!(
            SteamAcfEditor::installed_depot_manifest_in(&lines, 42),
            None
        );
        let zero = ACF.replace("\"8124921270987929782\"", "\"0\"");
        let lines: Vec<String> = zero.lines().map(str::to_string).collect();
        assert_eq!(
            SteamAcfEditor::installed_depot_manifest_in(&lines, 2347771),
            None
        );
        // No InstalledDepots block at all → None.
        let minimal = "\"AppState\"\n{\n\t\"appid\"\t\t\"730\"\n}\n";
        let lines: Vec<String> = minimal.lines().map(str::to_string).collect();
        assert_eq!(
            SteamAcfEditor::installed_depot_manifest_in(&lines, 2347770),
            None
        );
    }

    /// One depot whose declared GID is `532` and whose recorded size is `100`.
    const PHANTOM_ACF: &str = "\"AppState\"\n{\n\t\"appid\"\t\t\"4656000\"\n\t\"buildid\"\t\t\"25904038\"\n\t\"TargetBuildID\"\t\t\"26188740\"\n\t\"InstalledDepots\"\n\t{\n\t\t\"4656002\"\n\t\t{\n\t\t\t\"manifest\"\t\t\"532\"\n\t\t\t\"size\"\t\t\"100\"\n\t\t}\n\t}\n}\n";

    fn candidate(
        gid: &str,
        content_size: Option<u64>,
        modified_secs: u64,
    ) -> LocalManifestCandidate {
        LocalManifestCandidate {
            gid: gid.to_string(),
            content_size,
            modified: Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(modified_secs)),
        }
    }

    #[test]
    fn repairs_a_phantom_installed_gid_with_the_size_match() {
        let lines: Vec<String> = PHANTOM_ACF.lines().map(str::to_string).collect();
        let (out, repairs) = SteamAcfEditor::repair_installed_depots_in(
            &lines,
            |_, _| false,
            |depot_id| {
                assert_eq!(depot_id, 4656002);
                vec![
                    // Newer, but it describes a different (target) build.
                    candidate("4298777078523366725", Some(7), 20),
                    // What Steam actually installed: same size as the ACF.
                    candidate("5722240766019054112", Some(100), 10),
                ]
            },
        )
        .unwrap();

        assert_eq!(
            repairs,
            vec![InstalledDepotRepair {
                depot_id: 4656002,
                declared_gid: "532".to_string(),
                restored_gid: "5722240766019054112".to_string(),
            }]
        );
        let joined = out.join("\n");
        assert!(joined.contains("\"manifest\"\t\t\"5722240766019054112\""));
        assert!(joined.contains("\"size\"\t\t\"100\""));
        // Build fields are Steam's to update; a repair touches depots only.
        assert!(joined.contains("\"buildid\"\t\t\"25904038\""));
        assert!(joined.contains("\"TargetBuildID\"\t\t\"26188740\""));
    }

    #[test]
    fn repairs_with_the_newest_manifest_when_no_size_matches() {
        let lines: Vec<String> = PHANTOM_ACF.lines().map(str::to_string).collect();
        let (out, repairs) = SteamAcfEditor::repair_installed_depots_in(
            &lines,
            |_, _| false,
            |_| {
                vec![
                    candidate("11", Some(1), 10),
                    candidate("22", None, 30),
                    candidate("33", Some(2), 20),
                ]
            },
        )
        .unwrap();

        assert_eq!(repairs.len(), 1);
        assert_eq!(repairs[0].restored_gid, "22");
        // The chosen manifest carries no parsable size: leave Steam's number.
        assert!(out.join("\n").contains("\"size\"\t\t\"100\""));
    }

    #[test]
    fn leaves_a_resolvable_installed_gid_alone() {
        let lines: Vec<String> = PHANTOM_ACF.lines().map(str::to_string).collect();
        // The probe finds the declared GID on disk: no candidate scan at all.
        let (out, repairs) = SteamAcfEditor::repair_installed_depots_in(
            &lines,
            |_, gid| gid == "532",
            |_| panic!("a backed depot must not be scanned"),
        )
        .unwrap();

        assert!(repairs.is_empty());
        assert_eq!(out, lines);
    }

    #[test]
    fn reports_a_phantom_gid_that_no_local_manifest_can_back() {
        let lines: Vec<String> = PHANTOM_ACF.lines().map(str::to_string).collect();
        let (out, repairs) =
            SteamAcfEditor::repair_installed_depots_in(&lines, |_, _| false, |_| Vec::new())
                .unwrap();

        assert!(repairs.is_empty());
        assert_eq!(out, lines);
    }

    #[test]
    fn repair_round_trips_through_the_acf_file() {
        let directory = tempfile::tempdir().unwrap();
        let steam = directory.path();
        let depotcache = steam.join("depotcache");
        std::fs::create_dir_all(&depotcache).unwrap();
        std::fs::create_dir_all(steam.join("steamapps")).unwrap();
        // Two unparsable candidates: the decision falls back to newest, which is
        // enough to prove the file write path (read-only dance, atomic write).
        std::fs::write(depotcache.join("4656002_1111.manifest"), b"old").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        std::fs::write(depotcache.join("4656002_2222.manifest"), b"new").unwrap();
        let acf = steam.join("steamapps").join("appmanifest_4656000.acf");
        std::fs::write(&acf, PHANTOM_ACF).unwrap();

        let repairs = SteamAcfEditor::for_app(steam, 4656000)
            .repair_installed_depots(std::slice::from_ref(&depotcache))
            .unwrap();

        assert_eq!(repairs.len(), 1);
        assert_eq!(repairs[0].restored_gid, "2222");
        let written = std::fs::read_to_string(&acf).unwrap();
        assert!(written.contains("\"manifest\"\t\t\"2222\""));
    }

    #[test]
    fn depot_block_start_requires_standalone_key() {
        // A bare `"<depot>"` line opens a depot block…
        assert_eq!(
            SteamAcfEditor::standalone_depot_id("\t\"2347770\""),
            Some(2347770)
        );
        // …while a key-value line with the same digits is not one.
        assert_eq!(
            SteamAcfEditor::standalone_depot_id("\t\"2347770\"\t\t\"123\""),
            None
        );
        assert_eq!(SteamAcfEditor::standalone_depot_id("\t\"manifest\""), None);
    }

    #[test]
    fn repair_preserves_crlf_and_breaks_mtime_ties_by_gid() {
        let directory = tempfile::tempdir().unwrap();
        let steam = directory.path();
        let depotcache = steam.join("depotcache");
        std::fs::create_dir_all(&depotcache).unwrap();
        std::fs::create_dir_all(steam.join("steamapps")).unwrap();
        std::fs::write(depotcache.join("4656002_2222.manifest"), b"new").unwrap();
        let crlf_acf = PHANTOM_ACF.replace('\n', "\r\n");
        let acf = steam.join("steamapps").join("appmanifest_4656000.acf");
        std::fs::write(&acf, &crlf_acf).unwrap();

        let repairs = SteamAcfEditor::for_app(steam, 4656000)
            .repair_installed_depots(std::slice::from_ref(&depotcache))
            .unwrap();
        assert_eq!(repairs.len(), 1);
        let written = std::fs::read_to_string(&acf).unwrap();
        assert!(
            written.contains("\r\n"),
            "CRLF line endings must be preserved"
        );
        assert!(written.contains("\"manifest\"\t\t\"2222\"\r\n"));

        // Deterministic GID tie-break when mtime matches.
        let same_time = Some(SystemTime::UNIX_EPOCH);
        let entry = AcfDepotEntry {
            depot_id: 1,
            manifest_line: 0,
            manifest_gid: "999".into(),
            size_line: None,
            size: None,
        };
        let candidates = vec![
            LocalManifestCandidate {
                gid: "100".into(),
                content_size: None,
                modified: same_time,
            },
            LocalManifestCandidate {
                gid: "200".into(),
                content_size: None,
                modified: same_time,
            },
        ];
        let chosen = SteamAcfEditor::select_local_manifest(&entry, &candidates).unwrap();
        assert_eq!(chosen.gid, "200");
    }

    #[test]
    fn reset_stuck_update_state_sets_state_flags_6_and_target_build_0() {
        let directory = tempfile::tempdir().unwrap();
        let steam = directory.path();
        std::fs::create_dir_all(steam.join("steamapps")).unwrap();
        let acf_content = concat!(
            "\"AppState\"\r\n",
            "{\r\n",
            "\t\"appid\"\t\t\"1643320\"\r\n",
            "\t\"StateFlags\"\t\t\"4\"\r\n",
            "\t\"buildid\"\t\t\"27328483\"\r\n",
            "\t\"TargetBuildID\"\t\t\"27465765\"\r\n",
            "\t\"InstalledDepots\"\r\n",
            "\t{\r\n",
            "\t\t\"1643321\"\r\n",
            "\t\t{\r\n",
            "\t\t\t\"manifest\"\t\t\"3209184840178594215\"\r\n",
            "\t\t}\r\n",
            "\t}\r\n",
            "}\r\n"
        );
        let acf_path = steam.join("steamapps").join("appmanifest_1643320.acf");
        std::fs::write(&acf_path, acf_content).unwrap();

        let reset = SteamAcfEditor::for_app(steam, 1643320)
            .reset_stuck_update_state(1643320)
            .unwrap();
        assert!(reset.changed);
        assert_eq!(reset.previous_state_flags.as_deref(), Some("4"));
        assert_eq!(reset.previous_target_build_id.as_deref(), Some("27465765"));

        let written = std::fs::read_to_string(&acf_path).unwrap();
        assert!(written.contains("\t\"StateFlags\"\t\t\"6\"\r\n"));
        assert!(written.contains("\t\"TargetBuildID\"\t\t\"0\"\r\n"));
        assert!(written.contains("\t\"buildid\"\t\t\"27328483\"\r\n"));
        assert!(written.contains("\t\t\t\"manifest\"\t\t\"3209184840178594215\"\r\n"));
    }

    #[test]
    fn reset_stuck_update_state_rejects_torn_or_mismatched_acf() {
        let torn = vec![
            "\"AppState\"".to_string(),
            "{".to_string(),
            "\t\"StateFlags\"\t\t\"4\"".to_string(),
        ];
        assert!(SteamAcfEditor::reset_stuck_update_state_in(&torn, 1643320).is_err());

        let wrong_app: Vec<String> = ACF.lines().map(str::to_string).collect();
        assert!(SteamAcfEditor::reset_stuck_update_state_in(&wrong_app, 999999).is_err());
    }

    #[test]
    fn clear_download_staging_removes_only_target_app_artifacts() {
        let directory = tempfile::tempdir().unwrap();
        let steamapps = directory.path().join("steamapps");
        let dl_target = steamapps.join("downloading").join("1643320");
        let dl_other = steamapps.join("downloading").join("730");
        let temp_target = steamapps.join("temp").join("1643320");
        let temp_other = steamapps.join("temp").join("730");
        let common_target = steamapps.join("common").join("Stalker2");

        std::fs::create_dir_all(&dl_target).unwrap();
        std::fs::create_dir_all(&dl_other).unwrap();
        std::fs::create_dir_all(&temp_target).unwrap();
        std::fs::create_dir_all(&temp_other).unwrap();
        std::fs::create_dir_all(&common_target).unwrap();
        std::fs::write(dl_target.join("chunk.bin"), b"partial").unwrap();
        std::fs::write(temp_target.join("tmp.bin"), b"tmp").unwrap();
        std::fs::write(
            steamapps
                .join("downloading")
                .join("state_1643320_1643321.patch"),
            b"patch",
        )
        .unwrap();
        std::fs::write(
            steamapps.join("downloading").join("state_730_731.patch"),
            b"other-patch",
        )
        .unwrap();

        let stats = clear_download_staging_in_steamapps(&steamapps, 1643320).unwrap();
        assert_eq!(stats.dirs_removed, 2);
        assert_eq!(stats.files_removed, 1);
        assert!(!dl_target.exists());
        assert!(!temp_target.exists());
        assert!(!steamapps
            .join("downloading")
            .join("state_1643320_1643321.patch")
            .exists());
        assert!(dl_other.exists());
        assert!(temp_other.exists());
        assert!(steamapps
            .join("downloading")
            .join("state_730_731.patch")
            .exists());
        assert!(common_target.exists());
    }
}
