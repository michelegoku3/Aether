//! Minimal read-only reader for Steam's AppInfo cache (`appcache/appinfo/*.vdf`
//! sharded v30 buckets, with fallback to legacy monolithic `appcache/appinfo.vdf` v29).
//!
//! Used to surface per-depot host compatibility hints (`oslist`, `osarch`,
//! `oscpu`, `steamdeck`, `realm`, `lowviolence`) in the Manual Change Version
//! editor, and to read Steam Cloud UFS (`ufs.savefiles`, `ufs.rootoverrides`),
//! `config.installdir`, and `common.name` for automatic save-path discovery.
//! Any missing, unknown-version, or truncated file fails open (`None` / empty)
//! so callers never block on incomplete local cache state.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use serde::{Deserialize, Serialize};

const APPINFO_V29_MAGIC: u32 = 0x0756_4429;
const APPINFO_V30_MAGIC: u32 = 0x0756_442A;
const HEADER_LEN: usize = 16;
const ENTRY_META_LEN: usize = 60;
const V30_HEADER_LEN: usize = 44;
const V30_ENTRY_LEN: usize = 80;
const V30_KV_SHA1_LEN: usize = 20;
const MAX_ENTRY_BYTES: usize = 16 * 1024 * 1024;
const MAX_STRING_TABLE_BYTES: usize = 16 * 1024 * 1024;
const MAX_KV_DEPTH: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DepotHostSkipReason {
    WrongOs,
    WrongArch,
    WrongCpu,
    SteamDeckOnly,
    WrongRealm,
    LowViolence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DepotHostSkip {
    pub reason: DepotHostSkipReason,
    /// Compact pill label shown next to the depot ID (`32-bit`, `Linux`, `macOS`, `Steam Deck`).
    pub label: String,
    /// Human-readable explanation shown in the unlock confirmation popup and tooltip.
    pub detail: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DepotConfigInfo {
    pub os_list: String,
    pub os_arch: String,
    pub os_cpu: String,
    pub steam_deck: String,
    pub realm: String,
    pub low_violence: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UfsPathTransform {
    pub find: String,
    pub replace: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UfsSaveFileRule {
    pub root: String,
    pub path: String,
    pub pattern: String,
    pub recursive: bool,
    /// Platform names declared on this rule (e.g., `["Windows"]`, `["all"]`).
    /// Empty means no platform restriction was declared (applies to all platforms).
    pub platforms: Vec<String>,
}

impl UfsSaveFileRule {
    /// Returns `true` when this savefile rule targets Windows (no restriction,
    /// `"all"`, or `"windows"`, matched case-insensitively).
    pub fn applies_to_windows(&self) -> bool {
        if self.platforms.is_empty() {
            return true;
        }
        self.platforms.iter().any(|entry| {
            entry.split(',').map(str::trim).any(|token| {
                token.eq_ignore_ascii_case("all") || token.eq_ignore_ascii_case("windows")
            })
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UfsRootOverride {
    pub root: String,
    pub os: String,
    pub os_compare: String,
    pub use_instead: String,
    pub add_path: String,
    pub path_transforms: Vec<UfsPathTransform>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppUfsConfig {
    pub name: Option<String>,
    pub install_dir: Option<String>,
    pub savefiles: Vec<UfsSaveFileRule>,
    pub root_overrides: Vec<UfsRootOverride>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostTarget {
    pub host_os: &'static str,
    pub host_realm: &'static str,
    pub host_is_64bit: bool,
    pub host_is_arm: bool,
    pub host_is_steam_deck: bool,
    pub host_allow_low_violence: bool,
}

impl HostTarget {
    pub fn current() -> Self {
        let steam_deck = std::env::var("SteamDeck")
            .map(|v| is_truthy_flag(&v))
            .unwrap_or(false);
        Self {
            host_os: if cfg!(target_os = "windows") {
                "windows"
            } else if cfg!(target_os = "macos") {
                "macos"
            } else {
                "linux"
            },
            host_realm: "steamglobal",
            host_is_64bit: cfg!(target_pointer_width = "64"),
            host_is_arm: cfg!(target_arch = "aarch64"),
            host_is_steam_deck: steam_deck,
            host_allow_low_violence: false,
        }
    }
}

pub fn is_truthy_flag(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed == "1" || trimmed.eq_ignore_ascii_case("true") || trimmed.eq_ignore_ascii_case("yes")
}

pub fn list_allows_value(list: &str, expected: &str) -> bool {
    let trimmed_list = list.trim();
    let trimmed_expected = expected.trim();
    if trimmed_list.is_empty() || trimmed_expected.is_empty() {
        return true;
    }
    trimmed_list
        .split(',')
        .map(str::trim)
        .any(|token| !token.is_empty() && token.eq_ignore_ascii_case(trimmed_expected))
}

pub fn os_list_allows_host(os_list: &str, host: &str) -> bool {
    list_allows_value(os_list, host)
}

pub fn realm_allows_host(realm: &str, host_realm: &str) -> bool {
    list_allows_value(realm, host_realm)
}

fn is_arm_cpu_token(token: &str) -> bool {
    token.eq_ignore_ascii_case("arm")
        || token.eq_ignore_ascii_case("arm64")
        || token.eq_ignore_ascii_case("aarch64")
        || token.eq_ignore_ascii_case("arm64ec")
}

fn is_x86_or_x64_cpu_token(token: &str) -> bool {
    token.eq_ignore_ascii_case("x86")
        || token.eq_ignore_ascii_case("i386")
        || token.eq_ignore_ascii_case("i686")
        || token.eq_ignore_ascii_case("x64")
        || token.eq_ignore_ascii_case("x86_64")
        || token.eq_ignore_ascii_case("amd64")
}

pub fn os_cpu_allows_host(os_cpu: &str, host_is_arm: bool, host_is_64bit: bool) -> bool {
    let trimmed = os_cpu.trim();
    if trimmed.is_empty() {
        return true;
    }
    let mut saw_known_token = false;
    for token in trimmed.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        if is_arm_cpu_token(token) {
            saw_known_token = true;
            if host_is_arm {
                return true;
            }
        } else if is_x86_or_x64_cpu_token(token) {
            saw_known_token = true;
            let requires_64 = token.eq_ignore_ascii_case("x64")
                || token.eq_ignore_ascii_case("x86_64")
                || token.eq_ignore_ascii_case("amd64");
            if !host_is_arm && (!requires_64 || host_is_64bit) {
                return true;
            }
        }
    }
    !saw_known_token
}

fn format_realm_label(realm: &str) -> String {
    let trimmed = realm.trim();
    if trimmed.eq_ignore_ascii_case("steamchina") {
        "Steam China".to_string()
    } else if trimmed.eq_ignore_ascii_case("steamglobal") {
        "Steam Global".to_string()
    } else if trimmed.is_empty() {
        "Other Realm".to_string()
    } else {
        trimmed.to_string()
    }
}

fn format_os_label(os_list: &str) -> String {
    let tokens: Vec<String> = os_list
        .split(',')
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(|token| match token.to_ascii_lowercase().as_str() {
            "macos" => "macOS".to_string(),
            "linux" => "Linux".to_string(),
            "windows" => "Windows".to_string(),
            other => other.to_string(),
        })
        .collect();
    if tokens.is_empty() {
        "Other OS".to_string()
    } else {
        tokens.join(", ")
    }
}

/// Evaluates whether a depot is non-applicable on `host` given the full map of
/// depot configs cached for that app.
pub fn evaluate_depot_skip(
    depot_id: u32,
    configs: &HashMap<u32, DepotConfigInfo>,
    host: HostTarget,
) -> Option<DepotHostSkip> {
    let cfg = configs.get(&depot_id)?;
    if !os_list_allows_host(&cfg.os_list, host.host_os) {
        let label = format_os_label(&cfg.os_list);
        let host_label = format_os_label(host.host_os);
        return Some(DepotHostSkip {
            reason: DepotHostSkipReason::WrongOs,
            label: label.clone(),
            detail: format!(
                "Depot {depot_id} targets {label}, while this PC runs {host_label}. Steam and AetherDLL skip this depot automatically."
            ),
        });
    }
    if !realm_allows_host(&cfg.realm, host.host_realm) {
        let label = format_realm_label(&cfg.realm);
        return Some(DepotHostSkip {
            reason: DepotHostSkipReason::WrongRealm,
            label: label.clone(),
            detail: format!(
                "Depot {depot_id} targets the {label} realm, while this client uses global Steam. AetherDLL skips this depot automatically."
            ),
        });
    }
    if !host.host_allow_low_violence && is_truthy_flag(&cfg.low_violence) {
        return Some(DepotHostSkip {
            reason: DepotHostSkipReason::LowViolence,
            label: "Low Violence".to_string(),
            detail: format!(
                "Depot {depot_id} is a censored low-violence build. AetherDLL skips this depot automatically on standard clients."
            ),
        });
    }
    if !host.host_is_steam_deck && is_truthy_flag(&cfg.steam_deck) {
        return Some(DepotHostSkip {
            reason: DepotHostSkipReason::SteamDeckOnly,
            label: "Steam Deck".to_string(),
            detail: format!(
                "Depot {depot_id} targets Steam Deck hardware. Steam and AetherDLL skip this depot automatically on desktop."
            ),
        });
    }
    if !os_cpu_allows_host(&cfg.os_cpu, host.host_is_arm, host.host_is_64bit) {
        let label = if !host.host_is_arm {
            "ARM".to_string()
        } else {
            cfg.os_cpu.trim().to_string()
        };
        return Some(DepotHostSkip {
            reason: DepotHostSkipReason::WrongCpu,
            label: label.clone(),
            detail: format!(
                "Depot {depot_id} targets {label} CPUs, which does not match this PC architecture. AetherDLL skips this depot automatically."
            ),
        });
    }
    let arch = cfg.os_arch.trim();
    if host.host_is_64bit {
        let has_64bit_sibling = configs.values().any(|entry| entry.os_arch.trim() == "64");
        if has_64bit_sibling && arch == "32" {
            return Some(DepotHostSkip {
                reason: DepotHostSkipReason::WrongArch,
                label: "32-bit".to_string(),
                detail: format!(
                    "Depot {depot_id} targets 32-bit Windows, while a 64-bit depot is present for this game. Steam and AetherDLL skip this depot automatically on 64-bit Windows."
                ),
            });
        }
    } else if arch == "64" {
        return Some(DepotHostSkip {
            reason: DepotHostSkipReason::WrongArch,
            label: "64-bit".to_string(),
            detail: format!(
                "Depot {depot_id} targets 64-bit Windows, while this system is 32-bit."
            ),
        });
    }
    None
}

/// Annotates `rows` in place with host compatibility hints from
/// `<steam_root>/appcache/appinfo.vdf`. Malformed syntax rows (`issue.is_some()`)
/// keep `host_skip: None` so repair warnings always take precedence, and an
/// absent or incomplete `appinfo.vdf` fails open without modifying any row.
pub fn annotate_manifest_rows(
    steam_root: &Path,
    app_id: u32,
    rows: &mut [crate::manifest::pins::LuaManifestRow],
) {
    if rows.is_empty() || app_id == 0 {
        return;
    }
    let configs = read_app_depot_configs(steam_root, app_id);
    if configs.is_empty() {
        return;
    }
    let host = HostTarget::current();
    let mut flagged: Vec<String> = Vec::new();
    for row in rows.iter_mut() {
        if row.issue.is_some() {
            row.host_skip = None;
            continue;
        }
        row.host_skip = evaluate_depot_skip(row.app_id, &configs, host);
        if let Some(skip) = &row.host_skip {
            flagged.push(format!("{}:{}", row.app_id, skip.label));
        }
    }
    if flagged.is_empty() {
        crate::desk_log_debug!(
            "steam",
            "Host depot hints for {}: all {} row(s) match host ({}, 64bit={}, deck={})",
            crate::core::logger::format_appid(app_id),
            rows.len(),
            host.host_os,
            host.host_is_64bit,
            host.host_is_steam_deck
        );
    } else {
        crate::desk_log_info!(
            "steam",
            "Host depot hints for {}: {} of {} row(s) marked non-host ({}, 64bit={}, deck={}): [{}]",
            crate::core::logger::format_appid(app_id),
            flagged.len(),
            rows.len(),
            host.host_os,
            host.host_is_64bit,
            host.host_is_steam_deck,
            flagged.join(", ")
        );
    }
}

/// Reads Steam's AppInfo cache (`appcache/appinfo/*.vdf` v30 or fallback
/// `appcache/appinfo.vdf` v29) and returns `depots/<id>/config` for
/// `target_app_id`. Returns an empty map when the cache is absent, mid-write,
/// unsupported, or does not contain `target_app_id`.
pub fn read_app_depot_configs(
    steam_root: &Path,
    target_app_id: u32,
) -> HashMap<u32, DepotConfigInfo> {
    if target_app_id == 0 {
        return HashMap::new();
    }
    match read_app_depot_configs_from_root(steam_root, target_app_id) {
        Ok((outcome, map)) => {
            crate::desk_log_debug!(
                "steam",
                "Read {} for {}: {} depot config(s) found (buckets_scanned={}, buckets_skipped={})",
                outcome.source,
                crate::core::logger::format_appid(target_app_id),
                map.len(),
                outcome.buckets_scanned,
                outcome.buckets_skipped
            );
            map
        }
        Err(reason) => {
            crate::desk_log_debug!(
                "steam",
                "Skipped appinfo host hints for {}: {}",
                crate::core::logger::format_appid(target_app_id),
                reason
            );
            HashMap::new()
        }
    }
}

/// Reads Steam's AppInfo cache and returns Steam Cloud UFS rules,
/// `config.installdir`, and `common.name` for a single `target_app_id`.
/// Fails open (`None`) when the cache is absent, unreadable, or lacks the app.
pub fn read_app_ufs_config(steam_root: &Path, target_app_id: u32) -> Option<AppUfsConfig> {
    if target_app_id == 0 {
        return None;
    }
    read_apps_ufs_configs(steam_root, &[target_app_id]).remove(&target_app_id)
}

/// Reads Steam's AppInfo cache in a single pass and returns UFS configs for
/// every requested app ID present in the cache.
pub fn read_apps_ufs_configs(steam_root: &Path, app_ids: &[u32]) -> HashMap<u32, AppUfsConfig> {
    let targets: HashSet<u32> = app_ids.iter().copied().filter(|&id| id != 0).collect();
    if targets.is_empty() {
        return HashMap::new();
    }
    match read_apps_ufs_configs_from_root(steam_root, &targets) {
        Ok((outcome, map)) => {
            crate::desk_log_debug!(
                "steam",
                "Read {} UFS configs: {}/{} app(s) found (buckets_scanned={}, buckets_skipped={})",
                outcome.source,
                map.len(),
                targets.len(),
                outcome.buckets_scanned,
                outcome.buckets_skipped
            );
            map
        }
        Err(reason) => {
            crate::desk_log_debug!(
                "steam",
                "Skipped appinfo UFS scan for {} app(s): {}",
                targets.len(),
                reason
            );
            HashMap::new()
        }
    }
}

struct AppInfoReadMeta {
    source: &'static str,
    buckets_scanned: usize,
    buckets_skipped: usize,
}

fn read_app_depot_configs_from_root(
    steam_root: &Path,
    target_app_id: u32,
) -> Result<(AppInfoReadMeta, HashMap<u32, DepotConfigInfo>), String> {
    let mut targets = HashSet::with_capacity(1);
    targets.insert(target_app_id);
    let (meta, mut parsed) =
        read_app_kv_entries(steam_root, &targets, |_app_id, kv_bytes, strings| {
            let mut out = HashMap::new();
            let mut cursor = 0usize;
            let mut path_stack: Vec<&str> = Vec::with_capacity(8);
            walk_kv(
                kv_bytes,
                &mut cursor,
                strings,
                0,
                &mut path_stack,
                &mut |p, key, val| record_depot_field(p, key, val, &mut out),
            )?;
            Ok(out)
        })?;
    Ok((meta, parsed.remove(&target_app_id).unwrap_or_default()))
}

fn read_apps_ufs_configs_from_root(
    steam_root: &Path,
    target_ids: &HashSet<u32>,
) -> Result<(AppInfoReadMeta, HashMap<u32, AppUfsConfig>), String> {
    read_app_kv_entries(steam_root, target_ids, |_app_id, kv_bytes, strings| {
        let mut builder = UfsConfigBuilder::default();
        let mut cursor = 0usize;
        let mut path_stack: Vec<&str> = Vec::with_capacity(8);
        walk_kv(
            kv_bytes,
            &mut cursor,
            strings,
            0,
            &mut path_stack,
            &mut |p, key, val| record_ufs_field(p, key, val, &mut builder),
        )?;
        Ok(builder.finish())
    })
}

fn read_app_kv_entries<T, F>(
    steam_root: &Path,
    target_ids: &HashSet<u32>,
    mut parse_entry: F,
) -> Result<(AppInfoReadMeta, HashMap<u32, T>), String>
where
    F: FnMut(u32, &[u8], &[&str]) -> Result<T, String>,
{
    if target_ids.is_empty() {
        return Ok((
            AppInfoReadMeta {
                source: "none",
                buckets_scanned: 0,
                buckets_skipped: 0,
            },
            HashMap::new(),
        ));
    }

    let appcache = steam_root.join("appcache");
    let v30_dir = appcache.join("appinfo");
    if v30_dir.is_dir() {
        if let Some(result) =
            read_app_kv_entries_from_v30_dir(&v30_dir, target_ids, &mut parse_entry)
        {
            return Ok(result);
        }
    }

    let v29_path = appcache.join("appinfo.vdf");
    let map = read_app_kv_entries_from_v29_file(&v29_path, target_ids, &mut parse_entry)?;
    Ok((
        AppInfoReadMeta {
            source: "appcache/appinfo.vdf (v29)",
            buckets_scanned: 1,
            buckets_skipped: 0,
        },
        map,
    ))
}

fn read_app_kv_entries_from_v30_dir<T, F>(
    dir: &Path,
    target_ids: &HashSet<u32>,
    parse_entry: &mut F,
) -> Option<(AppInfoReadMeta, HashMap<u32, T>)>
where
    F: FnMut(u32, &[u8], &[&str]) -> Result<T, String>,
{
    let entries = std::fs::read_dir(dir).ok()?;
    let mut remaining: HashSet<u32> = target_ids.clone();
    let mut out: HashMap<u32, T> = HashMap::with_capacity(target_ids.len());
    let mut buckets_scanned = 0usize;
    let mut buckets_skipped = 0usize;

    for dir_entry in entries.flatten() {
        let path = dir_entry.path();
        if !path.is_file() {
            continue;
        }
        let is_vdf = path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.eq_ignore_ascii_case("vdf"))
            .unwrap_or(false);
        if !is_vdf {
            continue;
        }
        match read_app_kv_entries_from_v30_bucket(&path, &mut remaining, &mut out, parse_entry) {
            Ok(()) => {
                buckets_scanned += 1;
                if remaining.is_empty() {
                    break;
                }
            }
            Err(reason) => {
                buckets_skipped += 1;
                crate::desk_log_debug!(
                    "steam",
                    "Skipped appinfo v30 bucket '{}': {}",
                    path.file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("<unknown>"),
                    reason
                );
            }
        }
    }

    if buckets_scanned == 0 {
        return None;
    }

    Some((
        AppInfoReadMeta {
            source: "appcache/appinfo (v30)",
            buckets_scanned,
            buckets_skipped,
        },
        out,
    ))
}

fn read_app_kv_entries_from_v30_bucket<T, F>(
    path: &Path,
    remaining: &mut HashSet<u32>,
    out: &mut HashMap<u32, T>,
    parse_entry: &mut F,
) -> Result<(), String>
where
    F: FnMut(u32, &[u8], &[&str]) -> Result<T, String>,
{
    let file = File::open(path).map_err(|e| format!("open failed: {e}"))?;
    let file_len = file
        .metadata()
        .map_err(|e| format!("stat failed: {e}"))?
        .len();
    if file_len < V30_HEADER_LEN as u64 {
        return Err("file smaller than v30 header".to_string());
    }
    let mut reader = BufReader::new(file);

    let mut header = [0u8; V30_HEADER_LEN];
    reader
        .read_exact(&mut header)
        .map_err(|e| format!("v30 header read failed: {e}"))?;
    let magic = u32::from_le_bytes(header[0..4].try_into().map_err(|_| "bad slice")?);
    if magic != APPINFO_V30_MAGIC {
        return Err(format!("unsupported v30 magic 0x{magic:08x}"));
    }
    let app_count =
        u32::from_le_bytes(header[16..20].try_into().map_err(|_| "bad slice")?) as usize;
    let index_len =
        u32::from_le_bytes(header[20..24].try_into().map_err(|_| "bad slice")?) as usize;
    let string_count =
        u32::from_le_bytes(header[24..28].try_into().map_err(|_| "bad slice")?) as usize;
    let string_table_len =
        u32::from_le_bytes(header[28..32].try_into().map_err(|_| "bad slice")?) as usize;
    let kv_blob_len =
        u32::from_le_bytes(header[32..36].try_into().map_err(|_| "bad slice")?) as usize;

    let expected_index_len = app_count
        .checked_mul(V30_ENTRY_LEN)
        .ok_or_else(|| "v30 index size overflow".to_string())?;
    if index_len != expected_index_len || index_len > MAX_ENTRY_BYTES {
        return Err(format!(
            "invalid v30 index length {index_len} for {app_count} app(s)"
        ));
    }
    if string_table_len > MAX_STRING_TABLE_BYTES {
        return Err(format!(
            "invalid v30 string table length {string_table_len}"
        ));
    }
    if kv_blob_len > MAX_ENTRY_BYTES {
        return Err(format!("invalid v30 kv blob length {kv_blob_len}"));
    }
    let total_len = (V30_HEADER_LEN as u64)
        .checked_add(index_len as u64)
        .and_then(|v| v.checked_add(string_table_len as u64))
        .and_then(|v| v.checked_add(kv_blob_len as u64))
        .ok_or_else(|| "v30 section offset overflow".to_string())?;
    if total_len > file_len {
        return Err("v30 bucket truncated".to_string());
    }
    if app_count == 0 {
        return Ok(());
    }

    let mut index_bytes = vec![0u8; index_len];
    reader
        .read_exact(&mut index_bytes)
        .map_err(|e| format!("v30 index read failed: {e}"))?;

    let mut matched: Vec<(u32, usize, usize)> = Vec::new();
    for i in 0..app_count {
        let base = i * V30_ENTRY_LEN;
        let app_id = u32::from_le_bytes(
            index_bytes[base..base + 4]
                .try_into()
                .map_err(|_| "bad slice")?,
        );
        if !remaining.contains(&app_id) {
            continue;
        }
        let kv_off = u32::from_le_bytes(
            index_bytes[base + 4..base + 8]
                .try_into()
                .map_err(|_| "bad slice")?,
        ) as usize;
        let kv_sz = u32::from_le_bytes(
            index_bytes[base + 8..base + 12]
                .try_into()
                .map_err(|_| "bad slice")?,
        ) as usize;
        if kv_sz < V30_KV_SHA1_LEN
            || kv_off
                .checked_add(kv_sz)
                .map(|end| end > kv_blob_len)
                .unwrap_or(true)
        {
            return Err(format!(
                "invalid v30 kv bounds (off={kv_off}, sz={kv_sz}) for app {app_id}"
            ));
        }
        matched.push((app_id, kv_off, kv_sz));
    }

    if matched.is_empty() {
        return Ok(());
    }

    let mut table_bytes = vec![0u8; string_table_len];
    reader
        .read_exact(&mut table_bytes)
        .map_err(|e| format!("v30 string table read failed: {e}"))?;
    let strings = parse_v30_string_table(&table_bytes, string_count)?;

    let kv_start = (V30_HEADER_LEN + index_len + string_table_len) as u64;
    for (app_id, kv_off, kv_sz) in matched {
        reader
            .seek(SeekFrom::Start(
                kv_start + kv_off as u64 + V30_KV_SHA1_LEN as u64,
            ))
            .map_err(|e| format!("v30 kv seek failed: {e}"))?;
        let mut kv_bytes = vec![0u8; kv_sz - V30_KV_SHA1_LEN];
        reader
            .read_exact(&mut kv_bytes)
            .map_err(|e| format!("v30 kv read failed: {e}"))?;
        let parsed = parse_entry(app_id, &kv_bytes, &strings)?;
        out.insert(app_id, parsed);
        remaining.remove(&app_id);
    }

    Ok(())
}

fn parse_v30_string_table(buf: &[u8], expected_count: usize) -> Result<Vec<&str>, String> {
    let mut strings = Vec::with_capacity(expected_count.min(65536));
    let mut pos = 0usize;
    for _ in 0..expected_count {
        if pos >= buf.len() {
            return Err("truncated v30 string table".to_string());
        }
        let rel_end = buf[pos..]
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| "unterminated v30 string table entry".to_string())?;
        let s = std::str::from_utf8(&buf[pos..pos + rel_end]).unwrap_or("");
        strings.push(s);
        pos += rel_end + 1;
    }
    Ok(strings)
}

fn read_app_kv_entries_from_v29_file<T, F>(
    path: &Path,
    target_ids: &HashSet<u32>,
    parse_entry: &mut F,
) -> Result<HashMap<u32, T>, String>
where
    F: FnMut(u32, &[u8], &[&str]) -> Result<T, String>,
{
    if target_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let file = File::open(path).map_err(|e| format!("open failed: {e}"))?;
    let file_len = file
        .metadata()
        .map_err(|e| format!("stat failed: {e}"))?
        .len();
    if file_len < HEADER_LEN as u64 {
        return Err("file smaller than v29 header".to_string());
    }
    let mut reader = BufReader::new(file);

    let mut header = [0u8; HEADER_LEN];
    reader
        .read_exact(&mut header)
        .map_err(|e| format!("header read failed: {e}"))?;
    let magic = u32::from_le_bytes(header[0..4].try_into().map_err(|_| "bad slice")?);
    if magic != APPINFO_V29_MAGIC {
        return Err(format!("unsupported magic 0x{magic:08x}"));
    }
    let string_table_offset =
        u64::from_le_bytes(header[8..16].try_into().map_err(|_| "bad slice")?);
    if string_table_offset < HEADER_LEN as u64 || string_table_offset >= file_len {
        return Err("invalid string table offset".to_string());
    }

    let mut pos = HEADER_LEN as u64;
    let mut matched: Vec<(u32, Vec<u8>)> = Vec::with_capacity(target_ids.len());
    let mut entry_head = [0u8; 8];
    while pos + 4 <= string_table_offset {
        let mut app_id_buf = [0u8; 4];
        reader
            .read_exact(&mut app_id_buf)
            .map_err(|e| format!("entry appid read failed: {e}"))?;
        let app_id = u32::from_le_bytes(app_id_buf);
        if app_id == 0 {
            break;
        }
        if pos + 8 > string_table_offset {
            return Err("truncated entry header".to_string());
        }
        reader
            .read_exact(&mut entry_head[4..8])
            .map_err(|e| format!("entry size read failed: {e}"))?;
        let size =
            u32::from_le_bytes(entry_head[4..8].try_into().map_err(|_| "bad slice")?) as usize;
        if !(ENTRY_META_LEN..=MAX_ENTRY_BYTES).contains(&size) {
            return Err(format!("invalid entry size {size} for app {app_id}"));
        }
        let next_pos = pos
            .checked_add(8 + size as u64)
            .ok_or_else(|| "offset overflow".to_string())?;
        if next_pos > string_table_offset {
            return Err("entry extends past string table".to_string());
        }

        if target_ids.contains(&app_id) {
            reader
                .seek_relative(ENTRY_META_LEN as i64)
                .map_err(|e| format!("seek metadata failed: {e}"))?;
            let kv_len = size - ENTRY_META_LEN;
            let mut kv_bytes = vec![0u8; kv_len];
            reader
                .read_exact(&mut kv_bytes)
                .map_err(|e| format!("kv read failed: {e}"))?;
            matched.push((app_id, kv_bytes));
            if matched.len() == target_ids.len() {
                break;
            }
        } else {
            reader
                .seek_relative(size as i64)
                .map_err(|e| format!("seek skip failed: {e}"))?;
        }
        pos = next_pos;
    }

    if matched.is_empty() {
        return Ok(HashMap::new());
    }

    let string_table_len = usize::try_from(file_len - string_table_offset)
        .map_err(|_| "string table overflows usize".to_string())?;
    if !(4..=MAX_STRING_TABLE_BYTES).contains(&string_table_len) {
        return Err(format!("invalid string table length {string_table_len}"));
    }
    reader
        .seek(SeekFrom::Start(string_table_offset))
        .map_err(|e| format!("seek string table failed: {e}"))?;
    let mut table_bytes = vec![0u8; string_table_len];
    reader
        .read_exact(&mut table_bytes)
        .map_err(|e| format!("read string table failed: {e}"))?;
    let strings = parse_string_table(&table_bytes)?;

    let mut out = HashMap::with_capacity(matched.len());
    for (app_id, kv_bytes) in matched {
        let parsed = parse_entry(app_id, &kv_bytes, &strings)?;
        out.insert(app_id, parsed);
    }
    Ok(out)
}

fn parse_string_table(buf: &[u8]) -> Result<Vec<&str>, String> {
    if buf.len() < 4 {
        return Err("truncated string table".to_string());
    }
    let count = u32::from_le_bytes(buf[0..4].try_into().map_err(|_| "bad slice")?) as usize;
    let mut strings = Vec::with_capacity(count.min(65536));
    let mut pos = 4usize;
    for _ in 0..count {
        let rel_end = buf[pos..]
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| "unterminated string table entry".to_string())?;
        let s = std::str::from_utf8(&buf[pos..pos + rel_end]).unwrap_or("");
        strings.push(s);
        pos += rel_end + 1;
    }
    Ok(strings)
}

fn walk_kv<'a>(
    buf: &'a [u8],
    cursor: &mut usize,
    strings: &[&'a str],
    depth: usize,
    path: &mut Vec<&'a str>,
    on_field: &mut impl FnMut(&[&str], &str, &str),
) -> Result<(), String> {
    if depth > MAX_KV_DEPTH {
        return Err("KV nesting too deep".to_string());
    }
    while *cursor < buf.len() {
        let tag = buf[*cursor];
        *cursor += 1;
        if tag == 0x08 {
            return Ok(());
        }
        if *cursor + 4 > buf.len() {
            return Err("truncated KV key index".to_string());
        }
        let key_idx = u32::from_le_bytes(
            buf[*cursor..*cursor + 4]
                .try_into()
                .map_err(|_| "bad slice")?,
        ) as usize;
        *cursor += 4;
        let key = *strings
            .get(key_idx)
            .ok_or_else(|| format!("out-of-bounds string index {key_idx}"))?;

        match tag {
            0x00 => {
                path.push(key);
                walk_kv(buf, cursor, strings, depth + 1, path, on_field)?;
                path.pop();
            }
            0x01 => {
                let rel_end = buf[*cursor..]
                    .iter()
                    .position(|&b| b == 0)
                    .ok_or_else(|| "unterminated KV string".to_string())?;
                let val = std::str::from_utf8(&buf[*cursor..*cursor + rel_end]).unwrap_or("");
                *cursor += rel_end + 1;
                on_field(path, key, val);
            }
            0x02..=0x06 => {
                if *cursor + 4 > buf.len() {
                    return Err("truncated 32-bit KV value".to_string());
                }
                if tag == 0x02 {
                    let num = i32::from_le_bytes(
                        buf[*cursor..*cursor + 4]
                            .try_into()
                            .map_err(|_| "bad slice")?,
                    );
                    on_field(path, key, &num.to_string());
                }
                *cursor += 4;
            }
            0x07 | 0x0A => {
                if *cursor + 8 > buf.len() {
                    return Err("truncated 64-bit KV value".to_string());
                }
                *cursor += 8;
            }
            other => return Err(format!("unknown KV tag 0x{other:02x}")),
        }
    }
    Ok(())
}

type OrderedKey = (u32, String);

fn ordered_key(raw: &str) -> OrderedKey {
    (raw.parse::<u32>().unwrap_or(u32::MAX), raw.to_string())
}

#[derive(Default)]
struct RootOverrideBuilder {
    root: String,
    os: String,
    os_compare: String,
    use_instead: String,
    add_path: String,
    path_transforms: BTreeMap<OrderedKey, UfsPathTransform>,
}

#[derive(Default)]
struct UfsConfigBuilder {
    name: Option<String>,
    install_dir: Option<String>,
    savefiles: BTreeMap<OrderedKey, UfsSaveFileRule>,
    root_overrides: BTreeMap<OrderedKey, RootOverrideBuilder>,
}

impl UfsConfigBuilder {
    fn finish(self) -> AppUfsConfig {
        AppUfsConfig {
            name: self.name,
            install_dir: self.install_dir,
            savefiles: self.savefiles.into_values().collect(),
            root_overrides: self
                .root_overrides
                .into_values()
                .map(|ov| UfsRootOverride {
                    root: ov.root,
                    os: ov.os,
                    os_compare: ov.os_compare,
                    use_instead: ov.use_instead,
                    add_path: ov.add_path,
                    path_transforms: ov.path_transforms.into_values().collect(),
                })
                .collect(),
        }
    }
}

fn record_ufs_field(path: &[&str], key: &str, value: &str, out: &mut UfsConfigBuilder) {
    if path.is_empty() || !path[0].eq_ignore_ascii_case("appinfo") {
        return;
    }
    if path.len() == 2 {
        if path[1].eq_ignore_ascii_case("common") && key.eq_ignore_ascii_case("name") {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                out.name = Some(trimmed.to_string());
            }
        } else if path[1].eq_ignore_ascii_case("config") && key.eq_ignore_ascii_case("installdir") {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                out.install_dir = Some(trimmed.to_string());
            }
        }
        return;
    }
    if path.len() < 4 || !path[1].eq_ignore_ascii_case("ufs") {
        return;
    }

    if path[2].eq_ignore_ascii_case("savefiles") {
        let entry = out.savefiles.entry(ordered_key(path[3])).or_default();
        if path.len() == 4 {
            if key.eq_ignore_ascii_case("root") {
                entry.root = value.to_string();
            } else if key.eq_ignore_ascii_case("path") {
                entry.path = value.to_string();
            } else if key.eq_ignore_ascii_case("pattern") {
                entry.pattern = value.to_string();
            } else if key.eq_ignore_ascii_case("recursive") {
                entry.recursive = is_truthy_flag(value);
            } else if key.eq_ignore_ascii_case("platforms") {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    entry.platforms.push(trimmed.to_string());
                }
            }
        } else if path.len() == 5 && path[4].eq_ignore_ascii_case("platforms") {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                entry.platforms.push(trimmed.to_string());
            }
        }
        return;
    }

    if path[2].eq_ignore_ascii_case("rootoverrides") {
        let ov = out.root_overrides.entry(ordered_key(path[3])).or_default();
        if path.len() == 4 {
            if key.eq_ignore_ascii_case("root") {
                ov.root = value.to_string();
            } else if key.eq_ignore_ascii_case("os") {
                ov.os = value.to_string();
            } else if key.eq_ignore_ascii_case("oscompare") {
                ov.os_compare = value.to_string();
            } else if key.eq_ignore_ascii_case("useinstead") {
                ov.use_instead = value.to_string();
            } else if key.eq_ignore_ascii_case("addpath") {
                ov.add_path = value.to_string();
            }
        } else if path.len() == 6 && path[4].eq_ignore_ascii_case("pathtransforms") {
            let tf = ov.path_transforms.entry(ordered_key(path[5])).or_default();
            if key.eq_ignore_ascii_case("find") {
                tf.find = value.to_string();
            } else if key.eq_ignore_ascii_case("replace") {
                tf.replace = value.to_string();
            }
        }
    }
}

fn record_depot_field(
    path: &[&str],
    key: &str,
    value: &str,
    out: &mut HashMap<u32, DepotConfigInfo>,
) {
    // Expected path: ["appinfo", "depots", "<depot_id>", "config"]
    if path.len() != 4
        || !path[0].eq_ignore_ascii_case("appinfo")
        || !path[1].eq_ignore_ascii_case("depots")
        || !path[3].eq_ignore_ascii_case("config")
    {
        return;
    }
    let Ok(depot_id) = path[2].parse::<u32>() else {
        return;
    };
    let entry = out.entry(depot_id).or_default();
    if key.eq_ignore_ascii_case("oslist") {
        entry.os_list = value.to_string();
    } else if key.eq_ignore_ascii_case("osarch") {
        entry.os_arch = value.to_string();
    } else if key.eq_ignore_ascii_case("oscpu") {
        entry.os_cpu = value.to_string();
    } else if key.eq_ignore_ascii_case("steamdeck") {
        entry.steam_deck = value.to_string();
    } else if key.eq_ignore_ascii_case("realm") {
        entry.realm = value.to_string();
    } else if key.eq_ignore_ascii_case("lowviolence") {
        entry.low_violence = value.to_string();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn build_v29_appinfo(entries: &[(u32, Vec<u8>)], strings: &[&str]) -> Vec<u8> {
        let mut table = Vec::new();
        table.extend_from_slice(&u32::try_from(strings.len()).expect("len").to_le_bytes());
        for s in strings {
            table.extend_from_slice(s.as_bytes());
            table.push(0);
        }

        let mut body = Vec::new();
        for (app_id, kv) in entries {
            body.extend_from_slice(&app_id.to_le_bytes());
            let size = u32::try_from(ENTRY_META_LEN + kv.len()).expect("size");
            body.extend_from_slice(&size.to_le_bytes());
            body.extend_from_slice(&[0u8; ENTRY_META_LEN]);
            body.extend_from_slice(kv);
        }
        body.extend_from_slice(&0u32.to_le_bytes());

        let str_offset = HEADER_LEN as u64 + body.len() as u64;
        let mut out = Vec::new();
        out.extend_from_slice(&APPINFO_V29_MAGIC.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&str_offset.to_le_bytes());
        out.extend_from_slice(&body);
        out.extend_from_slice(&table);
        out
    }

    fn push_obj(buf: &mut Vec<u8>, key_idx: u32, inner: impl FnOnce(&mut Vec<u8>)) {
        buf.push(0x00);
        buf.extend_from_slice(&key_idx.to_le_bytes());
        inner(buf);
        buf.push(0x08);
    }

    fn push_str(buf: &mut Vec<u8>, key_idx: u32, val: &str) {
        buf.push(0x01);
        buf.extend_from_slice(&key_idx.to_le_bytes());
        buf.extend_from_slice(val.as_bytes());
        buf.push(0);
    }

    #[test]
    fn parses_v29_appinfo_depots_and_evaluates_host_skips() {
        let strings = [
            "appinfo",   // 0
            "depots",    // 1
            "config",    // 2
            "oslist",    // 3
            "osarch",    // 4
            "steamdeck", // 5
            "294101",    // 6
            "294104",    // 7
            "294102",    // 8
            "1373962",   // 9
        ];

        let mut rimworld_kv = Vec::new();
        push_obj(&mut rimworld_kv, 0, |b| {
            push_obj(b, 1, |b| {
                push_obj(b, 6, |b| {
                    push_obj(b, 2, |b| {
                        push_str(b, 3, "windows");
                        push_str(b, 4, "32");
                    });
                });
                push_obj(b, 7, |b| {
                    push_obj(b, 2, |b| {
                        push_str(b, 3, "windows");
                        push_str(b, 4, "64");
                    });
                });
                push_obj(b, 8, |b| {
                    push_obj(b, 2, |b| {
                        push_str(b, 3, "macos");
                    });
                });
                push_obj(b, 9, |b| {
                    push_obj(b, 2, |b| {
                        push_str(b, 3, "windows");
                        push_str(b, 5, "1");
                    });
                });
            });
        });
        rimworld_kv.push(0x08);

        let blob = build_v29_appinfo(&[(480, vec![0x08]), (294100, rimworld_kv)], &strings);
        let dir = tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("appcache")).expect("appcache");
        std::fs::write(dir.path().join("appcache").join("appinfo.vdf"), blob).expect("write");

        let configs = read_app_depot_configs(dir.path(), 294100);
        assert_eq!(configs.len(), 4);

        let win64 = HostTarget {
            host_os: "windows",
            host_realm: "steamglobal",
            host_is_64bit: true,
            host_is_arm: false,
            host_is_steam_deck: false,
            host_allow_low_violence: false,
        };
        assert_eq!(evaluate_depot_skip(294104, &configs, win64), None);
        assert_eq!(
            evaluate_depot_skip(294101, &configs, win64).map(|s| s.reason),
            Some(DepotHostSkipReason::WrongArch)
        );
        assert_eq!(
            evaluate_depot_skip(294102, &configs, win64).map(|s| (s.reason, s.label)),
            Some((DepotHostSkipReason::WrongOs, "macOS".to_string()))
        );
        assert_eq!(
            evaluate_depot_skip(1373962, &configs, win64).map(|s| s.reason),
            Some(DepotHostSkipReason::SteamDeckOnly)
        );
    }

    #[test]
    fn keeps_32bit_depot_when_no_64bit_sibling_exists() {
        let mut configs = HashMap::new();
        configs.insert(
            1001,
            DepotConfigInfo {
                os_list: "windows".to_string(),
                os_arch: "32".to_string(),
                ..Default::default()
            },
        );
        let win64 = HostTarget {
            host_os: "windows",
            host_realm: "steamglobal",
            host_is_64bit: true,
            host_is_arm: false,
            host_is_steam_deck: false,
            host_allow_low_violence: false,
        };
        assert_eq!(evaluate_depot_skip(1001, &configs, win64), None);
    }

    #[test]
    fn missing_or_unknown_appinfo_fails_open() {
        let dir = tempdir().expect("tempdir");
        assert!(read_app_depot_configs(dir.path(), 294100).is_empty());

        std::fs::create_dir_all(dir.path().join("appcache")).expect("appcache");
        std::fs::write(
            dir.path().join("appcache").join("appinfo.vdf"),
            b"not-valid-appinfo-blob",
        )
        .expect("write");
        assert!(read_app_depot_configs(dir.path(), 294100).is_empty());
    }

    #[test]
    fn annotate_manifest_rows_skips_syntax_issue_rows_and_marks_non_host() {
        use crate::manifest::pins::{LuaManifestRow, LuaManifestRowIssue, ManifestGidProblem};

        let strings = [
            "appinfo", "depots", "config", "oslist", "osarch", "294101", "294104", "294103",
        ];
        let mut rimworld_kv = Vec::new();
        push_obj(&mut rimworld_kv, 0, |b| {
            push_obj(b, 1, |b| {
                push_obj(b, 5, |b| {
                    push_obj(b, 2, |b| {
                        push_str(b, 3, "windows");
                        push_str(b, 4, "32");
                    });
                });
                push_obj(b, 6, |b| {
                    push_obj(b, 2, |b| {
                        push_str(b, 3, "windows");
                        push_str(b, 4, "64");
                    });
                });
                push_obj(b, 7, |b| {
                    push_obj(b, 2, |b| {
                        push_str(b, 3, "linux");
                    });
                });
            });
        });
        rimworld_kv.push(0x08);

        let blob = build_v29_appinfo(&[(294100, rimworld_kv)], &strings);
        let dir = tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("appcache")).expect("appcache");
        std::fs::write(dir.path().join("appcache").join("appinfo.vdf"), blob).expect("write");

        let mut rows = vec![
            LuaManifestRow {
                row_id: 1,
                app_id: 294104,
                manifest_id: "1".to_string(),
                enabled: true,
                issue: None,
                host_skip: None,
            },
            LuaManifestRow {
                row_id: 2,
                app_id: 294101,
                manifest_id: "2".to_string(),
                enabled: true,
                issue: None,
                host_skip: None,
            },
            LuaManifestRow {
                row_id: 3,
                app_id: 294103,
                manifest_id: "bad".to_string(),
                enabled: false,
                issue: Some(LuaManifestRowIssue {
                    line: 4,
                    depot_id: Some(294103),
                    raw_value: "bad".to_string(),
                    problem: ManifestGidProblem::NotDecimalUint64,
                    active: true,
                }),
                host_skip: None,
            },
        ];

        annotate_manifest_rows(dir.path(), 294100, &mut rows);
        assert!(rows[0].host_skip.is_none());
        if cfg!(target_os = "windows") && cfg!(target_pointer_width = "64") {
            assert_eq!(
                rows[1].host_skip.as_ref().map(|s| s.reason),
                Some(DepotHostSkipReason::WrongArch)
            );
        }
        // Syntax issue rows never get host_skip so repair UI keeps priority.
        assert!(rows[2].host_skip.is_none());
    }

    #[test]
    fn skips_steamchina_realm_arm_cpu_and_lowviolence_depots() {
        let strings = [
            "appinfo",
            "depots",
            "config",
            "oslist",
            "realm",
            "oscpu",
            "lowviolence",
            "431966",
            "4185401",
            "209",
        ];
        let mut app_kv = Vec::new();
        push_obj(&mut app_kv, 0, |b| {
            push_obj(b, 1, |b| {
                push_obj(b, 7, |b| {
                    push_obj(b, 2, |b| {
                        push_str(b, 3, "windows");
                        push_str(b, 4, "steamchina");
                    });
                });
                push_obj(b, 8, |b| {
                    push_obj(b, 2, |b| {
                        push_str(b, 3, "windows");
                        push_str(b, 5, "arm64");
                    });
                });
                push_obj(b, 9, |b| {
                    push_obj(b, 2, |b| {
                        push_str(b, 3, "windows");
                        push_str(b, 6, "1");
                    });
                });
            });
        });
        app_kv.push(0x08);

        let blob = build_v29_appinfo(&[(431960, app_kv)], &strings);
        let dir = tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("appcache")).expect("appcache");
        std::fs::write(dir.path().join("appcache").join("appinfo.vdf"), blob).expect("write");

        let configs = read_app_depot_configs(dir.path(), 431960);
        let win64 = HostTarget {
            host_os: "windows",
            host_realm: "steamglobal",
            host_is_64bit: true,
            host_is_arm: false,
            host_is_steam_deck: false,
            host_allow_low_violence: false,
        };
        assert_eq!(
            evaluate_depot_skip(431966, &configs, win64).map(|s| (s.reason, s.label)),
            Some((DepotHostSkipReason::WrongRealm, "Steam China".to_string()))
        );
        assert_eq!(
            evaluate_depot_skip(4185401, &configs, win64).map(|s| (s.reason, s.label)),
            Some((DepotHostSkipReason::WrongCpu, "ARM".to_string()))
        );
        assert_eq!(
            evaluate_depot_skip(209, &configs, win64).map(|s| (s.reason, s.label)),
            Some((DepotHostSkipReason::LowViolence, "Low Violence".to_string()))
        );
    }

    #[test]
    fn parses_v29_appinfo_ufs_savefiles_rootoverrides_and_metadata() {
        let strings = [
            "appinfo",        // 0
            "common",         // 1
            "name",           // 2
            "config",         // 3
            "installdir",     // 4
            "ufs",            // 5
            "savefiles",      // 6
            "rootoverrides",  // 7
            "0",              // 8
            "1",              // 9
            "root",           // 10
            "path",           // 11
            "pattern",        // 12
            "recursive",      // 13
            "platforms",      // 14
            "os",             // 15
            "oscompare",      // 16
            "useinstead",     // 17
            "addpath",        // 18
            "pathtransforms", // 19
            "find",           // 20
            "replace",        // 21
        ];

        let mut app_kv = Vec::new();
        push_obj(&mut app_kv, 0, |b| {
            push_obj(b, 1, |b| {
                push_str(b, 2, "Gamblers Table");
            });
            push_obj(b, 3, |b| {
                push_str(b, 4, "Gamblers Table");
            });
            push_obj(b, 5, |b| {
                push_obj(b, 6, |b| {
                    push_obj(b, 8, |b| {
                        push_str(b, 10, "WinAppDataLocalLow");
                        push_str(b, 11, "Studio/Gamblers Table");
                        push_str(b, 12, "*.sav");
                        push_str(b, 13, "1");
                        push_obj(b, 14, |b| {
                            push_str(b, 9, "Windows");
                        });
                    });
                    push_obj(b, 9, |b| {
                        push_str(b, 10, "LinuxHome");
                        push_str(b, 11, ".config/gamblers");
                        push_str(b, 12, "*");
                        push_obj(b, 14, |b| {
                            push_str(b, 9, "Linux");
                        });
                    });
                });
                push_obj(b, 7, |b| {
                    push_obj(b, 8, |b| {
                        push_str(b, 10, "gameinstall");
                        push_str(b, 15, "Windows");
                        push_str(b, 16, "=");
                        push_str(b, 17, "WinMyDocuments");
                        push_str(b, 18, "My Games/");
                        push_obj(b, 19, |b| {
                            push_obj(b, 8, |b| {
                                push_str(b, 20, "saves");
                                push_str(b, 21, "Saves");
                            });
                        });
                    });
                });
            });
        });
        app_kv.push(0x08);

        let mut second_kv = Vec::new();
        push_obj(&mut second_kv, 0, |b| {
            push_obj(b, 1, |b| {
                push_str(b, 2, "Second Game");
            });
        });
        second_kv.push(0x08);

        let blob = build_v29_appinfo(&[(3618390, app_kv), (12345, second_kv)], &strings);
        let dir = tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("appcache")).expect("appcache");
        std::fs::write(dir.path().join("appcache").join("appinfo.vdf"), blob).expect("write");

        let batch = read_apps_ufs_configs(dir.path(), &[3618390, 12345, 999999]);
        assert_eq!(batch.len(), 2);
        assert_eq!(
            batch.get(&12345).and_then(|c| c.name.as_deref()),
            Some("Second Game")
        );

        let cfg = read_app_ufs_config(dir.path(), 3618390).expect("ufs config");
        assert_eq!(cfg.name.as_deref(), Some("Gamblers Table"));
        assert_eq!(cfg.install_dir.as_deref(), Some("Gamblers Table"));
        assert_eq!(cfg.savefiles.len(), 2);

        assert_eq!(cfg.savefiles[0].root, "WinAppDataLocalLow");
        assert_eq!(cfg.savefiles[0].path, "Studio/Gamblers Table");
        assert_eq!(cfg.savefiles[0].pattern, "*.sav");
        assert!(cfg.savefiles[0].recursive);
        assert!(cfg.savefiles[0].applies_to_windows());

        assert_eq!(cfg.savefiles[1].root, "LinuxHome");
        assert!(!cfg.savefiles[1].applies_to_windows());

        assert_eq!(cfg.root_overrides.len(), 1);
        let ov = &cfg.root_overrides[0];
        assert_eq!(ov.root, "gameinstall");
        assert_eq!(ov.os, "Windows");
        assert_eq!(ov.os_compare, "=");
        assert_eq!(ov.use_instead, "WinMyDocuments");
        assert_eq!(ov.add_path, "My Games/");
        assert_eq!(
            ov.path_transforms,
            vec![UfsPathTransform {
                find: "saves".to_string(),
                replace: "Saves".to_string(),
            }]
        );
    }

    #[test]
    fn ufs_reader_fails_open_on_missing_or_truncated_appinfo() {
        let dir = tempdir().expect("tempdir");
        assert!(read_app_ufs_config(dir.path(), 3618390).is_none());
        assert!(read_apps_ufs_configs(dir.path(), &[3618390]).is_empty());

        std::fs::create_dir_all(dir.path().join("appcache")).expect("appcache");
        std::fs::write(
            dir.path().join("appcache").join("appinfo.vdf"),
            b"truncated",
        )
        .expect("write");
        assert!(read_app_ufs_config(dir.path(), 3618390).is_none());
    }

    fn build_v30_bucket(bucket_idx: u32, entries: &[(u32, Vec<u8>)], strings: &[&str]) -> Vec<u8> {
        let mut string_table = Vec::new();
        for s in strings {
            string_table.extend_from_slice(s.as_bytes());
            string_table.push(0);
        }

        let mut index_table = Vec::new();
        let mut kv_blob = Vec::new();
        for (app_id, kv) in entries {
            let kv_off = u32::try_from(kv_blob.len()).expect("kv_off");
            // Each v30 entry payload begins with a 20-byte SHA-1 hash of the KV body.
            kv_blob.extend_from_slice(&[0xAAu8; 20]);
            kv_blob.extend_from_slice(kv);
            let kv_sz = u32::try_from(20 + kv.len()).expect("kv_sz");

            index_table.extend_from_slice(&app_id.to_le_bytes());
            index_table.extend_from_slice(&kv_off.to_le_bytes());
            index_table.extend_from_slice(&kv_sz.to_le_bytes());
            index_table.extend_from_slice(&[0u8; 68]);
        }

        let mut out = Vec::new();
        out.extend_from_slice(&0x0756_442Au32.to_le_bytes()); // v30 magic
        out.extend_from_slice(&1u32.to_le_bytes()); // universe
        out.extend_from_slice(&bucket_idx.to_le_bytes());
        out.extend_from_slice(&256u32.to_le_bytes());
        out.extend_from_slice(&u32::try_from(entries.len()).expect("count").to_le_bytes());
        out.extend_from_slice(
            &u32::try_from(index_table.len())
                .expect("index_len")
                .to_le_bytes(),
        );
        out.extend_from_slice(
            &u32::try_from(strings.len())
                .expect("str_count")
                .to_le_bytes(),
        );
        out.extend_from_slice(
            &u32::try_from(string_table.len())
                .expect("str_len")
                .to_le_bytes(),
        );
        out.extend_from_slice(&u32::try_from(kv_blob.len()).expect("kv_len").to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&index_table);
        out.extend_from_slice(&string_table);
        out.extend_from_slice(&kv_blob);
        out
    }

    #[test]
    fn parses_v30_sharded_appinfo_depots_and_skips_corrupt_buckets() {
        let strings = [
            "appinfo", "depots", "config", "oslist", "osarch", "2868841", "2868842", "2868843",
        ];
        let mut sts2_kv = Vec::new();
        push_obj(&mut sts2_kv, 0, |b| {
            push_obj(b, 1, |b| {
                push_obj(b, 5, |b| {
                    push_obj(b, 2, |b| {
                        push_str(b, 3, "windows");
                        push_str(b, 4, "64");
                    });
                });
                push_obj(b, 6, |b| {
                    push_obj(b, 2, |b| {
                        push_str(b, 3, "macos");
                    });
                });
                push_obj(b, 7, |b| {
                    push_obj(b, 2, |b| {
                        push_str(b, 3, "linux");
                        push_str(b, 4, "64");
                    });
                });
            });
        });
        sts2_kv.push(0x08);

        let dir = tempdir().expect("tempdir");
        let appinfo_dir = dir.path().join("appcache").join("appinfo");
        std::fs::create_dir_all(&appinfo_dir).expect("appinfo dir");
        std::fs::write(
            appinfo_dir.join("appinfo_00.vdf"),
            build_v30_bucket(0, &[], &[]),
        )
        .expect("empty bucket");
        std::fs::write(appinfo_dir.join("appinfo_01.vdf"), b"mid-write-truncated")
            .expect("corrupt bucket");
        std::fs::write(
            appinfo_dir.join("appinfo_b8.vdf"),
            build_v30_bucket(0xb8, &[(2868840, sts2_kv)], &strings),
        )
        .expect("sts2 bucket");

        let configs = read_app_depot_configs(dir.path(), 2868840);
        assert_eq!(configs.len(), 3);

        let win64 = HostTarget {
            host_os: "windows",
            host_realm: "steamglobal",
            host_is_64bit: true,
            host_is_arm: false,
            host_is_steam_deck: false,
            host_allow_low_violence: false,
        };
        assert_eq!(evaluate_depot_skip(2868841, &configs, win64), None);
        assert_eq!(
            evaluate_depot_skip(2868842, &configs, win64).map(|s| (s.reason, s.label)),
            Some((DepotHostSkipReason::WrongOs, "macOS".to_string()))
        );
        assert_eq!(
            evaluate_depot_skip(2868843, &configs, win64).map(|s| (s.reason, s.label)),
            Some((DepotHostSkipReason::WrongOs, "Linux".to_string()))
        );
    }

    #[test]
    fn parses_v30_sharded_ufs_configs_across_multiple_buckets() {
        let strings = ["appinfo", "common", "name", "config", "installdir"];
        let mut first_kv = Vec::new();
        push_obj(&mut first_kv, 0, |b| {
            push_obj(b, 1, |b| push_str(b, 2, "First Game"));
            push_obj(b, 3, |b| push_str(b, 4, "FirstDir"));
        });
        first_kv.push(0x08);

        let mut second_kv = Vec::new();
        push_obj(&mut second_kv, 0, |b| {
            push_obj(b, 1, |b| push_str(b, 2, "Second Game"));
        });
        second_kv.push(0x08);

        let dir = tempdir().expect("tempdir");
        let appinfo_dir = dir.path().join("appcache").join("appinfo");
        std::fs::create_dir_all(&appinfo_dir).expect("appinfo dir");
        std::fs::write(
            appinfo_dir.join("appinfo_0a.vdf"),
            build_v30_bucket(0x0a, &[(1001, first_kv)], &strings),
        )
        .expect("bucket 0a");
        std::fs::write(
            appinfo_dir.join("appinfo_f0.vdf"),
            build_v30_bucket(0xf0, &[(2002, second_kv)], &strings),
        )
        .expect("bucket f0");

        let batch = read_apps_ufs_configs(dir.path(), &[1001, 2002, 9999]);
        assert_eq!(batch.len(), 2);
        assert_eq!(
            batch.get(&1001).and_then(|c| c.name.as_deref()),
            Some("First Game")
        );
        assert_eq!(
            batch.get(&1001).and_then(|c| c.install_dir.as_deref()),
            Some("FirstDir")
        );
        assert_eq!(
            batch.get(&2002).and_then(|c| c.name.as_deref()),
            Some("Second Game")
        );
    }

    #[test]
    fn prefers_v30_sharded_cache_over_stale_v29_file() {
        let strings = ["appinfo", "depots", "config", "oslist", "2868842"];
        let mut stale_v29_kv = Vec::new();
        push_obj(&mut stale_v29_kv, 0, |b| {
            push_obj(b, 1, |b| {
                push_obj(b, 4, |b| {
                    push_obj(b, 2, |b| push_str(b, 3, "windows"));
                });
            });
        });
        stale_v29_kv.push(0x08);

        let mut fresh_v30_kv = Vec::new();
        push_obj(&mut fresh_v30_kv, 0, |b| {
            push_obj(b, 1, |b| {
                push_obj(b, 4, |b| {
                    push_obj(b, 2, |b| push_str(b, 3, "macos"));
                });
            });
        });
        fresh_v30_kv.push(0x08);

        let dir = tempdir().expect("tempdir");
        let appcache = dir.path().join("appcache");
        let appinfo_dir = appcache.join("appinfo");
        std::fs::create_dir_all(&appinfo_dir).expect("appinfo dir");
        std::fs::write(
            appcache.join("appinfo.vdf"),
            build_v29_appinfo(&[(2868840, stale_v29_kv)], &strings),
        )
        .expect("v29");
        std::fs::write(
            appinfo_dir.join("appinfo_b8.vdf"),
            build_v30_bucket(0xb8, &[(2868840, fresh_v30_kv)], &strings),
        )
        .expect("v30");

        let configs = read_app_depot_configs(dir.path(), 2868840);
        assert_eq!(
            configs.get(&2868842).map(|c| c.os_list.as_str()),
            Some("macos")
        );
    }
}
