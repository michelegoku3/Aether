//! Native Windows x64 Steam client downgrade engine.
//!
//! Downloads the pinned Valve client manifest and packages from Valve's CDN,
//! verifies every package's SHA-256 before touching the Steam directory, backs
//! up `steam.cfg` / `package/beta`, serves the verified files over an ephemeral
//! `127.0.0.1:0` HTTP server to `steam.exe -forcesteamupdate`, freezes client
//! updates via [`SteamUpdateGuard`], verifies the resulting build ID, and
//! restarts Steam.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, Semaphore};
use tokio::task::JoinSet;

use crate::steam::resolve::resolve_steam_path;
use crate::steam::update_advisory::{
    detect_local_steam_build, detect_local_steam_channel, has_valid_manifest_url,
    resolve_remote_policy, SteamChannel,
};
use crate::steam::update_guard::SteamUpdateGuard;

pub const STEAM_DOWNGRADE_PROGRESS_EVENT: &str = "steam-downgrade://progress";

const VALVE_CDN_BASE: &str = "https://media.steampowered.com/client/";
const MANIFEST_FILE_NAME: &str = "steam_client_win64";
const MAX_CONCURRENT_DOWNLOADS: usize = 4;
const MANIFEST_TIMEOUT: Duration = Duration::from_secs(30);
const PACKAGE_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const PACKAGE_READ_TIMEOUT: Duration = Duration::from_secs(180);
const BOOTSTRAPPER_TIMEOUT: Duration = Duration::from_secs(300);
const STEAM_RUNNING_REFUSE_ERROR: &str =
    "Steam is currently running. Close Steam completely before downgrading the Steam client.";
const REQUIRED_STEAM_CORE_FILES: [&str; 4] = [
    "steam.exe",
    "steamui.dll",
    "steamclient64.dll",
    "bin/x86launcher.exe",
];
const BOOTSTRAP_LOG_MAX_DELTA_BYTES: u64 = 64 * 1024;
const MAX_CLEANUP_WARNINGS: usize = 8;
const MAX_LOG_DETAIL_CHARS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SteamDowngradePhase {
    FetchingManifest,
    Downloading,
    ClosingSteam,
    Applying,
    Verifying,
    Restarting,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SteamDowngradeProgress {
    pub phase: SteamDowngradePhase,
    pub completed_packages: usize,
    pub total_packages: usize,
    pub target_build: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestPackage {
    pub name: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedManifest {
    pub version: u64,
    pub packages: Vec<ManifestPackage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteamSyncDirection {
    Update,
    Downgrade,
    Sync,
}

impl SteamSyncDirection {
    pub fn from_builds(local: Option<u64>, target: u64) -> Self {
        match local {
            Some(b) if b < target => Self::Update,
            Some(b) if b > target => Self::Downgrade,
            _ => Self::Sync,
        }
    }

    pub const fn log_category(self) -> &'static str {
        match self {
            Self::Update => "steam_update",
            Self::Downgrade => "steam_downgrade",
            Self::Sync => "steam_sync",
        }
    }

    pub const fn noun(self) -> &'static str {
        match self {
            Self::Update => "update",
            Self::Downgrade => "downgrade",
            Self::Sync => "sync",
        }
    }

    pub const fn past_tense(self) -> &'static str {
        match self {
            Self::Update => "updated",
            Self::Downgrade => "downgraded",
            Self::Sync => "synced",
        }
    }
}

/// Returns `true` while a Steam client update/downgrade sync is active.
#[cfg(test)]
pub fn is_in_progress() -> bool {
    crate::core::op_gate::is_active(crate::core::op_gate::GlobalOp::SteamSync)
}

/// Process-wide mutual exclusion guard preventing concurrent downgrade runs.
#[derive(Debug)]
pub struct DowngradeGuard(#[allow(dead_code)] crate::core::op_gate::GlobalOpGuard<'static>);

impl DowngradeGuard {
    pub fn try_acquire() -> Result<Self, String> {
        crate::core::op_gate::try_acquire(
            crate::core::op_gate::GlobalOp::SteamSync,
            "steam_downgrade",
        )
        .map(Self)
    }
}

#[derive(Debug, Clone)]
pub struct DowngradeBackup {
    pub dir: PathBuf,
    pub had_steam_cfg: bool,
    pub had_beta_marker: bool,
}

fn is_safe_package_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && !name.contains('\0')
        && !name.contains('?')
        && !name.contains('#')
}

fn is_valid_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Parses a Valve `steam_client_win64` KV1 manifest and verifies its version
/// matches `expected_build`.
pub fn parse_client_manifest(raw: &str, expected_build: u64) -> Result<ParsedManifest, String> {
    let version_re = Regex::new(r#""version"\s+"(\d+)""#)
        .map_err(|e| format!("Failed to compile version regex: {e}"))?;
    let version = version_re
        .captures(raw)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<u64>().ok())
        .ok_or_else(|| "Downloaded manifest does not contain a valid version field.".to_string())?;

    if version != expected_build {
        return Err(format!(
            "Downloaded manifest version ({version}) does not match expected approved build ({expected_build})."
        ));
    }

    let block_re = Regex::new(r#"(?ms)^\s+"[^"]+"\r?\n\s+\{(.*?)^\s+\}"#)
        .map_err(|e| format!("Failed to compile block regex: {e}"))?;
    let pair_re = Regex::new(r#""([^"]+)"\s+"([^"]+)""#)
        .map_err(|e| format!("Failed to compile pair regex: {e}"))?;

    let mut packages = Vec::new();
    let mut seen: HashMap<String, String> = HashMap::new();

    for cap in block_re.captures_iter(raw) {
        let body = &cap[1];
        let mut fields: HashMap<&str, &str> = HashMap::new();
        for pair in pair_re.captures_iter(body) {
            if let (Some(k), Some(v)) = (pair.get(1), pair.get(2)) {
                fields.insert(k.as_str(), v.as_str());
            }
        }

        if !fields.contains_key("file") {
            continue;
        }

        let (name, sha_raw) = if let Some(&zipvz) = fields.get("zipvz") {
            let sha = fields
                .get("sha2vz")
                .copied()
                .ok_or_else(|| format!("Manifest entry '{zipvz}' is missing sha2vz."))?;
            (zipvz, sha)
        } else {
            let file = fields["file"];
            let sha = fields
                .get("sha2")
                .copied()
                .ok_or_else(|| format!("Manifest entry '{file}' is missing sha2."))?;
            (file, sha)
        };

        if !is_safe_package_name(name) {
            return Err(format!("Manifest contains unsafe package name: '{name}'"));
        }

        let sha_lower = sha_raw.trim().to_ascii_lowercase();
        if !is_valid_sha256_hex(&sha_lower) {
            return Err(format!(
                "Manifest entry '{name}' has an invalid SHA-256 digest."
            ));
        }

        if let Some(existing_sha) = seen.get(name) {
            if existing_sha != &sha_lower {
                return Err(format!(
                    "Manifest entry '{name}' appears twice with conflicting SHA-256 digests."
                ));
            }
            continue;
        }

        seen.insert(name.to_string(), sha_lower.clone());
        packages.push(ManifestPackage {
            name: name.to_string(),
            sha256: sha_lower,
        });
    }

    if packages.is_empty() {
        return Err("Downloaded manifest contains no downloadable packages.".to_string());
    }

    Ok(ParsedManifest { version, packages })
}

/// Computes the lowercase hex SHA-256 digest of a file using streaming reads.
pub fn sha256_file_hex(path: &Path) -> Result<String, String> {
    let file = File::open(path).map_err(|e| format!("Failed to open '{}': {e}", path.display()))?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];

    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("Failed to read '{}': {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }

    Ok(hex_encode(&hasher.finalize()))
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Backs up `steam.cfg` and `package/beta` into the temporary work directory
/// before mutating the Steam folder, so no leftover backup folders are created
/// inside `<Steam>`.
pub fn backup_steam_config(
    steam_dir: &Path,
    backup_parent: &Path,
    stamp: &str,
) -> Result<DowngradeBackup, String> {
    let backup_dir = backup_parent.join(format!("backup-{stamp}"));
    fs::create_dir_all(&backup_dir).map_err(|e| {
        format!(
            "Failed to create downgrade backup folder '{}': {e}",
            backup_dir.display()
        )
    })?;

    let cfg_src = steam_dir.join("steam.cfg");
    let had_steam_cfg = cfg_src.is_file();
    if had_steam_cfg {
        fs::copy(&cfg_src, backup_dir.join("steam.cfg"))
            .map_err(|e| format!("Failed to back up steam.cfg: {e}"))?;
    }

    let beta_src = steam_dir.join("package").join("beta");
    let had_beta_marker = beta_src.is_file();
    if had_beta_marker {
        fs::copy(&beta_src, backup_dir.join("beta"))
            .map_err(|e| format!("Failed to back up package/beta: {e}"))?;
    }

    Ok(DowngradeBackup {
        dir: backup_dir,
        had_steam_cfg,
        had_beta_marker,
    })
}

/// Restores `steam.cfg` from a downgrade backup when the bootstrapper fails so
/// a previously blocked installation is never left silently unblocked.
pub fn restore_steam_cfg_if_present(
    steam_dir: &Path,
    backup: &DowngradeBackup,
) -> Result<(), String> {
    if !backup.had_steam_cfg {
        return Ok(());
    }
    let src = backup.dir.join("steam.cfg");
    if !src.is_file() {
        return Ok(());
    }
    fs::copy(&src, steam_dir.join("steam.cfg"))
        .map_err(|e| format!("Failed to restore steam.cfg from backup: {e}"))?;
    Ok(())
}

/// Ephemeral `127.0.0.1:0` HTTP/1.1 server serving only the verified manifest
/// and package allowlist to Steam's bootstrapper.
pub struct LocalPackageServer {
    port: u16,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl LocalPackageServer {
    pub async fn start(
        manifest_path: PathBuf,
        allowed_files: HashMap<String, PathBuf>,
        log_cat: &'static str,
    ) -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("Failed to bind local Steam sync HTTP server: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("Failed to read local server port: {e}"))?
            .port();

        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let manifest = Arc::new(manifest_path);
        let allowed = Arc::new(allowed_files);

        crate::desk_log_info!(
            log_cat,
            "Local package server listening on http://127.0.0.1:{} ({} verified packages)",
            port,
            allowed.len()
        );

        let connection_limit = Arc::new(Semaphore::new(16));
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => {
                        crate::desk_log_info!(log_cat, "Local package server shutting down (port {})", port);
                        break;
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, _peer)) => {
                                let Ok(permit) = Arc::clone(&connection_limit).try_acquire_owned() else {
                                    crate::desk_log_warn!(log_cat, "Local server rejected connection: max concurrency reached");
                                    continue;
                                };
                                let manifest = Arc::clone(&manifest);
                                let allowed = Arc::clone(&allowed);
                                tokio::spawn(async move {
                                    let _permit = permit;
                                    if let Err(err) = handle_http_connection(stream, &manifest, &allowed, log_cat).await {
                                        crate::desk_log_warn!(log_cat, "Local server connection error: {}", err);
                                    }
                                });
                            }
                            Err(err) => {
                                crate::desk_log_warn!(log_cat, "Local server accept error: {}", err);
                                break;
                            }
                        }
                    }
                }
            }
        });

        Ok(Self {
            port,
            shutdown_tx: Some(shutdown_tx),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for LocalPackageServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

async fn handle_http_connection(
    mut stream: TcpStream,
    manifest_path: &Path,
    allowed_files: &HashMap<String, PathBuf>,
    log_cat: &'static str,
) -> Result<(), String> {
    let mut header_buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];

    loop {
        let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut chunk))
            .await
            .map_err(|_| "header read timed out".to_string())?
            .map_err(|e| format!("read failed: {e}"))?;
        if n == 0 {
            return Ok(());
        }
        header_buf.extend_from_slice(&chunk[..n]);
        if header_buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if header_buf.len() >= 8192 {
            let _ = stream
                .write_all(b"HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
            return Ok(());
        }
    }

    let request_text = String::from_utf8_lossy(&header_buf);
    let request_line = request_text.lines().next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("");

    let is_head = method.eq_ignore_ascii_case("HEAD");
    if !method.eq_ignore_ascii_case("GET") && !is_head {
        let _ = stream
            .write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
        return Ok(());
    }

    let path_only = raw_target.split('?').next().unwrap_or("");
    let requested_name = path_only.trim_start_matches('/');

    let resolved: Option<&Path> = if !is_safe_package_name(requested_name) {
        None
    } else if requested_name.starts_with(MANIFEST_FILE_NAME) {
        Some(manifest_path)
    } else {
        allowed_files.get(requested_name).map(PathBuf::as_path)
    };

    let Some(file_path) = resolved else {
        crate::desk_log_warn!(
            log_cat,
            "Local server: {} {} -> 404 Not Found",
            method,
            raw_target
        );
        let _ = stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
        return Ok(());
    };

    let meta = tokio::fs::metadata(file_path)
        .await
        .map_err(|e| format!("metadata failed for '{}': {e}", file_path.display()))?;
    let len = meta.len();

    let headers = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(headers.as_bytes())
        .await
        .map_err(|e| format!("write headers failed: {e}"))?;

    if !is_head {
        let mut file = tokio::fs::File::open(file_path)
            .await
            .map_err(|e| format!("open failed for '{}': {e}", file_path.display()))?;
        tokio::io::copy(&mut file, &mut stream)
            .await
            .map_err(|e| format!("stream body failed: {e}"))?;
    }

    let _ = stream.shutdown().await;
    crate::desk_log_info!(
        log_cat,
        "Local server: {} {} -> 200 OK ({} bytes)",
        method,
        requested_name,
        len
    );
    Ok(())
}

fn utc_backup_stamp() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let days = seconds.div_euclid(86_400);
    let of_day = seconds.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 }.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096).div_euclid(365);
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2).div_euclid(153);
    let day = doy - (153 * mp + 2).div_euclid(5) + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        of_day / 3_600,
        (of_day % 3_600) / 60,
        of_day % 60
    )
}

async fn download_single_package(
    client: reqwest::Client,
    work_dir: PathBuf,
    pkg: ManifestPackage,
    log_cat: &'static str,
) -> Result<(String, PathBuf), String> {
    let dest = work_dir.join(&pkg.name);
    if dest.is_file() {
        let check_path = dest.clone();
        let existing_hash = tokio::task::spawn_blocking(move || sha256_file_hex(&check_path))
            .await
            .map_err(|e| format!("SHA-256 task failed: {e}"))??;
        if existing_hash == pkg.sha256 {
            crate::desk_log_info!(
                log_cat,
                "Package cache hit (SHA-256 verified): {}",
                pkg.name
            );
            return Ok((pkg.name, dest));
        }
        crate::desk_log_warn!(
            log_cat,
            "Cached package '{}' failed SHA-256 check; re-downloading",
            pkg.name
        );
        let _ = fs::remove_file(&dest);
    }

    let url = format!("{}{}", VALVE_CDN_BASE, pkg.name);
    crate::desk_log_info!(log_cat, "Downloading package: {}", pkg.name);

    let mut response = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Failed to download '{}': {e}", pkg.name))?;
    if !response.status().is_success() {
        return Err(format!(
            "Valve CDN returned HTTP {} for '{}'.",
            response.status().as_u16(),
            pkg.name
        ));
    }

    let part_path = work_dir.join(format!("{}.part", pkg.name));
    let mut file = File::create(&part_path)
        .map_err(|e| format!("Failed to create '{}': {e}", part_path.display()))?;
    let mut hasher = Sha256::new();
    let mut total_bytes: u64 = 0;

    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| format!("Download stream interrupted for '{}': {e}", pkg.name))?
    {
        file.write_all(&chunk)
            .map_err(|e| format!("Failed writing '{}': {e}", part_path.display()))?;
        hasher.update(&chunk);
        total_bytes += chunk.len() as u64;
    }

    file.flush()
        .map_err(|e| format!("Failed flushing '{}': {e}", part_path.display()))?;
    drop(file);

    let actual_sha = hex_encode(&hasher.finalize());
    if actual_sha != pkg.sha256 {
        let _ = fs::remove_file(&part_path);
        return Err(format!(
            "SHA-256 mismatch for '{}' (expected {}, got {}). Steam was not modified.",
            pkg.name, pkg.sha256, actual_sha
        ));
    }

    if dest.exists() {
        let _ = fs::remove_file(&dest);
    }
    fs::rename(&part_path, &dest)
        .map_err(|e| format!("Failed finalizing package '{}': {e}", pkg.name))?;

    crate::desk_log_info!(
        log_cat,
        "Verified package '{}' ({} bytes, SHA-256 OK)",
        pkg.name,
        total_bytes
    );
    Ok((pkg.name, dest))
}

async fn download_and_verify_packages<F>(
    work_dir: &Path,
    packages: Vec<ManifestPackage>,
    target_build: u64,
    on_progress: Arc<F>,
    log_cat: &'static str,
) -> Result<HashMap<String, PathBuf>, String>
where
    F: Fn(SteamDowngradeProgress) + Send + Sync + 'static,
{
    let total = packages.len();
    let completed = Arc::new(AtomicUsize::new(0));
    let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_DOWNLOADS));
    let client =
        crate::updater::http::update_client_with(PACKAGE_CONNECT_TIMEOUT, PACKAGE_READ_TIMEOUT);

    on_progress(SteamDowngradeProgress {
        phase: SteamDowngradePhase::Downloading,
        completed_packages: 0,
        total_packages: total,
        target_build,
    });

    let mut set = JoinSet::new();
    for pkg in packages {
        let sem = Arc::clone(&semaphore);
        let client = client.clone();
        let dir = work_dir.to_path_buf();
        let done = Arc::clone(&completed);
        let progress_cb = Arc::clone(&on_progress);

        set.spawn(async move {
            let _permit = sem
                .acquire_owned()
                .await
                .map_err(|_| "Download scheduler closed.".to_string())?;
            let result = download_single_package(client, dir, pkg, log_cat).await?;
            let finished = done.fetch_add(1, Ordering::AcqRel) + 1;
            progress_cb(SteamDowngradeProgress {
                phase: SteamDowngradePhase::Downloading,
                completed_packages: finished,
                total_packages: total,
                target_build,
            });
            Ok::<(String, PathBuf), String>(result)
        });
    }

    let mut verified_files = HashMap::with_capacity(total);
    let mut expected_names = HashSet::with_capacity(total);
    while let Some(joined) = set.join_next().await {
        let (name, path) = joined.map_err(|e| format!("Package download task panicked: {e}"))??;
        expected_names.insert(name.clone());
        verified_files.insert(name, path);
    }

    if verified_files.len() != total {
        return Err(format!(
            "Incomplete package download ({}/{}). Steam was not modified.",
            verified_files.len(),
            total
        ));
    }

    Ok(verified_files)
}

fn run_bootstrapper_blocking(
    steam_dir: &Path,
    port: u16,
    direction: SteamSyncDirection,
) -> Result<i32, String> {
    let log_cat = direction.log_category();
    let noun = direction.noun();
    let steam_exe = steam_dir.join("steam.exe");
    let override_url = format!("http://127.0.0.1:{port}");
    crate::desk_log_info!(
        log_cat,
        "Launching Steam bootstrapper: '{}' -forcesteamupdate -forcepackagedownload -overridepackageurl {} -exitsteam",
        steam_exe.display(),
        override_url
    );

    let mut child = Command::new(&steam_exe)
        .args([
            "-forcesteamupdate",
            "-forcepackagedownload",
            "-overridepackageurl",
            &override_url,
            "-exitsteam",
        ])
        .current_dir(steam_dir)
        .spawn()
        .map_err(|e| format!("Failed to start steam.exe for {noun}: {e}"))?;

    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let code = status.code().unwrap_or(-1);
                crate::desk_log_info!(
                    log_cat,
                    "Steam bootstrapper exited after {:.1}s with exit code {}",
                    started.elapsed().as_secs_f32(),
                    code
                );
                return Ok(code);
            }
            Ok(None) => {
                if started.elapsed() >= BOOTSTRAPPER_TIMEOUT {
                    crate::desk_log_error!(
                        log_cat,
                        "Steam bootstrapper timed out after {}s; terminating process",
                        BOOTSTRAPPER_TIMEOUT.as_secs()
                    );
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "Steam {noun} timed out after {} seconds.",
                        BOOTSTRAPPER_TIMEOUT.as_secs()
                    ));
                }
                std::thread::sleep(Duration::from_millis(400));
            }
            Err(err) => {
                return Err(format!(
                    "Failed while waiting for Steam bootstrapper: {err}"
                ));
            }
        }
    }
}

/// Pinned sync only runs on the Stable channel; Beta installations are never
/// altered by AetherDesk.
pub(crate) fn require_stable_channel(channel: SteamChannel) -> Result<(), String> {
    match channel {
        SteamChannel::Stable => Ok(()),
        SteamChannel::Beta => Err(
            "Steam is on the Beta channel. Switch to Stable in Steam settings before updating or downgrading."
                .to_string(),
        ),
        SteamChannel::Unknown => Err(
            "Could not verify the Steam client channel. Ensure Steam is on the Stable channel and try again."
                .to_string(),
        ),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamInstallIntegrity {
    pub missing_or_empty: Vec<String>,
}

impl SteamInstallIntegrity {
    pub fn is_ok(&self) -> bool {
        self.missing_or_empty.is_empty()
    }
}

/// Checks that the essential Steam client binaries exist as non-empty files.
/// Reading `package/steam_client_win64.manifest` alone can report a target
/// build even when non-atomic replacement left core executables missing.
pub fn verify_installed_steam_files(steam_dir: &Path) -> SteamInstallIntegrity {
    let mut missing_or_empty = Vec::new();
    for rel in REQUIRED_STEAM_CORE_FILES {
        let mut path = steam_dir.to_path_buf();
        for component in rel.split('/') {
            path = path.join(component);
        }
        let ok = fs::metadata(&path)
            .map(|meta| meta.is_file() && meta.len() > 0)
            .unwrap_or(false);
        if !ok {
            missing_or_empty.push(rel.to_string());
        }
    }
    SteamInstallIntegrity { missing_or_empty }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BootstrapLogReport {
    pub non_atomic_fallback: bool,
    pub commit_failed: bool,
    pub commit_failed_detail: Option<String>,
    pub verify_mismatch: Option<String>,
    pub cleanup_warnings: Vec<String>,
    pub update_complete: bool,
}

fn truncate_log_detail(line: &str) -> String {
    if line.chars().count() <= MAX_LOG_DETAIL_CHARS {
        return line.to_string();
    }
    let mut out: String = line.chars().take(MAX_LOG_DETAIL_CHARS - 3).collect();
    out.push_str("...");
    out
}

/// Captures the byte length of `<steam_dir>/logs/bootstrap_log.txt` before
/// running the bootstrapper so post-sync diagnostics only inspect new lines.
pub fn snapshot_bootstrap_log_offset(steam_dir: &Path) -> u64 {
    let path = steam_dir.join("logs").join("bootstrap_log.txt");
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// Reads the bounded tail appended to `bootstrap_log.txt` since `start_offset`.
/// If the file rotated or truncated below `start_offset`, reads from the tail.
pub fn read_bootstrap_log_delta(steam_dir: &Path, start_offset: u64, max_bytes: u64) -> String {
    let path = steam_dir.join("logs").join("bootstrap_log.txt");
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return String::new();
    };
    if len == 0 || max_bytes == 0 {
        return String::new();
    }

    let seek_pos = if len < start_offset || len.saturating_sub(start_offset) > max_bytes {
        len.saturating_sub(max_bytes)
    } else {
        start_offset
    };

    if file.seek(SeekFrom::Start(seek_pos)).is_err() {
        return String::new();
    }

    let mut buf = Vec::new();
    if file.take(max_bytes).read_to_end(&mut buf).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// Extracts bootstrapper health signals from a `bootstrap_log.txt` delta.
pub fn analyze_bootstrap_log_delta(delta: &str) -> BootstrapLogReport {
    let mut report = BootstrapLogReport::default();

    for raw_line in delta.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.contains("Bad NTFS transaction canary detected")
            || line.contains("using non-atomic replacement")
        {
            report.non_atomic_fallback = true;
        }
        if line.contains("BCommitUpdatedFiles: failed") {
            report.commit_failed = true;
            if report.commit_failed_detail.is_none() {
                report.commit_failed_detail = Some(truncate_log_detail(line));
            }
        }
        if line.contains("Failed to apply update, reverting") {
            report.commit_failed = true;
            if report.commit_failed_detail.is_none() {
                report.commit_failed_detail = Some(truncate_log_detail(line));
            }
        }
        if line.contains("BVerifyInstalledFiles:") && report.verify_mismatch.is_none() {
            report.verify_mismatch = Some(truncate_log_detail(line));
        }
        if (line.contains("Could not remove backup file")
            || line.contains("Failed to clean up after update"))
            && report.cleanup_warnings.len() < MAX_CLEANUP_WARNINGS
        {
            report.cleanup_warnings.push(truncate_log_detail(line));
        }
        if line.contains("Update complete") {
            report.update_complete = true;
        }
    }

    report
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OldBackupCleanupReport {
    pub removed: Vec<String>,
    pub failed: Vec<(String, String)>,
}

/// Removes direct-child `*.old` backups left behind by Steam's non-atomic
/// updater only when the matching live sibling exists with the same file/dir
/// kind and neither entry is a symlink. Never recurses into subdirectories.
pub fn cleanup_stale_steam_old_backups(steam_dir: &Path) -> OldBackupCleanupReport {
    let mut report = OldBackupCleanupReport::default();
    let Ok(entries) = fs::read_dir(steam_dir) else {
        return report;
    };

    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.len() <= 4 || !name[name.len() - 4..].eq_ignore_ascii_case(".old") {
            continue;
        }
        let base_name = &name[..name.len() - 4];
        if base_name.is_empty() {
            continue;
        }

        let entry_path = entry.path();
        let Ok(entry_meta) = fs::symlink_metadata(&entry_path) else {
            continue;
        };
        if entry_meta.file_type().is_symlink() {
            continue;
        }

        let base_path = steam_dir.join(base_name);
        let Ok(base_meta) = fs::symlink_metadata(&base_path) else {
            continue;
        };
        if base_meta.file_type().is_symlink() {
            continue;
        }

        let result = if entry_meta.is_file() && base_meta.is_file() {
            fs::remove_file(&entry_path)
        } else if entry_meta.is_dir() && base_meta.is_dir() {
            fs::remove_dir_all(&entry_path)
        } else {
            continue;
        };

        match result {
            Ok(()) => report.removed.push(name),
            Err(err) => report.failed.push((name, err.to_string())),
        }
    }

    report
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PostSyncDecision {
    CommitAndFreeze,
    AbortRestoreSteamCfg { reason: String },
    AbortLeaveUnlocked { reason: String },
}

/// Explicit state machine deciding whether to freeze `steam.cfg`, restore the
/// previous `steam.cfg`, or leave updates unlocked so Steam can self-repair.
/// Missing or empty core binaries take priority over the manifest build ID
/// because freezing `steam.cfg` over a broken install disables Steam's own
/// verifier on subsequent launches.
pub fn decide_post_sync_action(
    direction: SteamSyncDirection,
    expected_build: u64,
    detected_build: Option<u64>,
    integrity: &SteamInstallIntegrity,
    bootstrap_report: &BootstrapLogReport,
) -> PostSyncDecision {
    let noun = direction.noun();
    if !integrity.is_ok() {
        let missing = integrity.missing_or_empty.join(", ");
        let detail = bootstrap_report
            .commit_failed_detail
            .as_deref()
            .map(|line| format!(" Bootstrapper detail: {line}."))
            .unwrap_or_default();
        return PostSyncDecision::AbortLeaveUnlocked {
            reason: format!(
                "Steam {noun} left core files missing or empty ({missing}).{detail} steam.cfg was left unlocked so Steam can self-repair on the next launch. If it fails again, run steam.exe as Administrator or delete the Steam 'package' folder."
            ),
        };
    }

    if bootstrap_report.commit_failed {
        let detail = bootstrap_report
            .commit_failed_detail
            .as_deref()
            .unwrap_or("Failed to apply update, reverting");
        return PostSyncDecision::AbortRestoreSteamCfg {
            reason: format!(
                "Steam bootstrapper failed to commit the {noun} ({detail}). Try running as Administrator, check antivirus exclusions for the Steam folder, or delete the Steam 'package' folder and retry."
            ),
        };
    }

    if detected_build != Some(expected_build) {
        let note = if bootstrap_report.non_atomic_fallback {
            " (Steam fell back to non-atomic replacement.)"
        } else {
            ""
        };
        return PostSyncDecision::AbortRestoreSteamCfg {
            reason: format!(
                "Steam {noun} did not land on build {expected_build} (detected: {:?}).{note} Check the Logs tab for details.",
                detected_build
            ),
        };
    }

    PostSyncDecision::CommitAndFreeze
}

fn log_old_backup_cleanup(phase: &str, report: &OldBackupCleanupReport, log_cat: &'static str) {
    if !report.removed.is_empty() {
        crate::desk_log_info!(
            log_cat,
            "{phase}: removed {} stale Steam *.old backup(s): {}",
            report.removed.len(),
            report.removed.join(", ")
        );
    }
    if !report.failed.is_empty() {
        let summary = report
            .failed
            .iter()
            .map(|(name, err)| format!("{name} ({err})"))
            .collect::<Vec<_>>()
            .join(", ");
        crate::desk_log_warn!(
            log_cat,
            "{phase}: could not remove {} stale Steam *.old backup(s): {}",
            report.failed.len(),
            summary
        );
    }
}

fn restore_cfg_if_intact(
    steam_dir: &Path,
    backup: &DowngradeBackup,
    context: &str,
    log_cat: &'static str,
) {
    let integrity = verify_installed_steam_files(steam_dir);
    if integrity.is_ok() {
        match restore_steam_cfg_if_present(steam_dir, backup) {
            Ok(()) => {
                if backup.had_steam_cfg {
                    crate::desk_log_info!(
                        log_cat,
                        "{context}: core files intact; restored previous steam.cfg"
                    );
                }
            }
            Err(err) => {
                crate::desk_log_warn!(
                    log_cat,
                    "{context}: failed to restore previous steam.cfg: {err}"
                );
            }
        }
    } else {
        crate::desk_log_warn!(
            log_cat,
            "{context}: core files incomplete ({}); leaving steam.cfg unlocked so Steam can self-repair",
            integrity.missing_or_empty.join(", ")
        );
        let _ = SteamUpdateGuard::new(steam_dir).unblock_updates();
    }
}

/// Runs the end-to-end native Steam client update/downgrade to the approved
/// Stable build published in `MigoReleases/state/steam_update.json`.
pub async fn run_steam_downgrade<F>(
    steam_path: &str,
    allow_steam_kill: bool,
    on_progress: F,
) -> Result<String, String>
where
    F: Fn(SteamDowngradeProgress) + Send + Sync + 'static,
{
    let _guard = DowngradeGuard::try_acquire()?;
    let progress = Arc::new(on_progress);

    let steam_dir = resolve_steam_path(steam_path).map_err(|e| e.message(steam_path))?;
    let initial_channel = detect_local_steam_channel(&steam_dir);
    let initial_build = detect_local_steam_build(&steam_dir);

    if let Err(err) = require_stable_channel(initial_channel) {
        crate::desk_log_warn!(
            "steam_sync",
            "Refusing pinned Steam client sync (dir='{}', channel={:?}, local_build={:?}): {}",
            steam_dir.display(),
            initial_channel,
            initial_build,
            err
        );
        return Err(err);
    }

    let policy = match resolve_remote_policy(true).await {
        Ok(p) => p,
        Err(err) => {
            crate::desk_log_error!(
                "steam_sync",
                "Failed to resolve remote Steam policy before pinned sync: {}",
                err
            );
            return Err(err);
        }
    };
    let target_build = policy.stable.approved_build;
    if target_build == 0 {
        crate::desk_log_warn!(
            "steam_sync",
            "No approved Stable Steam build is currently published"
        );
        return Err("No approved Stable Steam build is currently published.".to_string());
    }
    let manifest_url = policy
        .stable
        .manifest_url
        .as_deref()
        .map(str::trim)
        .filter(|u| has_valid_manifest_url(Some(u)))
        .ok_or_else(|| {
            "Pinned Steam manifest URL is not available in the remote policy.".to_string()
        })?
        .to_string();

    let direction = SteamSyncDirection::from_builds(initial_build, target_build);
    let log_cat = direction.log_category();
    let noun = direction.noun();

    crate::desk_log_info!(
        log_cat,
        "Starting pinned Steam client {} (dir='{}', channel={:?}, local_build={:?}, target_build={}, allow_steam_kill={}, elevated={})",
        noun,
        steam_dir.display(),
        initial_channel,
        initial_build,
        target_build,
        allow_steam_kill,
        crate::core::elevation::is_elevated()
    );

    crate::desk_log_info!(
        log_cat,
        "Resolved {} target: build {} from {}",
        noun,
        target_build,
        manifest_url
    );

    progress(SteamDowngradeProgress {
        phase: SteamDowngradePhase::FetchingManifest,
        completed_packages: 0,
        total_packages: 0,
        target_build,
    });

    let work_dir = std::env::temp_dir().join(format!("aether-steam-downgrade-{target_build}"));
    fs::create_dir_all(&work_dir).map_err(|e| {
        format!(
            "Failed to create temporary {noun} folder '{}': {e}",
            work_dir.display()
        )
    })?;

    let manifest_client =
        crate::updater::http::update_client_with(MANIFEST_TIMEOUT, MANIFEST_TIMEOUT);
    let manifest_response = manifest_client
        .get(&manifest_url)
        .send()
        .await
        .map_err(|e| format!("Failed to fetch pinned Steam manifest: {e}"))?;
    if !manifest_response.status().is_success() {
        return Err(format!(
            "Failed to fetch pinned Steam manifest: HTTP {}",
            manifest_response.status().as_u16()
        ));
    }
    let manifest_raw = manifest_response
        .text()
        .await
        .map_err(|e| format!("Failed reading pinned Steam manifest body: {e}"))?;

    let parsed = parse_client_manifest(&manifest_raw, target_build)?;
    let manifest_path = work_dir.join(MANIFEST_FILE_NAME);
    fs::write(&manifest_path, manifest_raw.as_bytes())
        .map_err(|e| format!("Failed saving pinned manifest to temp folder: {e}"))?;

    crate::desk_log_info!(
        log_cat,
        "Pinned manifest verified (version={}, packages={})",
        parsed.version,
        parsed.packages.len()
    );

    let total_packages = parsed.packages.len();
    let verified_files = download_and_verify_packages(
        &work_dir,
        parsed.packages,
        target_build,
        Arc::clone(&progress),
        log_cat,
    )
    .await?;

    crate::desk_log_info!(
        log_cat,
        "All {} packages verified via SHA-256. Proceeding to close Steam.",
        verified_files.len()
    );

    progress(SteamDowngradeProgress {
        phase: SteamDowngradePhase::ClosingSteam,
        completed_packages: total_packages,
        total_packages,
        target_build,
    });

    let close_dir = steam_dir.clone();
    let close_reason = format!("a Steam client {noun}");
    tokio::task::spawn_blocking(move || {
        crate::core::steam_process::ensure_steam_closed_with_message(
            &close_dir,
            allow_steam_kill,
            STEAM_RUNNING_REFUSE_ERROR,
            &close_reason,
        )
    })
    .await
    .map_err(|e| format!("Steam shutdown task failed: {e}"))??;
    crate::core::steam_monitor::mark(false);

    let pre_cleanup = cleanup_stale_steam_old_backups(&steam_dir);
    log_old_backup_cleanup("Pre-sync cleanup", &pre_cleanup, log_cat);

    let stamp = utc_backup_stamp();
    let backup = backup_steam_config(&steam_dir, &work_dir, &stamp)?;
    crate::desk_log_info!(
        log_cat,
        "Backed up Steam config to '{}' (had_steam_cfg={}, had_beta_marker={})",
        backup.dir.display(),
        backup.had_steam_cfg,
        backup.had_beta_marker
    );

    // Remove `steam.cfg` BEFORE running `-forcesteamupdate`, because
    // `BootStrapperInhibitAll=Enable` can prevent the bootstrapper from
    // applying the pinned build.
    let cfg_path = steam_dir.join("steam.cfg");
    if cfg_path.is_file() {
        fs::remove_file(&cfg_path)
            .map_err(|e| format!("Failed to remove steam.cfg before {noun}: {e}"))?;
        crate::desk_log_info!(
            log_cat,
            "Temporarily removed steam.cfg so bootstrapper can apply build {}",
            target_build
        );
    }

    let server = LocalPackageServer::start(manifest_path, verified_files, log_cat).await?;
    let port = server.port();

    progress(SteamDowngradeProgress {
        phase: SteamDowngradePhase::Applying,
        completed_packages: total_packages,
        total_packages,
        target_build,
    });

    let bootstrap_log_offset = snapshot_bootstrap_log_offset(&steam_dir);
    crate::desk_log_info!(
        log_cat,
        "Captured bootstrap_log.txt baseline offset={} bytes before launching bootstrapper",
        bootstrap_log_offset
    );

    let run_dir = steam_dir.clone();
    let bootstrapper_result =
        tokio::task::spawn_blocking(move || run_bootstrapper_blocking(&run_dir, port, direction))
            .await
            .map_err(|e| format!("Steam bootstrapper task failed: {e}"))
            .and_then(|inner| inner);

    server.shutdown();

    if let Err(err) = bootstrapper_result {
        crate::desk_log_error!(log_cat, "Bootstrapper failed: {}", err);
        restore_cfg_if_intact(&steam_dir, &backup, "Bootstrapper error", log_cat);
        return Err(err);
    }

    progress(SteamDowngradeProgress {
        phase: SteamDowngradePhase::Verifying,
        completed_packages: total_packages,
        total_packages,
        target_build,
    });

    // Wait for any relaunched bootstrapper/helper process to exit cleanly
    // before reading logs, checking files, or modifying `steam.cfg`.
    let settle_dir = steam_dir.clone();
    let settle_result = tokio::task::spawn_blocking(move || {
        crate::core::steam_process::settle_steam_after_bootstrapper(&settle_dir)
    })
    .await
    .map_err(|e| format!("Steam settle task failed: {e}"))
    .and_then(|inner| inner);
    if let Err(err) = settle_result {
        crate::desk_log_error!(log_cat, "Post-bootstrapper settle failed: {}", err);
        restore_cfg_if_intact(
            &steam_dir,
            &backup,
            "Post-bootstrapper settle error",
            log_cat,
        );
        return Err(err);
    }

    let bootstrap_delta = read_bootstrap_log_delta(
        &steam_dir,
        bootstrap_log_offset,
        BOOTSTRAP_LOG_MAX_DELTA_BYTES,
    );
    let bootstrap_report = analyze_bootstrap_log_delta(&bootstrap_delta);
    crate::desk_log_info!(
        log_cat,
        "bootstrap_log delta summary: bytes={}, non_atomic_fallback={}, update_complete={}, commit_failed={}, commit_failed_detail={:?}, verify_mismatch={:?}, cleanup_warnings={}",
        bootstrap_delta.len(),
        bootstrap_report.non_atomic_fallback,
        bootstrap_report.update_complete,
        bootstrap_report.commit_failed,
        bootstrap_report.commit_failed_detail,
        bootstrap_report.verify_mismatch,
        bootstrap_report.cleanup_warnings.len()
    );
    for warning in &bootstrap_report.cleanup_warnings {
        crate::desk_log_warn!(log_cat, "bootstrap_log cleanup warning: {}", warning);
    }

    let post_cleanup = cleanup_stale_steam_old_backups(&steam_dir);
    log_old_backup_cleanup("Post-sync cleanup", &post_cleanup, log_cat);

    let integrity = verify_installed_steam_files(&steam_dir);
    crate::desk_log_info!(
        log_cat,
        "Post-sync core file check: checked={}, ok={}, missing_or_empty={:?}",
        REQUIRED_STEAM_CORE_FILES.len(),
        integrity.is_ok(),
        integrity.missing_or_empty
    );

    let resulting_build = detect_local_steam_build(&steam_dir);
    crate::desk_log_info!(
        log_cat,
        "Post-{noun} build check: expected={}, detected={:?}",
        target_build,
        resulting_build
    );

    match decide_post_sync_action(
        direction,
        target_build,
        resulting_build,
        &integrity,
        &bootstrap_report,
    ) {
        PostSyncDecision::CommitAndFreeze => {
            crate::desk_log_info!(
                log_cat,
                "Post-sync decision: CommitAndFreeze (build={}, core_files=ok)",
                target_build
            );
        }
        PostSyncDecision::AbortRestoreSteamCfg { reason } => {
            crate::desk_log_error!(
                log_cat,
                "Post-sync decision: AbortRestoreSteamCfg ({})",
                reason
            );
            if let Err(err) = restore_steam_cfg_if_present(&steam_dir, &backup) {
                crate::desk_log_warn!(log_cat, "Failed to restore previous steam.cfg: {}", err);
            } else if backup.had_steam_cfg {
                crate::desk_log_info!(log_cat, "Restored previous steam.cfg");
            }
            return Err(reason);
        }
        PostSyncDecision::AbortLeaveUnlocked { reason } => {
            crate::desk_log_error!(
                log_cat,
                "Post-sync decision: AbortLeaveUnlocked ({})",
                reason
            );
            match SteamUpdateGuard::new(&steam_dir).unblock_updates() {
                Ok(()) => crate::desk_log_warn!(
                    log_cat,
                    "Intentionally left steam.cfg unlocked (not restored) so Steam can self-repair on next launch"
                ),
                Err(err) => crate::desk_log_warn!(
                    log_cat,
                    "Could not remove steam.cfg while leaving Steam unlocked: {}",
                    err
                ),
            }
            return Err(reason);
        }
    }

    SteamUpdateGuard::new(&steam_dir).block_updates()?;
    crate::desk_log_info!(
        log_cat,
        "Froze Steam updates via steam.cfg (BootStrapperInhibitAll=Enable + BootStrapperForceSelfUpdate=Disable)"
    );

    if let Err(err) = fs::remove_dir_all(&work_dir) {
        crate::desk_log_warn!(
            log_cat,
            "Could not clean up temporary {noun} cache '{}': {}",
            work_dir.display(),
            err
        );
    }

    progress(SteamDowngradeProgress {
        phase: SteamDowngradePhase::Restarting,
        completed_packages: total_packages,
        total_packages,
        target_build,
    });

    let action = direction.past_tense();
    let spawn_dir = steam_dir.clone();
    let spawned =
        tokio::task::spawn_blocking(move || crate::core::steam_process::spawn_steam(&spawn_dir))
            .await
            .map_err(|e| format!("Steam restart task failed: {e}"))??;
    crate::core::steam_monitor::mark(true);
    crate::desk_log_info!(
        log_cat,
        "Steam {} to build {}; relaunched '{}'",
        action,
        target_build,
        spawned.display()
    );

    Ok(format!("Steam {action} to build {target_build}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    const SAMPLE_SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SAMPLE_SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn sample_manifest() -> String {
        format!(
            "\"win64\"\n{{\n\t\"version\"\t\t\"1794536281\"\n\t\"bins_win64\"\n\t{{\n\t\t\"file\"\t\t\"bins_win64.zip\"\n\t\t\"sha2\"\t\t\"0000000000000000000000000000000000000000000000000000000000000000\"\n\t\t\"zipvz\"\t\t\"bins_win64.zip.vz.abc\"\n\t\t\"sha2vz\"\t\t\"{SAMPLE_SHA_A}\"\n\t}}\n\t\"raw_pkg\"\n\t{{\n\t\t\"file\"\t\t\"raw_pkg.zip\"\n\t\t\"sha2\"\t\t\"{SAMPLE_SHA_B}\"\n\t}}\n}}\n"
        )
    }

    #[test]
    fn parse_client_manifest_extracts_zipvz_and_file_entries() {
        let parsed = parse_client_manifest(&sample_manifest(), 1794536281).expect("parse manifest");
        assert_eq!(parsed.version, 1794536281);
        assert_eq!(parsed.packages.len(), 2);
        assert_eq!(parsed.packages[0].name, "bins_win64.zip.vz.abc");
        assert_eq!(parsed.packages[0].sha256, SAMPLE_SHA_A);
        assert_eq!(parsed.packages[1].name, "raw_pkg.zip");
        assert_eq!(parsed.packages[1].sha256, SAMPLE_SHA_B);
    }

    #[test]
    fn parse_client_manifest_rejects_version_mismatch_and_unsafe_paths() {
        let err = parse_client_manifest(&sample_manifest(), 1799999999).expect_err("wrong version");
        assert!(err.contains("1799999999"));

        let traversal = format!(
            "\"win64\"\n{{\n\t\"version\"\t\t\"1794536281\"\n\t\"evil\"\n\t{{\n\t\t\"file\"\t\t\"../evil.zip\"\n\t\t\"sha2\"\t\t\"{SAMPLE_SHA_A}\"\n\t}}\n}}\n"
        );
        assert!(parse_client_manifest(&traversal, 1794536281).is_err());
    }

    #[test]
    fn sha256_file_hex_computes_expected_digest() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("hello.bin");
        fs::write(&file, b"hello").expect("write file");
        let hash = sha256_file_hex(&file).expect("hash");
        assert_eq!(
            hash,
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
    }

    #[test]
    fn backup_and_restore_preserves_steam_cfg_and_beta_marker() {
        let dir = tempfile::tempdir().expect("tempdir");
        let work = tempfile::tempdir().expect("work tempdir");
        let pkg = dir.path().join("package");
        fs::create_dir_all(&pkg).expect("package");
        fs::write(
            dir.path().join("steam.cfg"),
            "BootStrapperInhibitAll=Enable\n",
        )
        .expect("cfg");
        fs::write(pkg.join("beta"), "publicbeta\n").expect("beta");

        let backup =
            backup_steam_config(dir.path(), work.path(), "20261217-120000").expect("backup");
        assert!(backup.had_steam_cfg);
        assert!(backup.had_beta_marker);
        assert!(backup.dir.starts_with(work.path()));
        assert!(!dir.path().join("downgrade-backup-20261217-120000").exists());
        assert!(backup.dir.join("steam.cfg").is_file());
        assert!(backup.dir.join("beta").is_file());

        fs::remove_file(dir.path().join("steam.cfg")).expect("remove cfg");
        restore_steam_cfg_if_present(dir.path(), &backup).expect("restore");
        assert_eq!(
            fs::read_to_string(dir.path().join("steam.cfg")).expect("read restored"),
            "BootStrapperInhibitAll=Enable\n"
        );
    }

    #[test]
    fn downgrade_guard_prevents_concurrent_runs_and_releases_on_drop() {
        let _serial = crate::core::op_gate::TEST_GLOBAL_OP_SERIAL
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let first = DowngradeGuard::try_acquire().expect("first acquire");
        assert!(DowngradeGuard::try_acquire().is_err());
        drop(first);
        let second = DowngradeGuard::try_acquire().expect("reacquire after drop");
        drop(second);
    }

    #[test]
    fn is_in_progress_reflects_guard_lifecycle() {
        let _serial = crate::core::op_gate::TEST_GLOBAL_OP_SERIAL
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        assert!(!is_in_progress());
        let guard = DowngradeGuard::try_acquire().expect("acquire guard");
        assert!(is_in_progress());
        drop(guard);
        assert!(!is_in_progress());
    }

    #[test]
    fn steam_sync_direction_classifies_update_downgrade_and_sync() {
        let update = SteamSyncDirection::from_builds(Some(1700000000), 1794536281);
        assert_eq!(update, SteamSyncDirection::Update);
        assert_eq!(update.log_category(), "steam_update");
        assert_eq!(update.noun(), "update");
        assert_eq!(update.past_tense(), "updated");

        let downgrade = SteamSyncDirection::from_builds(Some(1800000000), 1794536281);
        assert_eq!(downgrade, SteamSyncDirection::Downgrade);
        assert_eq!(downgrade.log_category(), "steam_downgrade");
        assert_eq!(downgrade.noun(), "downgrade");
        assert_eq!(downgrade.past_tense(), "downgraded");

        let same = SteamSyncDirection::from_builds(Some(1794536281), 1794536281);
        assert_eq!(same, SteamSyncDirection::Sync);
        assert_eq!(same.log_category(), "steam_sync");
        assert_eq!(same.noun(), "sync");
        assert_eq!(same.past_tense(), "synced");

        let unknown = SteamSyncDirection::from_builds(None, 1794536281);
        assert_eq!(unknown, SteamSyncDirection::Sync);
        assert_eq!(unknown.log_category(), "steam_sync");
        assert_eq!(unknown.past_tense(), "synced");
    }

    #[test]
    fn decide_post_sync_action_uses_direction_wording_on_build_mismatch() {
        let integrity = SteamInstallIntegrity {
            missing_or_empty: Vec::new(),
        };
        let report = BootstrapLogReport::default();

        match decide_post_sync_action(
            SteamSyncDirection::Update,
            1797451042,
            Some(1782866176),
            &integrity,
            &report,
        ) {
            PostSyncDecision::AbortRestoreSteamCfg { reason } => {
                assert!(reason.contains("Steam update did not land on build 1797451042"));
            }
            other => panic!("expected AbortRestoreSteamCfg, got {other:?}"),
        }

        match decide_post_sync_action(
            SteamSyncDirection::Downgrade,
            1794536281,
            Some(1797451042),
            &integrity,
            &report,
        ) {
            PostSyncDecision::AbortRestoreSteamCfg { reason } => {
                assert!(reason.contains("Steam downgrade did not land on build 1794536281"));
            }
            other => panic!("expected AbortRestoreSteamCfg, got {other:?}"),
        }
    }

    #[test]
    fn require_stable_channel_rejects_beta_and_unknown() {
        assert!(require_stable_channel(SteamChannel::Stable).is_ok());
        assert!(require_stable_channel(SteamChannel::Beta).is_err());
        assert!(require_stable_channel(SteamChannel::Unknown).is_err());
    }

    #[test]
    fn verify_installed_steam_files_passes_when_all_core_files_are_non_empty() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("bin")).expect("bin dir");
        for rel in REQUIRED_STEAM_CORE_FILES {
            let mut path = dir.path().to_path_buf();
            for part in rel.split('/') {
                path.push(part);
            }
            fs::write(&path, b"ok").expect("write core file");
        }

        let report = verify_installed_steam_files(dir.path());
        assert!(report.is_ok());
        assert!(report.missing_or_empty.is_empty());
    }

    #[test]
    fn verify_installed_steam_files_reports_missing_and_empty_core_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("bin")).expect("bin dir");
        fs::write(dir.path().join("steam.exe"), b"mz").expect("steam.exe");
        // steamui.dll and bin/x86launcher.exe are missing; steamclient64.dll is empty.
        fs::write(dir.path().join("steamclient64.dll"), b"").expect("empty steamclient64.dll");

        let report = verify_installed_steam_files(dir.path());
        assert!(!report.is_ok());
        assert_eq!(
            report.missing_or_empty,
            vec!["steamui.dll", "steamclient64.dll", "bin/x86launcher.exe"]
        );
    }

    #[test]
    fn analyze_bootstrap_log_delta_detects_clean_update() {
        let delta = "\
[2026-12-18 09:50:22] Installing update...\n\
[2026-12-18 09:50:23] Extracting package...\n\
[2026-12-18 09:50:29] Cleaning up...\n\
[2026-12-18 09:50:29] Update complete, launching Steam...\n\
[2026-12-18 09:50:29] Shutdown\n";

        let report = analyze_bootstrap_log_delta(delta);
        assert!(!report.non_atomic_fallback);
        assert!(!report.commit_failed);
        assert!(report.commit_failed_detail.is_none());
        assert!(report.verify_mismatch.is_none());
        assert!(report.cleanup_warnings.is_empty());
        assert!(report.update_complete);
    }

    #[test]
    fn analyze_bootstrap_log_delta_detects_non_atomic_fallback_and_cleanup_warnings() {
        let delta = "\
[2026-12-18 09:50:28] Bad NTFS transaction canary detected, using non-atomic replacement\n\
[2026-12-18 09:50:28] Installing update...\n\
[2026-12-18 09:50:28] Could not remove backup file (5): ./crashhandler64.dll.old\n\
[2026-12-18 09:50:29] Could not remove backup file (5): ./steam.exe.old\n\
[2026-12-18 09:50:29] Failed to clean up after update, continuing...\n\
[2026-12-18 09:50:29] Update complete, launching Steam...\n";

        let report = analyze_bootstrap_log_delta(delta);
        assert!(report.non_atomic_fallback);
        assert!(!report.commit_failed);
        assert!(report.update_complete);
        assert_eq!(report.cleanup_warnings.len(), 3);
        assert!(report.cleanup_warnings[0].contains("crashhandler64.dll.old"));
        assert!(report.cleanup_warnings[1].contains("steam.exe.old"));
        assert!(report.cleanup_warnings[2].contains("Failed to clean up after update"));
    }

    #[test]
    fn analyze_bootstrap_log_delta_detects_commit_failure_and_verify_mismatch() {
        let delta = "\
[2026-12-18 09:52:15] BVerifyInstalledFiles: bin\\x86launcher.exe is -1 bytes, expected 402584\n\
[2026-12-18 09:52:20] Bad NTFS transaction canary detected, using non-atomic replacement\n\
[2026-12-18 09:52:23] BCommitUpdatedFiles: failed to process ./graphics\n\
[2026-12-18 09:52:23] Failed to apply update, reverting...\n\
[2026-12-18 09:52:23] Shutdown\n";

        let report = analyze_bootstrap_log_delta(delta);
        assert!(report.non_atomic_fallback);
        assert!(report.commit_failed);
        assert!(!report.update_complete);
        assert!(report
            .commit_failed_detail
            .as_deref()
            .is_some_and(|s| s.contains("BCommitUpdatedFiles: failed to process ./graphics")));
        assert!(report
            .verify_mismatch
            .as_deref()
            .is_some_and(|s| s.contains("bin\\x86launcher.exe")));
    }

    #[test]
    fn read_bootstrap_log_delta_slices_from_offset_and_handles_truncation_and_cap() {
        let dir = tempfile::tempdir().expect("tempdir");
        let logs = dir.path().join("logs");
        fs::create_dir_all(&logs).expect("logs dir");
        let log_path = logs.join("bootstrap_log.txt");

        assert_eq!(snapshot_bootstrap_log_offset(dir.path()), 0);
        assert_eq!(read_bootstrap_log_delta(dir.path(), 0, 64), "");

        fs::write(&log_path, "OLD-LINE\n").expect("write old");
        let offset = snapshot_bootstrap_log_offset(dir.path());
        assert_eq!(offset, 9);

        fs::write(&log_path, "OLD-LINE\nNEW-ENTRY\n").expect("append new");
        assert_eq!(
            read_bootstrap_log_delta(dir.path(), offset, 64),
            "NEW-ENTRY\n"
        );

        // Log rotation/truncation: file smaller than previous offset reads tail.
        fs::write(&log_path, "ROTATED\n").expect("rotate");
        assert_eq!(
            read_bootstrap_log_delta(dir.path(), offset, 64),
            "ROTATED\n"
        );

        // Cap: when delta exceeds max_bytes, keep the trailing max_bytes.
        fs::write(&log_path, "0123456789ABCDEF").expect("write long");
        assert_eq!(read_bootstrap_log_delta(dir.path(), 0, 6), "ABCDEF");
    }

    #[test]
    fn cleanup_stale_steam_old_backups_removes_paired_files_and_dirs_only() {
        let dir = tempfile::tempdir().expect("tempdir");

        // Paired file: both exist as files -> .old removed, base kept.
        fs::write(dir.path().join("steam.exe"), b"live").expect("steam.exe");
        fs::write(dir.path().join("steam.exe.old"), b"old").expect("steam.exe.old");

        // Paired directory: both exist as directories -> .old removed, base kept.
        fs::create_dir_all(dir.path().join("graphics")).expect("graphics");
        fs::create_dir_all(dir.path().join("graphics.old")).expect("graphics.old");
        fs::write(dir.path().join("graphics.old").join("stale.tga"), b"x").expect("stale.tga");

        // Orphan .old without base sibling -> preserved.
        fs::write(dir.path().join("orphan.old"), b"keep").expect("orphan.old");

        // Type mismatch: file .old next to directory base -> preserved.
        fs::create_dir_all(dir.path().join("mismatch")).expect("mismatch dir");
        fs::write(dir.path().join("mismatch.old"), b"keep").expect("mismatch.old");

        // Nested .old inside subdirectory (e.g. steamapps) -> untouched.
        fs::create_dir_all(dir.path().join("steamapps")).expect("steamapps");
        fs::write(dir.path().join("steamapps").join("nested"), b"live").expect("nested");
        fs::write(dir.path().join("steamapps").join("nested.old"), b"keep").expect("nested.old");

        let report = cleanup_stale_steam_old_backups(dir.path());
        assert!(report.failed.is_empty());

        let mut removed = report.removed;
        removed.sort();
        assert_eq!(removed, vec!["graphics.old", "steam.exe.old"]);

        assert!(dir.path().join("steam.exe").is_file());
        assert!(!dir.path().join("steam.exe.old").exists());
        assert!(dir.path().join("graphics").is_dir());
        assert!(!dir.path().join("graphics.old").exists());
        assert!(dir.path().join("orphan.old").is_file());
        assert!(dir.path().join("mismatch.old").is_file());
        assert!(dir.path().join("steamapps").join("nested.old").is_file());
    }

    #[test]
    fn decide_post_sync_action_commits_when_build_integrity_and_log_are_clean() {
        let integrity = SteamInstallIntegrity {
            missing_or_empty: Vec::new(),
        };
        let report = BootstrapLogReport {
            update_complete: true,
            ..BootstrapLogReport::default()
        };

        assert_eq!(
            decide_post_sync_action(
                SteamSyncDirection::Downgrade,
                1797451042,
                Some(1797451042),
                &integrity,
                &report
            ),
            PostSyncDecision::CommitAndFreeze
        );
    }

    #[test]
    fn decide_post_sync_action_leaves_unlocked_when_core_files_missing_even_if_build_matches() {
        let integrity = SteamInstallIntegrity {
            missing_or_empty: vec!["steamui.dll".to_string(), "bin/x86launcher.exe".to_string()],
        };
        let report = BootstrapLogReport {
            non_atomic_fallback: true,
            commit_failed: true,
            commit_failed_detail: Some(
                "BCommitUpdatedFiles: failed to process ./graphics".to_string(),
            ),
            ..BootstrapLogReport::default()
        };

        match decide_post_sync_action(
            SteamSyncDirection::Downgrade,
            1797451042,
            Some(1797451042),
            &integrity,
            &report,
        ) {
            PostSyncDecision::AbortLeaveUnlocked { reason } => {
                assert!(reason.contains("steamui.dll"));
                assert!(reason.contains("bin/x86launcher.exe"));
                assert!(reason.contains("BCommitUpdatedFiles: failed to process ./graphics"));
                assert!(reason.contains("steam.cfg"));
            }
            other => panic!("expected AbortLeaveUnlocked, got {other:?}"),
        }
    }

    #[test]
    fn decide_post_sync_action_restores_cfg_when_bootstrapper_reverted_even_if_build_matches() {
        let integrity = SteamInstallIntegrity {
            missing_or_empty: Vec::new(),
        };
        let report = BootstrapLogReport {
            non_atomic_fallback: true,
            commit_failed: true,
            commit_failed_detail: Some(
                "BCommitUpdatedFiles: failed to process ./graphics".to_string(),
            ),
            ..BootstrapLogReport::default()
        };

        match decide_post_sync_action(
            SteamSyncDirection::Downgrade,
            1797451042,
            Some(1797451042),
            &integrity,
            &report,
        ) {
            PostSyncDecision::AbortRestoreSteamCfg { reason } => {
                assert!(reason.contains("BCommitUpdatedFiles: failed to process ./graphics"));
            }
            other => panic!("expected AbortRestoreSteamCfg, got {other:?}"),
        }
    }

    #[test]
    fn decide_post_sync_action_restores_cfg_on_build_mismatch_when_files_intact() {
        let integrity = SteamInstallIntegrity {
            missing_or_empty: Vec::new(),
        };
        let report = BootstrapLogReport {
            non_atomic_fallback: true,
            ..BootstrapLogReport::default()
        };

        match decide_post_sync_action(
            SteamSyncDirection::Downgrade,
            1797451042,
            Some(1782866176),
            &integrity,
            &report,
        ) {
            PostSyncDecision::AbortRestoreSteamCfg { reason } => {
                assert!(reason.contains("1797451042"));
                assert!(reason.contains("non-atomic"));
            }
            other => panic!("expected AbortRestoreSteamCfg, got {other:?}"),
        }
    }

    #[test]
    fn decide_post_sync_action_leaves_unlocked_on_build_mismatch_when_files_broken() {
        let integrity = SteamInstallIntegrity {
            missing_or_empty: vec!["bin/x86launcher.exe".to_string()],
        };
        let report = BootstrapLogReport::default();

        match decide_post_sync_action(
            SteamSyncDirection::Downgrade,
            1797451042,
            Some(1782866176),
            &integrity,
            &report,
        ) {
            PostSyncDecision::AbortLeaveUnlocked { reason } => {
                assert!(reason.contains("bin/x86launcher.exe"));
            }
            other => panic!("expected AbortLeaveUnlocked, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn local_package_server_serves_manifest_packages_and_rejects_unknown() {
        let dir = tempfile::tempdir().expect("tempdir");
        let manifest_path = dir.path().join("steam_client_win64");
        let pkg_path = dir.path().join("bins_win64.zip.vz.abc");
        fs::write(&manifest_path, b"manifest-body").expect("write manifest");
        fs::write(&pkg_path, b"package-bytes").expect("write pkg");

        let mut allowed = HashMap::new();
        allowed.insert("bins_win64.zip.vz.abc".to_string(), pkg_path);

        let server = LocalPackageServer::start(manifest_path, allowed, "steam_sync")
            .await
            .expect("start server");
        let addr = format!("127.0.0.1:{}", server.port());

        async fn http_req(addr: &str, req: &str) -> String {
            let mut stream = TcpStream::connect(addr).await.expect("connect");
            stream.write_all(req.as_bytes()).await.expect("write");
            let mut buf = Vec::new();
            stream.read_to_end(&mut buf).await.expect("read");
            String::from_utf8_lossy(&buf).to_string()
        }

        let res_manifest = http_req(
            &addr,
            "GET /steam_client_win64?t=123 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        )
        .await;
        assert!(res_manifest.starts_with("HTTP/1.1 200 OK"));
        assert!(res_manifest.ends_with("manifest-body"));

        let res_pkg = http_req(
            &addr,
            "GET /bins_win64.zip.vz.abc HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        )
        .await;
        assert!(res_pkg.starts_with("HTTP/1.1 200 OK"));
        assert!(res_pkg.ends_with("package-bytes"));

        let res_head = http_req(
            &addr,
            "HEAD /bins_win64.zip.vz.abc HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        )
        .await;
        assert!(res_head.starts_with("HTTP/1.1 200 OK"));
        assert!(res_head.contains("Content-Length: 13"));
        assert!(!res_head.ends_with("package-bytes"));

        let res_missing = http_req(
            &addr,
            "GET /../secret.txt HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        )
        .await;
        assert!(res_missing.starts_with("HTTP/1.1 404 Not Found"));

        server.shutdown();
    }
}
