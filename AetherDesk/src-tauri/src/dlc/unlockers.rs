//! SmokeAPI and CreamAPI in-game DLL unlocker management.
//!
//! Safety invariants:
//! - Original Valve `steam_api.dll` / `steam_api64.dll` are backed up once to
//!   `steam_api_o.dll` / `steam_api64_o.dll` and NEVER overwritten on re-apply.
//! - Switching between SmokeAPI and CreamAPI cleans up the opposing config
//!   file while keeping the original `_o.dll` backup intact.
//! - Uninstalling restores `_o.dll` -> `steam_api[64].dll` first and removes
//!   the backup only after restore succeeds.
//! - All filesystem mutations on a game directory run under the per-AppID
//!   `core::game_mutations` lock, while GitHub release downloads run outside it
//!   with a per-unlocker single-flight mutex.

use crate::core::game_mutations;
use crate::core::paths::LocalAppPaths;
use crate::providers::http;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use tokio::sync::Mutex as AsyncMutex;

const MAX_SCAN_DEPTH: usize = 6;
const GITHUB_TIMEOUT_SECS: u64 = 20;
const DOWNLOAD_TIMEOUT_SECS: u64 = 60;

const SMOKEAPI_CONFIG_FILE: &str = "SmokeAPI.config.json";
const CREAMAPI_CONFIG_FILE: &str = "cream_api.ini";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DlcUnlockerKind {
    SmokeApi,
    CreamApi,
}

impl DlcUnlockerKind {
    pub fn dir_name(self) -> &'static str {
        match self {
            Self::SmokeApi => "smokeapi",
            Self::CreamApi => "creamapi",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::SmokeApi => "SmokeAPI",
            Self::CreamApi => "CreamAPI",
        }
    }

    fn github_latest_url(self) -> Option<&'static str> {
        match self {
            Self::SmokeApi => {
                Some("https://api.github.com/repos/acidicoala/SmokeAPI/releases/latest")
            }
            // CreamAPI is closed-source and not hosted on GitHub releases; it
            // is loaded from the local cache folder if the user provides it.
            Self::CreamApi => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InstalledUnlockerKind {
    None,
    SmokeApi,
    CreamApi,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DlcUnlockerStatus {
    pub installed_kind: InstalledUnlockerKind,
    pub game_dir_exists: bool,
    pub steam_api_32_count: usize,
    pub steam_api_64_count: usize,
    pub backup_count: usize,
    pub can_install: bool,
    pub cached_smokeapi: bool,
    pub cached_creamapi: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DlcUnlockerOutcome {
    pub installed_kind: InstalledUnlockerKind,
    pub updated_dlls: usize,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamApiLocation {
    pub path: PathBuf,
    pub dir: PathBuf,
    pub is_64bit: bool,
}

impl SteamApiLocation {
    pub fn backup_path(&self) -> PathBuf {
        let name = if self.is_64bit {
            "steam_api64_o.dll"
        } else {
            "steam_api_o.dll"
        };
        self.dir.join(name)
    }
}

fn cache_dir_for(kind: DlcUnlockerKind) -> PathBuf {
    LocalAppPaths::data_root()
        .join("tools")
        .join("dlc_unlockers")
        .join(kind.dir_name())
}

fn cached_dll_paths(cache_dir: &Path) -> (PathBuf, PathBuf) {
    let d32 = [
        "unlocker32.dll",
        "steam_api.dll",
        "cream_api32.dll",
        "smoke_api32.dll",
    ]
    .iter()
    .map(|name| cache_dir.join(name))
    .find(|p| p.is_file())
    .unwrap_or_else(|| cache_dir.join("unlocker32.dll"));
    let d64 = [
        "unlocker64.dll",
        "steam_api64.dll",
        "cream_api64.dll",
        "smoke_api64.dll",
    ]
    .iter()
    .map(|name| cache_dir.join(name))
    .find(|p| p.is_file())
    .unwrap_or_else(|| cache_dir.join("unlocker64.dll"));
    (d32, d64)
}

fn is_cache_ready(cache_dir: &Path) -> bool {
    let (d32, d64) = cached_dll_paths(cache_dir);
    d32.is_file() || d64.is_file()
}

fn download_lock(kind: DlcUnlockerKind) -> &'static AsyncMutex<()> {
    static SMOKE_LOCK: OnceLock<AsyncMutex<()>> = OnceLock::new();
    static CREAM_LOCK: OnceLock<AsyncMutex<()>> = OnceLock::new();
    match kind {
        DlcUnlockerKind::SmokeApi => SMOKE_LOCK.get_or_init(|| AsyncMutex::new(())),
        DlcUnlockerKind::CreamApi => CREAM_LOCK.get_or_init(|| AsyncMutex::new(())),
    }
}

/// Recursively locates `steam_api.dll` and `steam_api64.dll` inside `game_dir`.
pub fn find_steam_api_dlls(game_dir: &Path) -> Vec<SteamApiLocation> {
    let mut results = Vec::new();
    if !game_dir.is_dir() {
        return results;
    }
    walk_steam_api(game_dir, 0, &mut results);
    results.sort_by(|a, b| a.path.cmp(&b.path));
    results
}

fn walk_steam_api(dir: &Path, depth: usize, out: &mut Vec<SteamApiLocation>) {
    if depth > MAX_SCAN_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        if file_type.is_dir() {
            walk_steam_api(&path, depth + 1, out);
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name == "steam_api.dll" || name == "steam_api64.dll" {
            out.push(SteamApiLocation {
                dir: dir.to_path_buf(),
                is_64bit: name == "steam_api64.dll",
                path,
            });
        }
    }
}

/// Inspects a game directory for `steam_api[64].dll`, backups, and installed
/// SmokeAPI/CreamAPI configs.
pub fn inspect_unlocker_status(game_dir: Option<&Path>) -> DlcUnlockerStatus {
    let cached_smokeapi = is_cache_ready(&cache_dir_for(DlcUnlockerKind::SmokeApi));
    let cached_creamapi = is_cache_ready(&cache_dir_for(DlcUnlockerKind::CreamApi));

    let Some(dir) = game_dir.filter(|p| p.is_dir()) else {
        return DlcUnlockerStatus {
            installed_kind: InstalledUnlockerKind::None,
            game_dir_exists: false,
            steam_api_32_count: 0,
            steam_api_64_count: 0,
            backup_count: 0,
            can_install: false,
            cached_smokeapi,
            cached_creamapi,
        };
    };

    let locations = find_steam_api_dlls(dir);
    let mut count_32 = 0usize;
    let mut count_64 = 0usize;
    let mut backup_count = 0usize;
    let mut has_smoke_cfg = false;
    let mut has_cream_cfg = false;

    for loc in &locations {
        if loc.is_64bit {
            count_64 += 1;
        } else {
            count_32 += 1;
        }
        if loc.backup_path().is_file() {
            backup_count += 1;
        }
        if loc.dir.join(SMOKEAPI_CONFIG_FILE).is_file() {
            has_smoke_cfg = true;
        }
        if loc.dir.join(CREAMAPI_CONFIG_FILE).is_file() {
            has_cream_cfg = true;
        }
    }

    let installed_kind = if has_smoke_cfg {
        InstalledUnlockerKind::SmokeApi
    } else if has_cream_cfg {
        InstalledUnlockerKind::CreamApi
    } else {
        InstalledUnlockerKind::None
    };

    DlcUnlockerStatus {
        installed_kind,
        game_dir_exists: true,
        steam_api_32_count: count_32,
        steam_api_64_count: count_64,
        backup_count,
        can_install: (count_32 + count_64) > 0,
        cached_smokeapi,
        cached_creamapi,
    }
}

/// Renders SmokeAPI v4 `SmokeAPI.config.json`.
pub fn render_smokeapi_config(dlcs: &[(u32, String)], unlock_all: bool) -> String {
    let mut extra_dlcs = serde_json::Map::new();
    let mut override_dlc_status = serde_json::Map::new();
    let sorted: BTreeMap<u32, &str> = dlcs.iter().map(|(id, name)| (*id, name.as_str())).collect();

    for id in sorted.keys() {
        let key = id.to_string();
        extra_dlcs.insert(key.clone(), serde_json::json!({}));
        if !unlock_all {
            override_dlc_status.insert(key, serde_json::Value::String("unlocked".into()));
        }
    }

    let doc = serde_json::json!({
        "$version": 4,
        "logging": false,
        "log_steam_http": false,
        "default_app_status": if unlock_all { "unlocked" } else { "original" },
        "override_app_status": {},
        "override_dlc_status": override_dlc_status,
        "auto_inject_inventory": true,
        "extra_inventory_items": [],
        "extra_dlcs": extra_dlcs,
    });

    serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".into()) + "\n"
}

/// Renders CreamAPI `cream_api.ini`.
pub fn render_creamapi_ini(app_id: u32, dlcs: &[(u32, String)], unlock_all: bool) -> String {
    let mut out = String::new();
    out.push_str("[steam]\n");
    out.push_str(&format!("appid = {app_id}\n"));
    out.push_str(&format!(
        "unlockall = {}\n",
        if unlock_all { "true" } else { "false" }
    ));
    out.push_str("orgapi = steam_api_o.dll\n");
    out.push_str("orgapi64 = steam_api64_o.dll\n");
    out.push_str("extraprotection = false\n");
    out.push_str("forceoffline = false\n\n");
    out.push_str("[steam_misc]\n");
    out.push_str("disableuserinterface = false\n\n");
    out.push_str("[dlc]\n");

    let sorted: BTreeMap<u32, &str> = dlcs.iter().map(|(id, name)| (*id, name.as_str())).collect();
    for (id, raw_name) in sorted {
        let clean = raw_name.replace(['\r', '\n', '='], " ").trim().to_string();
        let label = if clean.is_empty() {
            format!("DLC_{id}")
        } else {
            clean
        };
        out.push_str(&format!("{id} = {label}\n"));
    }
    out
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
    /// GitHub Releases API SHA-256 digest when published (e.g. `"sha256:<hex>"`).
    #[serde(default)]
    digest: Option<String>,
}

fn validate_github_download_url(url: &str) -> Result<(), String> {
    let parsed = reqwest::Url::parse(url).map_err(|e| format!("Invalid GitHub asset URL: {e}"))?;
    if parsed.scheme() != "https" {
        return Err(format!(
            "Refusing non-HTTPS unlocker asset URL (scheme '{}')",
            parsed.scheme()
        ));
    }
    let host = parsed
        .host_str()
        .map(|h| h.to_ascii_lowercase())
        .unwrap_or_default();
    let allowed = host == "github.com"
        || host.ends_with(".github.com")
        || host == "githubusercontent.com"
        || host.ends_with(".githubusercontent.com");
    if !allowed {
        return Err(format!(
            "Refusing unlocker asset download from non-GitHub host '{host}'"
        ));
    }
    Ok(())
}

fn verify_optional_github_digest(bytes: &[u8], digest: Option<&str>) -> Result<bool, String> {
    use sha2::{Digest, Sha256};
    let Some(raw_digest) = digest.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(false);
    };
    let expected_hex = raw_digest
        .strip_prefix("sha256:")
        .or_else(|| raw_digest.strip_prefix("SHA256:"))
        .unwrap_or(raw_digest);
    let actual_hex = format!("{:x}", Sha256::digest(bytes));
    if !actual_hex.eq_ignore_ascii_case(expected_hex) {
        return Err(format!(
            "SmokeAPI archive failed SHA-256 digest verification (expected {expected_hex}, got {actual_hex})"
        ));
    }
    Ok(true)
}

fn extract_unlocker_dlls_from_zip(
    zip_bytes: &[u8],
    dest_dir: &Path,
) -> Result<(bool, bool), String> {
    let cursor = Cursor::new(zip_bytes);
    let mut archive = zip::ZipArchive::new(cursor)
        .map_err(|e| format!("Failed to open unlocker release ZIP: {e}"))?;

    let mut found_32 = false;
    let mut found_64 = false;
    fs::create_dir_all(dest_dir)
        .map_err(|e| format!("Failed to create unlocker cache dir: {e}"))?;

    for idx in 0..archive.len() {
        let file = archive
            .by_index(idx)
            .map_err(|e| format!("Failed to read ZIP entry: {e}"))?;
        if file.is_dir() {
            continue;
        }
        let Ok(entry_name) = file.name() else {
            continue;
        };
        let file_name = Path::new(entry_name.as_ref())
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();

        let target = if file_name == "smoke_api64.dll"
            || file_name == "cream_api64.dll"
            || file_name == "steam_api64.dll"
        {
            found_64 = true;
            Some(dest_dir.join("unlocker64.dll"))
        } else if file_name == "smoke_api32.dll"
            || file_name == "cream_api32.dll"
            || file_name == "steam_api.dll"
        {
            found_32 = true;
            Some(dest_dir.join("unlocker32.dll"))
        } else {
            None
        };

        if let Some(dest) = target {
            const MAX_UNLOCKER_DLL_BYTES: u64 = 32 * 1024 * 1024;
            let mut buf = Vec::new();
            file.take(MAX_UNLOCKER_DLL_BYTES + 1)
                .read_to_end(&mut buf)
                .map_err(|e| format!("Failed to extract {file_name}: {e}"))?;
            if buf.len() as u64 > MAX_UNLOCKER_DLL_BYTES {
                return Err(format!(
                    "Extracted file {file_name} exceeds maximum allowed size ({MAX_UNLOCKER_DLL_BYTES} bytes)."
                ));
            }
            fs::write(&dest, &buf)
                .map_err(|e| format!("Failed to write {}: {e}", dest.display()))?;
        }
    }

    if !found_32 && !found_64 {
        return Err("Release archive did not contain recognizable 32-bit or 64-bit DLLs.".into());
    }
    Ok((found_32, found_64))
}

/// Ensures SmokeAPI or CreamAPI DLLs are downloaded and cached locally.
pub async fn ensure_unlocker_cached(kind: DlcUnlockerKind) -> Result<PathBuf, String> {
    let _lock = download_lock(kind).lock().await;
    let cache_dir = cache_dir_for(kind);
    if is_cache_ready(&cache_dir) {
        let manifest_path = cache_dir.join(crate::external_tools::manifest::TOOL_MANIFEST_FILE);
        if manifest_path.is_file() {
            let version = fs::read_to_string(cache_dir.join("VERSION"))
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|_| "unknown".to_string());
            if let Err(err) = crate::external_tools::manifest::verify_manifest_integrity(
                &cache_dir,
                kind.display_name(),
                &version,
            ) {
                crate::desk_log_warn!(
                    "dlc",
                    "sm=dlc_unlocker kind={} event=cache_integrity_failed err={} action=refetch",
                    kind.display_name(),
                    err
                );
                let _ = fs::remove_dir_all(&cache_dir);
            } else {
                return Ok(cache_dir);
            }
        } else {
            return Ok(cache_dir);
        }
    }

    let Some(release_url) = kind.github_latest_url() else {
        return Err(format!(
            "{} cannot be auto-downloaded from GitHub. Use SmokeAPI instead, or place {}'s steam_api.dll / steam_api64.dll in {}.",
            kind.display_name(),
            kind.display_name(),
            cache_dir.display()
        ));
    };

    let client = http::shared_client(GITHUB_TIMEOUT_SECS);
    let release: GitHubRelease = client
        .get(release_url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| {
            format!(
                "Failed to query {} latest release: {e}",
                kind.display_name()
            )
        })?
        .error_for_status()
        .map_err(|e| format!("GitHub API error for {}: {e}", kind.display_name()))?
        .json()
        .await
        .map_err(|e| format!("Failed to parse {} release JSON: {e}", kind.display_name()))?;

    let asset = release
        .assets
        .iter()
        .find(|a| a.name.to_ascii_lowercase().ends_with(".zip"))
        .ok_or_else(|| {
            format!(
                "No ZIP asset found in latest {} release.",
                kind.display_name()
            )
        })?;

    validate_github_download_url(&asset.browser_download_url)?;
    let dl_client = http::shared_client(DOWNLOAD_TIMEOUT_SECS);
    let resp = dl_client
        .get(&asset.browser_download_url)
        .send()
        .await
        .map_err(|e| format!("Failed to download {}: {e}", asset.name))?
        .error_for_status()
        .map_err(|e| format!("Download error for {}: {e}", asset.name))?;
    let bytes = http::read_bytes_capped(resp, 32 * 1024 * 1024, "SmokeAPI archive")
        .await
        .map_err(|e| format!("Failed to read {} bytes: {e}", asset.name))?;
    let digest_checked = verify_optional_github_digest(&bytes, asset.digest.as_deref())?;

    let staging = cache_dir.with_extension("staging");
    let _ = fs::remove_dir_all(&staging);
    extract_unlocker_dlls_from_zip(bytes.as_ref(), &staging)?;
    let version_tag = release
        .tag_name
        .clone()
        .unwrap_or_else(|| "unknown".to_string());
    if let Err(err) = fs::write(staging.join("VERSION"), &version_tag) {
        crate::desk_log_warn!(
            "dlc",
            "sm=dlc_unlocker kind={} event=version_write_failed err={}",
            kind.display_name(),
            err
        );
    }
    match crate::external_tools::manifest::build_manifest_for_dir(
        kind.display_name(),
        &version_tag,
        &staging,
    ) {
        Ok(manifest) => {
            if let Err(err) = crate::external_tools::manifest::write_manifest(&staging, &manifest) {
                crate::desk_log_warn!(
                    "dlc",
                    "sm=dlc_unlocker kind={} event=manifest_write_failed err={}",
                    kind.display_name(),
                    err
                );
            }
        }
        Err(err) => {
            crate::desk_log_warn!(
                "dlc",
                "sm=dlc_unlocker kind={} event=manifest_build_failed err={}",
                kind.display_name(),
                err
            );
        }
    }
    crate::desk_log_info!(
        "dlc",
        "sm=dlc_unlocker kind={} event=download_verified tag={} bytes={} digest_checked={}",
        kind.display_name(),
        version_tag,
        bytes.len(),
        digest_checked
    );
    if let Some(parent) = cache_dir.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create {} cache parent: {e}", kind.display_name()))?;
    }
    let backup_dir = cache_dir.with_extension("prev");
    let _ = fs::remove_dir_all(&backup_dir);
    let moved_old = if cache_dir.exists() {
        fs::rename(&cache_dir, &backup_dir).map_err(|e| {
            format!(
                "Failed to rotate previous {} cache: {e}",
                kind.display_name()
            )
        })?;
        true
    } else {
        false
    };
    if let Err(err) = fs::rename(&staging, &cache_dir) {
        if moved_old {
            let _ = fs::rename(&backup_dir, &cache_dir);
        }
        return Err(format!(
            "Failed to finalize {} cache: {err}",
            kind.display_name()
        ));
    }
    if moved_old {
        let _ = fs::remove_dir_all(&backup_dir);
    }

    Ok(cache_dir)
}

fn map_dll_io_error(action: &str, path: &Path, err: &std::io::Error) -> String {
    if err.kind() == std::io::ErrorKind::PermissionDenied || err.raw_os_error() == Some(32) {
        return format!(
            "Cannot {action} {} because it is in use. Close the game first and try again.",
            path.display()
        );
    }
    format!("Failed to {action} {}: {err}", path.display())
}

/// Core directory installer (pure filesystem, unit-testable without network).
pub fn install_unlocker_to_dir(
    game_dir: &Path,
    base_app_id: u32,
    kind: DlcUnlockerKind,
    cache_dir: &Path,
    dlcs: &[(u32, String)],
    unlock_all: bool,
) -> Result<DlcUnlockerOutcome, String> {
    if !game_dir.is_dir() {
        return Err(format!(
            "Game installation folder not found: {}",
            game_dir.display()
        ));
    }
    let locations = find_steam_api_dlls(game_dir);
    if locations.is_empty() {
        return Err(
            "No steam_api.dll or steam_api64.dll found in this game's installation folder.".into(),
        );
    }

    let (dll32, dll64) = cached_dll_paths(cache_dir);
    let config_content = match kind {
        DlcUnlockerKind::SmokeApi => render_smokeapi_config(dlcs, unlock_all),
        DlcUnlockerKind::CreamApi => render_creamapi_ini(base_app_id, dlcs, unlock_all),
    };

    let mut updated_dlls = 0usize;
    let mut written_dirs: HashSet<PathBuf> = HashSet::new();

    for loc in &locations {
        let src_dll = if loc.is_64bit { &dll64 } else { &dll32 };
        if !src_dll.is_file() {
            continue;
        }
        let backup = loc.backup_path();
        // NEVER overwrite an existing original backup!
        if !backup.is_file() {
            fs::copy(&loc.path, &backup).map_err(|e| map_dll_io_error("back up", &loc.path, &e))?;
        }
        fs::copy(src_dll, &loc.path).map_err(|e| map_dll_io_error("replace", &loc.path, &e))?;
        updated_dlls += 1;

        if written_dirs.insert(loc.dir.clone()) {
            let (keep_cfg, remove_cfg) = match kind {
                DlcUnlockerKind::SmokeApi => (SMOKEAPI_CONFIG_FILE, CREAMAPI_CONFIG_FILE),
                DlcUnlockerKind::CreamApi => (CREAMAPI_CONFIG_FILE, SMOKEAPI_CONFIG_FILE),
            };
            let _ = fs::remove_file(loc.dir.join(remove_cfg));
            let cfg_path = loc.dir.join(keep_cfg);
            fs::write(&cfg_path, config_content.as_bytes())
                .map_err(|e| format!("Failed to write {}: {e}", cfg_path.display()))?;
        }
    }

    if updated_dlls == 0 {
        return Err(format!(
            "Cached {} binaries do not match this game's architecture.",
            kind.display_name()
        ));
    }

    let installed_kind = match kind {
        DlcUnlockerKind::SmokeApi => InstalledUnlockerKind::SmokeApi,
        DlcUnlockerKind::CreamApi => InstalledUnlockerKind::CreamApi,
    };

    Ok(DlcUnlockerOutcome {
        installed_kind,
        updated_dlls,
        message: format!(
            "Installed {} across {updated_dlls} Steam API DLL(s).",
            kind.display_name()
        ),
    })
}

/// Core directory uninstaller: restores `steam_api[64]_o.dll` and removes configs.
pub fn uninstall_unlocker_from_dir(game_dir: &Path) -> Result<DlcUnlockerOutcome, String> {
    if !game_dir.is_dir() {
        return Err(format!(
            "Game installation folder not found: {}",
            game_dir.display()
        ));
    }

    let locations = find_steam_api_dlls(game_dir);
    let mut restored_dlls = 0usize;
    let mut cleaned_dirs: HashSet<PathBuf> = HashSet::new();

    for loc in &locations {
        let backup = loc.backup_path();
        if backup.is_file() {
            fs::copy(&backup, &loc.path).map_err(|e| map_dll_io_error("restore", &loc.path, &e))?;
            fs::remove_file(&backup).map_err(|e| map_dll_io_error("remove backup", &backup, &e))?;
            restored_dlls += 1;
        }
        if cleaned_dirs.insert(loc.dir.clone()) {
            let _ = fs::remove_file(loc.dir.join(SMOKEAPI_CONFIG_FILE));
            let _ = fs::remove_file(loc.dir.join(CREAMAPI_CONFIG_FILE));
        }
    }

    Ok(DlcUnlockerOutcome {
        installed_kind: InstalledUnlockerKind::None,
        updated_dlls: restored_dlls,
        message: if restored_dlls > 0 {
            format!(
                "Restored {restored_dlls} original Steam API DLL(s) and removed unlocker config."
            )
        } else {
            "Removed unlocker config (no backup DLLs needed restoring).".into()
        },
    })
}

/// Full async install flow: downloads cache outside the game lock, then
/// installs under `core::game_mutations::acquire`.
pub async fn install_unlocker(
    steam_root: &Path,
    game_dir: &Path,
    base_app_id: u32,
    kind: DlcUnlockerKind,
    dlcs: &[(u32, String)],
    unlock_all: bool,
) -> Result<DlcUnlockerOutcome, String> {
    let cache_dir = ensure_unlocker_cached(kind).await?;
    let _guard = game_mutations::acquire(steam_root, base_app_id, "dlc_unlocker_install").await?;
    install_unlocker_to_dir(game_dir, base_app_id, kind, &cache_dir, dlcs, unlock_all)
}

/// Full async uninstall flow under `core::game_mutations::acquire`.
pub async fn uninstall_unlocker(
    steam_root: &Path,
    game_dir: &Path,
    base_app_id: u32,
) -> Result<DlcUnlockerOutcome, String> {
    let _guard = game_mutations::acquire(steam_root, base_app_id, "dlc_unlocker_uninstall").await?;
    uninstall_unlocker_from_dir(game_dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn render_configs_produce_valid_smokeapi_json_and_creamapi_ini() {
        let dlcs = vec![(2001, "Alpha Pack".into()), (2002, "Beta=Pack".into())];
        let smoke = render_smokeapi_config(&dlcs, false);
        let parsed: serde_json::Value = serde_json::from_str(&smoke).expect("valid json");
        assert_eq!(parsed["$version"], 4);
        assert_eq!(parsed["default_app_status"], "original");
        assert_eq!(parsed["override_dlc_status"]["2001"], "unlocked");
        assert!(parsed["extra_dlcs"]["2002"].is_object());

        let ini = render_creamapi_ini(1000, &dlcs, true);
        assert!(ini.contains("appid = 1000"));
        assert!(ini.contains("unlockall = true"));
        assert!(ini.contains("2001 = Alpha Pack"));
        assert!(ini.contains("2002 = Beta Pack"));
    }

    #[test]
    fn install_switch_and_uninstall_preserve_original_dll_backup() {
        let game_tmp = tempdir().unwrap();
        let cache_smoke = tempdir().unwrap();
        let cache_cream = tempdir().unwrap();

        let bin_dir = game_tmp.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let api64 = bin_dir.join("steam_api64.dll");
        fs::write(&api64, b"ORIGINAL_VALVE_DLL").unwrap();

        fs::write(cache_smoke.path().join("unlocker64.dll"), b"SMOKE_DLL").unwrap();
        fs::write(cache_cream.path().join("unlocker64.dll"), b"CREAM_DLL").unwrap();

        let dlcs = vec![(2001, "DLC 1".into())];

        // Install SmokeAPI
        let res1 = install_unlocker_to_dir(
            game_tmp.path(),
            1000,
            DlcUnlockerKind::SmokeApi,
            cache_smoke.path(),
            &dlcs,
            true,
        )
        .expect("install smoke");
        assert_eq!(res1.updated_dlls, 1);
        assert_eq!(fs::read(&api64).unwrap(), b"SMOKE_DLL");
        assert_eq!(
            fs::read(bin_dir.join("steam_api64_o.dll")).unwrap(),
            b"ORIGINAL_VALVE_DLL"
        );
        assert!(bin_dir.join(SMOKEAPI_CONFIG_FILE).is_file());

        // Switch to CreamAPI: original backup MUST remain ORIGINAL_VALVE_DLL
        let res2 = install_unlocker_to_dir(
            game_tmp.path(),
            1000,
            DlcUnlockerKind::CreamApi,
            cache_cream.path(),
            &dlcs,
            true,
        )
        .expect("switch cream");
        assert_eq!(res2.installed_kind, InstalledUnlockerKind::CreamApi);
        assert_eq!(fs::read(&api64).unwrap(), b"CREAM_DLL");
        assert_eq!(
            fs::read(bin_dir.join("steam_api64_o.dll")).unwrap(),
            b"ORIGINAL_VALVE_DLL"
        );
        assert!(!bin_dir.join(SMOKEAPI_CONFIG_FILE).exists());
        assert!(bin_dir.join(CREAMAPI_CONFIG_FILE).is_file());

        // Uninstall: restores ORIGINAL_VALVE_DLL and removes backup + config
        let res3 = uninstall_unlocker_from_dir(game_tmp.path()).expect("uninstall");
        assert_eq!(res3.installed_kind, InstalledUnlockerKind::None);
        assert_eq!(fs::read(&api64).unwrap(), b"ORIGINAL_VALVE_DLL");
        assert!(!bin_dir.join("steam_api64_o.dll").exists());
        assert!(!bin_dir.join(CREAMAPI_CONFIG_FILE).exists());
    }
}
