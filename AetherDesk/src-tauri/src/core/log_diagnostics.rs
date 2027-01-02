//! Sanitized on-disk diagnostic snapshots bundled into `AetherLogs_*.zip`.
//!
//! Runtime logs alone often miss the on-disk state that explains why Steam or
//! Aether took a decision (e.g. `StateFlags` / `InstalledDepots` in an ACF,
//! active vs commented `setManifestid` pins, missing `depotcache` manifests,
//! or an active setting in `settings.json` / `aethercore.toml`).
//!
//! Because users share `AetherLogs_*.zip` in public support channels, every
//! collector here strips secrets (depot decryption keys, access tokens,
//! e-tickets, API keys, credentials) and never includes binary `.manifest` or
//! backup payloads.

use crate::steam::library::SteamLibraryScanner;
use once_cell::sync::Lazy;
use regex::Regex;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Per-ACF size cap so a corrupted or unexpected file can never bloat the zip.
const MAX_ACF_BYTES: u64 = 512 * 1024;

static RE_ADDAPPID: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?i)\baddappid\s*\(\s*(\d+)\s*(?:,\s*([^)]*))?\)"#).expect("valid addappid regex")
});
static RE_ADDTOKEN: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"(?i)\baddtoken\s*\(\s*(\d+)"#).expect("valid addtoken regex"));
static RE_ADDTICKET: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?i)\badd(?:e?ticket|appticket)\s*\(\s*(\d+)"#).expect("valid addticket regex")
});
static RE_SETMANIFEST: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?i)\bsetManifestid\s*\(\s*(\d+)\s*,\s*["']?(\d+)["']?"#)
        .expect("valid setManifestid regex")
});

/// Key-name fragments treated as sensitive when sanitizing JSON/TOML configs.
const SENSITIVE_KEY_FRAGMENTS: &[&str] = &[
    "apikey",
    "api_key",
    "token",
    "secret",
    "password",
    "passwd",
    "auth",
    "bearer",
    "cookie",
    "credential",
    "webhook",
    "eticket",
    "decryption",
    "private_key",
    "privatekey",
    "license_key",
    "hubcap_key",
    "hubcapkey",
];

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LuaDepotEntry {
    pub id: u32,
    pub has_key: bool,
    pub has_token: bool,
    pub has_ticket: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LuaPinEntry {
    pub depot_id: u32,
    pub manifest_gid: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LuaFileSummary {
    pub filename: String,
    pub app_id: Option<u32>,
    pub size_bytes: u64,
    pub line_count: usize,
    pub depots: Vec<LuaDepotEntry>,
    pub active_pins: Vec<LuaPinEntry>,
    pub commented_pins: Vec<LuaPinEntry>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LuaSummaryReport {
    pub plugin_dir: String,
    pub file_count: usize,
    pub files: Vec<LuaFileSummary>,
}

/// Output of scanning `<steam_root>/config/stplug-in/*.lua`.
pub struct LuaSummaryBundle {
    pub report: LuaSummaryReport,
    /// All AppIDs referenced across all `.lua` files (both filename stems and
    /// `addappid(...)` entries). Used to gather both primary and sibling/shared
    /// `appmanifest_<id>.acf` files (e.g. Half-Life 2's 220 + 340/380/420).
    pub referenced_app_ids: BTreeSet<u32>,
}

/// Parses a single `.lua` file into a sanitized summary (never retaining keys,
/// tokens, or ticket strings) and inserts all referenced AppIDs into `ids`.
pub fn summarize_lua_source(
    filename: &str,
    content: &str,
    size_bytes: u64,
    referenced_ids: &mut BTreeSet<u32>,
) -> LuaFileSummary {
    let stem = filename.strip_suffix(".lua").unwrap_or(filename);
    let app_id = stem.parse::<u32>().ok();
    if let Some(id) = app_id {
        referenced_ids.insert(id);
    }

    let mut depots: BTreeMap<u32, LuaDepotEntry> = BTreeMap::new();
    let mut active_pins = Vec::new();
    let mut commented_pins = Vec::new();
    let mut line_count = 0usize;

    for raw_line in content.lines() {
        line_count += 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let is_commented = trimmed.starts_with("--");
        let body = if is_commented {
            trimmed.trim_start_matches('-').trim()
        } else {
            trimmed
        };

        if let Some(caps) = RE_SETMANIFEST.captures(body) {
            if let (Ok(depot_id), Some(gid)) = (caps[1].parse::<u32>(), caps.get(2)) {
                let pin = LuaPinEntry {
                    depot_id,
                    manifest_gid: gid.as_str().to_string(),
                };
                if is_commented {
                    commented_pins.push(pin);
                } else {
                    active_pins.push(pin);
                }
            }
            continue;
        }

        if is_commented {
            continue;
        }

        if let Some(caps) = RE_ADDAPPID.captures(body) {
            if let Ok(id) = caps[1].parse::<u32>() {
                referenced_ids.insert(id);
                let has_key = caps
                    .get(2)
                    .map(|m| {
                        // `addappid(id, flags, "hexkey")` carries a quoted key string.
                        let rest = m.as_str();
                        rest.contains('"') || rest.contains('\'')
                    })
                    .unwrap_or(false);
                let entry = depots.entry(id).or_insert(LuaDepotEntry {
                    id,
                    has_key: false,
                    has_token: false,
                    has_ticket: false,
                });
                entry.has_key |= has_key;
            }
        }

        if let Some(caps) = RE_ADDTOKEN.captures(body) {
            if let Ok(id) = caps[1].parse::<u32>() {
                referenced_ids.insert(id);
                let entry = depots.entry(id).or_insert(LuaDepotEntry {
                    id,
                    has_key: false,
                    has_token: false,
                    has_ticket: false,
                });
                entry.has_token = true;
            }
        }

        if let Some(caps) = RE_ADDTICKET.captures(body) {
            if let Ok(id) = caps[1].parse::<u32>() {
                referenced_ids.insert(id);
                let entry = depots.entry(id).or_insert(LuaDepotEntry {
                    id,
                    has_key: false,
                    has_token: false,
                    has_ticket: false,
                });
                entry.has_ticket = true;
            }
        }
    }

    active_pins.sort_by_key(|p| p.depot_id);
    commented_pins.sort_by_key(|p| p.depot_id);

    LuaFileSummary {
        filename: filename.to_string(),
        app_id,
        size_bytes,
        line_count,
        depots: depots.into_values().collect(),
        active_pins,
        commented_pins,
    }
}

/// Scans `<steam_root>/config/stplug-in/*.lua` and builds a sanitized summary.
pub fn collect_managed_lua_summary(steam_root: &Path) -> LuaSummaryBundle {
    let plugin_dir = steam_root.join("config").join("stplug-in");
    let mut referenced_app_ids = BTreeSet::new();
    let mut files = Vec::new();

    if let Ok(entries) = std::fs::read_dir(&plugin_dir) {
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("lua"))
            })
            .collect();
        paths.sort();

        for path in paths {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Ok(raw) = std::fs::read(&path) else {
                continue;
            };
            let size_bytes = raw.len() as u64;
            let content = String::from_utf8_lossy(&raw);
            files.push(summarize_lua_source(
                name,
                &content,
                size_bytes,
                &mut referenced_app_ids,
            ));
        }
    }

    let report = LuaSummaryReport {
        plugin_dir: plugin_dir.display().to_string(),
        file_count: files.len(),
        files,
    };

    LuaSummaryBundle {
        report,
        referenced_app_ids,
    }
}

/// Collects `appmanifest_<appid>.acf` for every managed/referenced AppID across
/// all discovered Steam library folders (`libraryfolders.vdf`).
pub fn collect_managed_acfs(
    steam_root: &Path,
    managed_app_ids: &BTreeSet<u32>,
) -> Vec<(String, Vec<u8>)> {
    if managed_app_ids.is_empty() {
        return Vec::new();
    }

    let libraries = SteamLibraryScanner::new(steam_root).discover_library_paths();
    let mut seen_names = BTreeSet::new();
    let mut collected = Vec::new();

    for (lib_idx, library) in libraries.iter().enumerate() {
        let steamapps = library.join("steamapps");
        if !steamapps.is_dir() {
            continue;
        }
        for app_id in managed_app_ids {
            let base_name = format!("appmanifest_{app_id}.acf");
            let path = steamapps.join(&base_name);
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if !meta.is_file() || meta.len() > MAX_ACF_BYTES {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let dest_name = if seen_names.insert(base_name.clone()) {
                base_name
            } else {
                // Keep duplicates visible when two Steam libraries both hold an
                // ACF for the same AppID.
                let alt = format!("lib{lib_idx}_appmanifest_{app_id}.acf");
                seen_names.insert(alt.clone());
                alt
            };
            collected.push((dest_name, bytes));
        }
    }

    collected
}

/// Lists `<steam_root>/depotcache/*` (filename, byte size, unix mtime) without
/// reading binary `.manifest` payloads.
pub fn build_depotcache_index(steam_root: &Path) -> Option<String> {
    let dir = steam_root.join("depotcache");
    let entries = std::fs::read_dir(&dir).ok()?;

    let mut rows: Vec<(String, u64, u64)> = Vec::new();
    let mut total_bytes: u64 = 0;

    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let size = meta.len();
        total_bytes = total_bytes.saturating_add(size);
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        rows.push((name.to_string(), size, mtime));
    }

    rows.sort_by(|a, b| a.0.cmp(&b.0));

    let mut out = String::new();
    out.push_str(&format!(
        "# depotcache_dir={}\n# files={} total_bytes={}\n# columns: filename\\tsize_bytes\\tmtime_unix\n",
        dir.display(),
        rows.len(),
        total_bytes
    ));
    for (name, size, mtime) in rows {
        out.push_str(&format!("{name}\t{size}\t{mtime}\n"));
    }
    Some(out)
}

/// Lists `<AetherData>/backup/` (relative path and byte size only, no binary
/// contents).
pub fn build_backup_index(backup_root: &Path) -> Option<String> {
    if !backup_root.is_dir() {
        return None;
    }

    let mut rows: Vec<(String, u64)> = Vec::new();
    let mut total_bytes: u64 = 0;
    walk_backup_dir(backup_root, &mut rows, &mut total_bytes);
    rows.sort_by(|a, b| a.0.cmp(&b.0));

    let mut out = String::new();
    out.push_str(&format!(
        "# backup_root={}\n# files={} total_bytes={}\n# columns: relative_path\\tsize_bytes\n",
        backup_root.display(),
        rows.len(),
        total_bytes
    ));
    for (rel, size) in rows {
        out.push_str(&format!("{rel}\t{size}\n"));
    }
    Some(out)
}

fn walk_backup_dir(root: &Path, rows: &mut Vec<(String, u64)>, total_bytes: &mut u64) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                // `entry.file_type()` does not follow symlinks/junctions, preventing cycles.
                stack.push(entry.path());
            } else if file_type.is_file() {
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                let path = entry.path();
                let rel = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                let size = meta.len();
                *total_bytes = total_bytes.saturating_add(size);
                rows.push((rel, size));
            }
        }
    }
}

/// Returns true when a configuration key name looks like it may hold a secret.
pub fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    SENSITIVE_KEY_FRAGMENTS
        .iter()
        .any(|frag| lower.contains(frag))
}

/// Recursively redacts sensitive string values inside a JSON object/array,
/// preserving empty strings, booleans, and numbers so diagnostics can still
/// distinguish "unset" from "configured".
pub fn sanitize_json_value(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let sanitized = map
                .into_iter()
                .map(|(k, v)| {
                    let next = if is_sensitive_key(&k) {
                        redact_leaf(v)
                    } else {
                        sanitize_json_value(v)
                    };
                    (k, next)
                })
                .collect();
            Value::Object(sanitized)
        }
        Value::Array(items) => Value::Array(items.into_iter().map(sanitize_json_value).collect()),
        other => other,
    }
}

fn redact_leaf(value: Value) -> Value {
    match value {
        Value::String(s) if s.is_empty() => Value::String(String::new()),
        Value::String(_) => Value::String("[REDACTED]".to_string()),
        Value::Object(map) => {
            Value::Object(map.into_iter().map(|(k, v)| (k, redact_leaf(v))).collect())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(redact_leaf).collect()),
        other => other,
    }
}

/// Sanitizes an `aethercore.toml` document by redacting any sensitive key
/// values while keeping structure and non-sensitive settings intact.
pub fn sanitize_toml_text(raw: &str) -> String {
    let Ok(mut doc) = raw.parse::<toml_edit::DocumentMut>() else {
        return "# failed to parse aethercore.toml; omitted for safety\n".to_string();
    };
    sanitize_toml_table(doc.as_table_mut());
    doc.to_string()
}

fn sanitize_toml_table(table: &mut toml_edit::Table) {
    for (key, item) in table.iter_mut() {
        let sensitive = is_sensitive_key(key.get());
        match item {
            toml_edit::Item::Table(sub) => sanitize_toml_table(sub),
            toml_edit::Item::Value(val) if sensitive => {
                if let Some(s) = val.as_str() {
                    if !s.is_empty() {
                        *val = toml_edit::Value::from("[REDACTED]");
                    }
                }
            }
            toml_edit::Item::Value(toml_edit::Value::InlineTable(inline)) => {
                for (ik, iv) in inline.iter_mut() {
                    if (sensitive || is_sensitive_key(ik.get()))
                        && iv.as_str().is_some_and(|s| !s.is_empty())
                    {
                        *iv = toml_edit::Value::from("[REDACTED]");
                    }
                }
            }
            _ => {}
        }
    }
}

/// Grace window (seconds) before flagging `aethercore/main.log` as stale
/// relative to Steam's own logs, avoiding false positives mid-startup.
const MAIN_LOG_STALE_GRACE_SECS: u64 = 15;

/// Upper bound when scanning the header of `aethercore/main.log` for the
/// `Steam folder:` line so a multi-megabyte log is never read in full.
const MAIN_LOG_HEADER_READ_BYTES: usize = 8 * 1024;

/// Maximum bytes included in `loaderErrorPreview`.
const LOADER_ERROR_PREVIEW_BYTES: usize = 512;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VcRedistReport {
    pub status: String,
    pub registry_installed: bool,
    pub registry_version: Option<String>,
    pub present_dlls: Vec<String>,
    pub missing_dlls: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DllHealthReport {
    pub xinput_present: bool,
    pub core_present: bool,
    pub payload_present: bool,
    pub loader_error_present: bool,
    pub loader_error_preview: Option<String>,
    pub main_log_present: bool,
    pub main_log_mtime_secs: Option<u64>,
    pub main_log_steam_folder: Option<String>,
    pub steam_path_matches: Option<bool>,
    pub steam_bootstrap_mtime_secs: Option<u64>,
    pub stale_relative_to_steam_logs: Option<bool>,
}

/// Classifies the VC++ 2015-2022 x64 redistributable state from probed facts.
pub fn classify_vc_redist(
    registry_installed: bool,
    registry_version: Option<String>,
    present_dlls: Vec<String>,
    missing_dlls: Vec<String>,
) -> VcRedistReport {
    let status = if missing_dlls.is_empty() && registry_installed {
        "ok"
    } else if present_dlls.is_empty() && !registry_installed {
        "missing"
    } else {
        "partial"
    };
    VcRedistReport {
        status: status.to_string(),
        registry_installed,
        registry_version,
        present_dlls,
        missing_dlls,
    }
}

/// Probes the host Windows installation for VC++ 2015-2022 x64 runtime DLLs
/// and the official registry marker.
pub fn probe_vc_redist_x64() -> VcRedistReport {
    #[cfg(target_os = "windows")]
    {
        use winreg::enums::HKEY_LOCAL_MACHINE;
        use winreg::RegKey;

        let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
        let (registry_installed, registry_version) = hklm
            .open_subkey(r"SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64")
            .ok()
            .map(|key| {
                let installed: u32 = key.get_value("Installed").unwrap_or(0);
                let version: Option<String> = key.get_value("Version").ok();
                (installed == 1, version)
            })
            .unwrap_or((false, None));

        let system_root = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let sys32 = system_root.join("System32");

        let mut present_dlls = Vec::new();
        let mut missing_dlls = Vec::new();
        for dll in ["vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll"] {
            if sys32.join(dll).is_file() {
                present_dlls.push(dll.to_string());
            } else {
                missing_dlls.push(dll.to_string());
            }
        }
        classify_vc_redist(
            registry_installed,
            registry_version,
            present_dlls,
            missing_dlls,
        )
    }
    #[cfg(not(target_os = "windows"))]
    {
        VcRedistReport {
            status: "non_windows".to_string(),
            registry_installed: false,
            registry_version: None,
            present_dlls: Vec::new(),
            missing_dlls: Vec::new(),
        }
    }
}

fn file_mtime_secs(path: &Path) -> Option<u64> {
    std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
}

fn read_bounded_utf8(path: &Path, max_bytes: usize) -> Option<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; max_bytes];
    let n = file.read(&mut buf).ok()?;
    buf.truncate(n);
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn normalize_comparable_path(raw: &str) -> String {
    raw.trim()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

fn parse_main_log_steam_folder(main_log: &Path) -> Option<String> {
    let head = read_bounded_utf8(main_log, MAIN_LOG_HEADER_READ_BYTES)?;
    for line in head.lines().take(40) {
        if let Some((_, rest)) = line.split_once("Steam folder:") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Returns true when Steam's own logs are strictly newer than `aethercore/main.log`
/// beyond the startup grace window, indicating the DLL did not load on the latest launch.
pub fn is_main_log_stale(main_log_mtime: Option<u64>, steam_log_mtime: Option<u64>) -> bool {
    match (main_log_mtime, steam_log_mtime) {
        (Some(main_ts), Some(steam_ts)) => {
            steam_ts > main_ts.saturating_add(MAIN_LOG_STALE_GRACE_SECS)
        }
        _ => false,
    }
}

/// Collects on-disk health signals for AetherDLL inside `steam_root`.
pub fn collect_dll_health(steam_root: &Path) -> DllHealthReport {
    let xinput_present = steam_root.join("xinput1_4.dll").is_file();
    let core_present = steam_root.join("AetherCore.dll").is_file();
    let payload_present = steam_root.join("AetherPayload.dll").is_file();

    let aethercore_dir = steam_root.join("aethercore");
    let loader_error_path = aethercore_dir.join("loader_error.log");
    let loader_error_present = loader_error_path.is_file();
    let loader_error_preview = if loader_error_present {
        read_bounded_utf8(&loader_error_path, LOADER_ERROR_PREVIEW_BYTES)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    } else {
        None
    };

    let main_log_path = aethercore_dir.join("main.log");
    let main_log_present = main_log_path.is_file();
    let main_log_mtime_secs = if main_log_present {
        file_mtime_secs(&main_log_path)
    } else {
        None
    };
    let main_log_steam_folder = if main_log_present {
        parse_main_log_steam_folder(&main_log_path)
    } else {
        None
    };

    let expected_norm = normalize_comparable_path(&steam_root.to_string_lossy());
    let steam_path_matches = main_log_steam_folder
        .as_deref()
        .map(|logged| normalize_comparable_path(logged) == expected_norm);

    let steam_logs_dir = steam_root.join("logs");
    let bootstrap_ts = file_mtime_secs(&steam_logs_dir.join("bootstrap_log.txt"));
    let console_ts = file_mtime_secs(&steam_logs_dir.join("console_log.txt"));
    let steam_bootstrap_mtime_secs = match (bootstrap_ts, console_ts) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };

    let stale_relative_to_steam_logs = match (main_log_mtime_secs, steam_bootstrap_mtime_secs) {
        (Some(m), Some(s)) => Some(is_main_log_stale(Some(m), Some(s))),
        _ => None,
    };

    DllHealthReport {
        xinput_present,
        core_present,
        payload_present,
        loader_error_present,
        loader_error_preview,
        main_log_present,
        main_log_mtime_secs,
        main_log_steam_folder,
        steam_path_matches,
        steam_bootstrap_mtime_secs,
        stale_relative_to_steam_logs,
    }
}

/// Emits a structured diagnostic summary to `desk.log` so runtime dependency
/// gaps and DLL injection failures are visible immediately without raw log diffing.
pub fn log_runtime_and_dll_health(
    vc: &VcRedistReport,
    dll: Option<&DllHealthReport>,
    context: &str,
) {
    if vc.status == "ok" || vc.status == "non_windows" {
        crate::desk_log_info!(
            "diagnostics",
            "[{}] VC++ x64 runtime: {} (registry={}, dlls={}/3)",
            context,
            vc.status,
            vc.registry_version.as_deref().unwrap_or("none"),
            vc.present_dlls.len()
        );
    } else {
        crate::desk_log_warn!(
            "diagnostics",
            "[{}] VC++ x64 runtime: {} (registry_installed={}, missing_dlls={:?}) — install https://aka.ms/vs/17/release/vc_redist.x64.exe",
            context,
            vc.status,
            vc.registry_installed,
            vc.missing_dlls
        );
    }

    if let Some(d) = dll {
        let mut issues: Vec<String> = Vec::new();
        if !d.xinput_present || !d.core_present || !d.payload_present {
            issues.push(format!(
                "missing_dlls(xinput={}, core={}, payload={})",
                d.xinput_present, d.core_present, d.payload_present
            ));
        }
        if d.loader_error_present {
            let preview = d
                .loader_error_preview
                .as_deref()
                .unwrap_or("<empty>")
                .replace(['\r', '\n'], " | ");
            issues.push(format!("loader_error.log present: {preview}"));
        }
        if d.steam_path_matches == Some(false) {
            issues.push(format!(
                "main.log Steam folder mismatch (logged={})",
                d.main_log_steam_folder.as_deref().unwrap_or("<unknown>")
            ));
        }
        if d.stale_relative_to_steam_logs == Some(true) {
            issues.push("aethercore/main.log is older than Steam logs (DLL may not have loaded on latest Steam launch)".to_string());
        }

        if issues.is_empty() {
            crate::desk_log_info!(
                "diagnostics",
                "[{}] AetherDLL health: ok (dlls=3/3, main_log={}, steam_path_matches={:?})",
                context,
                d.main_log_present,
                d.steam_path_matches
            );
        } else {
            crate::desk_log_warn!(
                "diagnostics",
                "[{}] AetherDLL health anomalies: {}",
                context,
                issues.join("; ")
            );
        }
    }
}

/// Builds `env_and_config.json`: AetherDesk version, OS info, Steam library
/// folders, sanitized `settings.json`, sanitized `aethercore.toml`, VC++ x64
/// runtime probe, and AetherDLL on-disk health.
pub fn build_env_and_config_snapshot(
    steam_root: &Path,
    config_dir: &Path,
    aether_desk_version: &str,
) -> Value {
    let libraries: Vec<String> = SteamLibraryScanner::new(steam_root)
        .discover_library_paths()
        .into_iter()
        .map(|p| p.display().to_string())
        .collect();

    let settings_path = config_dir.join("settings.json");
    let settings_value = std::fs::read_to_string(&settings_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .map(sanitize_json_value)
        .unwrap_or(Value::Null);

    let toml_candidates = [
        config_dir.join("aethercore.toml"),
        steam_root.join("aethercore").join("aethercore.toml"),
    ];
    let (aethercore_toml_source, aethercore_toml) = toml_candidates
        .iter()
        .find_map(|p| {
            std::fs::read_to_string(p).ok().map(|raw| {
                (
                    Some(p.display().to_string()),
                    Some(sanitize_toml_text(&raw)),
                )
            })
        })
        .unwrap_or((None, None));

    let vc_redist = probe_vc_redist_x64();
    let dll_health = collect_dll_health(steam_root);

    json!({
        "aetherDeskVersion": aether_desk_version,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "osLongVersion": sysinfo::System::long_os_version(),
        "steamPath": steam_root.display().to_string(),
        "steamLibraries": libraries,
        "vcRedist": vc_redist,
        "dllHealth": dll_health,
        "settings": settings_value,
        "aethercoreTomlSource": aethercore_toml_source,
        "aethercoreToml": aethercore_toml,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn lua_summary_strips_keys_tokens_and_tickets_and_tracks_pins() {
        let src = r#"
addappid(220)
addappid(221, 1, "deadbeef0123456789abcdef0123456789abcdef0123456789abcdef01234567")
addappid(340, 1, "secret_key_value_that_must_never_leak")
addtoken(220, "super_secret_access_token_12345")
addticket(220, "super_secret_eticket_payload")
setManifestid(221, "4622516436473900521")
-- setManifestid(222, "6432688940779947022")
"#;
        let mut ids = BTreeSet::new();
        let summary = summarize_lua_source("220.lua", src, src.len() as u64, &mut ids);

        assert_eq!(summary.app_id, Some(220));
        assert!(ids.contains(&220));
        assert!(ids.contains(&221));
        assert!(ids.contains(&340));

        let json_text = serde_json::to_string(&summary).unwrap();
        assert!(!json_text.contains("deadbeef"));
        assert!(!json_text.contains("secret_key_value"));
        assert!(!json_text.contains("super_secret_access_token"));
        assert!(!json_text.contains("super_secret_eticket"));

        assert_eq!(summary.active_pins.len(), 1);
        assert_eq!(summary.active_pins[0].depot_id, 221);
        assert_eq!(summary.active_pins[0].manifest_gid, "4622516436473900521");
        assert_eq!(summary.commented_pins.len(), 1);
        assert_eq!(summary.commented_pins[0].depot_id, 222);

        let d220 = summary.depots.iter().find(|d| d.id == 220).unwrap();
        assert!(!d220.has_key);
        assert!(d220.has_token);
        assert!(d220.has_ticket);

        let d221 = summary.depots.iter().find(|d| d.id == 221).unwrap();
        assert!(d221.has_key);
    }

    #[test]
    fn json_and_toml_sanitizers_redact_secrets_but_keep_flags_and_empty_strings() {
        let raw_json = json!({
            "steamPath": "F:\\Steam",
            "hubcapApiKey": "hc_live_secret_123",
            "emptyToken": "",
            "nested": {
                "authHeader": "Bearer xyz",
                "enabled": true
            }
        });
        let sanitized = sanitize_json_value(raw_json);
        assert_eq!(sanitized["steamPath"], "F:\\Steam");
        assert_eq!(sanitized["hubcapApiKey"], "[REDACTED]");
        assert_eq!(sanitized["emptyToken"], "");
        assert_eq!(sanitized["nested"]["authHeader"], "[REDACTED]");
        assert_eq!(sanitized["nested"]["enabled"], true);

        let raw_toml = r#"
[logging]
level = "debug"

[hubcap]
api_key = "hc_secret_abc"
empty_token = ""
enabled = true
"#;
        let out_toml = sanitize_toml_text(raw_toml);
        assert!(!out_toml.contains("hc_secret_abc"));
        assert!(out_toml.contains("level = \"debug\""));
        assert!(out_toml.contains("api_key = \"[REDACTED]\""));
        assert!(out_toml.contains("empty_token = \"\""));
        assert!(out_toml.contains("enabled = true"));
    }

    #[test]
    fn collects_managed_acfs_depotcache_and_backup_index() {
        let dir = TempDir::new().unwrap();
        let steam = dir.path().join("Steam");
        let steamapps = steam.join("steamapps");
        let plugin = steam.join("config").join("stplug-in");
        let depotcache = steam.join("depotcache");
        let backup = dir.path().join("AetherData").join("backup").join("220");

        std::fs::create_dir_all(&steamapps).unwrap();
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::create_dir_all(&depotcache).unwrap();
        std::fs::create_dir_all(&backup).unwrap();

        std::fs::write(plugin.join("220.lua"), "addappid(220)\naddappid(340)\n").unwrap();
        std::fs::write(steamapps.join("appmanifest_220.acf"), "\"AppState\" {}").unwrap();
        std::fs::write(steamapps.join("appmanifest_340.acf"), "\"AppState\" {}").unwrap();
        std::fs::write(steamapps.join("appmanifest_999.acf"), "\"AppState\" {}").unwrap();
        std::fs::write(depotcache.join("221_12345.manifest"), b"binarydata").unwrap();
        std::fs::write(backup.join("stats.bin"), b"12345").unwrap();
        let deep_crack_dir = backup
            .join("crack")
            .join("SinglePlayer")
            .join("Binaries")
            .join("Win32");
        std::fs::create_dir_all(&deep_crack_dir).unwrap();
        std::fs::write(deep_crack_dir.join("steam_api.dll"), b"abcdef").unwrap();

        let lua_bundle = collect_managed_lua_summary(&steam);
        assert_eq!(lua_bundle.report.file_count, 1);

        let acfs = collect_managed_acfs(&steam, &lua_bundle.referenced_app_ids);
        let acf_names: Vec<&str> = acfs.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            acf_names,
            vec!["appmanifest_220.acf", "appmanifest_340.acf"]
        );

        let dc_index = build_depotcache_index(&steam).unwrap();
        assert!(dc_index.contains("221_12345.manifest\t10\t"));

        let bk_index = build_backup_index(&dir.path().join("AetherData").join("backup")).unwrap();
        assert!(bk_index.contains("220/stats.bin\t5"));
        assert!(bk_index.contains("220/crack/SinglePlayer/Binaries/Win32/steam_api.dll\t6"));
    }

    #[test]
    fn vc_redist_classification_handles_ok_partial_and_missing() {
        let ok = classify_vc_redist(
            true,
            Some("v14.42.34433.00".into()),
            vec![
                "vcruntime140.dll".into(),
                "vcruntime140_1.dll".into(),
                "msvcp140.dll".into(),
            ],
            vec![],
        );
        assert_eq!(ok.status, "ok");

        let partial = classify_vc_redist(
            true,
            Some("v14.40.0.0".into()),
            vec!["vcruntime140.dll".into()],
            vec!["vcruntime140_1.dll".into(), "msvcp140.dll".into()],
        );
        assert_eq!(partial.status, "partial");

        let missing = classify_vc_redist(
            false,
            None,
            vec![],
            vec![
                "vcruntime140.dll".into(),
                "vcruntime140_1.dll".into(),
                "msvcp140.dll".into(),
            ],
        );
        assert_eq!(missing.status, "missing");
    }

    #[test]
    fn dll_health_detects_path_mismatch_staleness_and_loader_error() {
        let dir = TempDir::new().unwrap();
        let steam = dir.path().join("Steam");
        let aethercore = steam.join("aethercore");
        let steam_logs = steam.join("logs");
        std::fs::create_dir_all(&aethercore).unwrap();
        std::fs::create_dir_all(&steam_logs).unwrap();

        std::fs::write(steam.join("xinput1_4.dll"), b"dll").unwrap();
        std::fs::write(steam.join("AetherCore.dll"), b"dll").unwrap();
        std::fs::write(steam.join("AetherPayload.dll"), b"dll").unwrap();
        std::fs::write(
            aethercore.join("loader_error.log"),
            "[2026-12-28 17:00:00.000] [ERROR] win32_error=4551 hint=blocked_by_smart_app_control_or_wdac\n",
        )
        .unwrap();
        std::fs::write(
            aethercore.join("main.log"),
            "[2026-12-27 17:02:48.116] [INFO ] [Main] Steam folder: C:\\Program Files (x86)\\Steam\n",
        )
        .unwrap();

        let report = collect_dll_health(&steam);
        assert!(report.xinput_present);
        assert!(report.core_present);
        assert!(report.payload_present);
        assert!(report.loader_error_present);
        assert!(report
            .loader_error_preview
            .as_deref()
            .unwrap_or("")
            .contains("win32_error=4551"));
        assert!(report.main_log_present);
        assert_eq!(
            report.main_log_steam_folder.as_deref(),
            Some("C:\\Program Files (x86)\\Steam")
        );
        assert_eq!(report.steam_path_matches, Some(false));

        // Matching Steam folder (case-insensitive, trailing slash normalized)
        std::fs::write(
            aethercore.join("main.log"),
            format!(
                "[2026-12-28 17:05:00.000] [INFO ] [Main] Steam folder: {}\\\n",
                steam.display()
            ),
        )
        .unwrap();
        let matched = collect_dll_health(&steam);
        assert_eq!(matched.steam_path_matches, Some(true));

        // Staleness check honours the 15s startup grace window
        assert!(!is_main_log_stale(Some(1000), Some(1010)));
        assert!(!is_main_log_stale(Some(1000), Some(1015)));
        assert!(is_main_log_stale(Some(1000), Some(1016)));
        assert!(!is_main_log_stale(None, Some(1016)));
    }
}
