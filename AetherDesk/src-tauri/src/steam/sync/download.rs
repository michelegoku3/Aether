//! Concurrent Valve CDN package downloader with SHA-256 verification.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use super::manifest::{hex_encode, sha256_file_hex, ManifestPackage};
use super::{SteamDowngradePhase, SteamDowngradeProgress};

const VALVE_CDN_BASE: &str = "https://media.steampowered.com/client/";
const MAX_CONCURRENT_DOWNLOADS: usize = 4;
const PACKAGE_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const PACKAGE_READ_TIMEOUT: Duration = Duration::from_secs(180);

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

pub(super) async fn download_and_verify_packages<F>(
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
    while let Some(joined) = set.join_next().await {
        let (name, path) = joined.map_err(|e| format!("Package download task panicked: {e}"))??;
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
