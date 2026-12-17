use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::steam::update_guard::SteamUpdateGuard;
use crate::updater::github::GithubReleaseManager;

/// Supported schema version for `MigoReleases/state/steam_update.json`.
pub const SUPPORTED_SCHEMA_VERSION: u32 = 1;

/// Matches `AetherDLL/AetherCore/core/SteamVersion.cpp`: a branch name is a
/// handful of bytes ("publicbeta"); larger files are not valid channel markers.
const MAX_BETA_BRANCH_BYTES: u64 = 64;

const REMOTE_POLICY_URL: &str =
    "https://raw.githubusercontent.com/michelegoku3/MigoReleases/pattern/state/steam_update.json";

const REMOTE_CACHE_TTL: Duration = Duration::from_secs(15 * 60);
const REMOTE_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// Steam client release channel detected from `<Steam>\package\beta`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SteamChannel {
    Stable,
    Beta,
    Unknown,
}

/// Fail-closed advisory state comparing the local Steam client against the
/// remote manual approval gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SteamUpdateState {
    Unknown,
    UpdateSafe,
    UpdatePendingReview,
    UnblockedWaitingForUpdate,
    UpToDate,
    LocalAhead,
}

/// Per-channel state and manual approval entry in `state/steam_update.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteChannelPolicy {
    #[serde(default)]
    pub latest_build: Option<u64>,
    pub approved_build: u64,
    pub min_dll: Option<String>,
    #[serde(default)]
    pub manifest_url: Option<String>,
}

/// Manual approval policy published in `MigoReleases` (`pattern` branch).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteSteamUpdatePolicy {
    pub schema_version: u32,
    pub stable: RemoteChannelPolicy,
    pub beta: RemoteChannelPolicy,
}

impl RemoteSteamUpdatePolicy {
    pub fn policy_for(&self, channel: SteamChannel) -> Option<&RemoteChannelPolicy> {
        match channel {
            SteamChannel::Stable => Some(&self.stable),
            SteamChannel::Beta => Some(&self.beta),
            SteamChannel::Unknown => None,
        }
    }
}

/// IPC payload returned to the frontend by `check_steam_client_update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SteamUpdateAdvisory {
    pub state: SteamUpdateState,
    pub channel: SteamChannel,
    pub local_build: Option<u64>,
    pub latest_build: Option<u64>,
    pub approved_build: Option<u64>,
    pub is_blocked: bool,
    pub min_dll: Option<String>,
    pub dll_update_recommended: bool,
    pub update_available: bool,
    pub downgrade_available: bool,
    pub downgrade_target_build: Option<u64>,
}

impl SteamUpdateAdvisory {
    pub fn unknown() -> Self {
        Self {
            state: SteamUpdateState::Unknown,
            channel: SteamChannel::Unknown,
            local_build: None,
            latest_build: None,
            approved_build: None,
            is_blocked: false,
            min_dll: None,
            dll_update_recommended: false,
            update_available: false,
            downgrade_available: false,
            downgrade_target_build: None,
        }
    }
}

/// Pure inputs to [`evaluate_advisory`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdvisoryInput {
    pub channel: SteamChannel,
    pub local_build: Option<u64>,
    pub latest_build: Option<u64>,
    pub approved_build: Option<u64>,
    pub min_dll: Option<String>,
    pub installed_dll_version: Option<String>,
    pub is_blocked: bool,
    pub stable_approved_build: Option<u64>,
    pub stable_manifest_url: Option<String>,
}

/// Detects the local Steam client channel from `<Steam>\package\beta` without
/// launching `steam.exe`, mirroring `AetherDLL/AetherCore/core/SteamVersion.cpp`.
pub fn detect_local_steam_channel(steam_dir: &Path) -> SteamChannel {
    let marker = steam_dir.join("package").join("beta");
    let meta = match fs::metadata(&marker) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return SteamChannel::Stable,
        Err(_) => return SteamChannel::Unknown,
    };

    if meta.len() == 0 {
        return SteamChannel::Stable;
    }
    if meta.len() > MAX_BETA_BRANCH_BYTES {
        return SteamChannel::Unknown;
    }

    let Ok(bytes) = fs::read(&marker) else {
        return SteamChannel::Unknown;
    };
    let Ok(raw) = std::str::from_utf8(&bytes) else {
        return SteamChannel::Unknown;
    };

    let trimmed = raw.trim();
    let branch = trimmed.strip_prefix('\u{FEFF}').unwrap_or(trimmed).trim();
    if branch.is_empty() {
        return SteamChannel::Stable;
    }
    if branch.eq_ignore_ascii_case("publicbeta") {
        return SteamChannel::Beta;
    }

    SteamChannel::Unknown
}

/// Detects the local Steam client build ID from on-disk manifests, falling back
/// to `aethercore/status.json` when the package manifests are unavailable.
///
/// On 64-bit Steam installations (`steam_client_win64.installed` present), a
/// missing `steam_client_win64.manifest` (for example after a blocked channel
/// switch) must never fall back to a stale legacy `steam_client_win32.manifest`.
pub fn detect_local_steam_build(steam_dir: &Path) -> Option<u64> {
    let channel = detect_local_steam_channel(steam_dir);
    detect_local_steam_build_for_channel(steam_dir, channel)
}

fn detect_local_steam_build_for_channel(steam_dir: &Path, channel: SteamChannel) -> Option<u64> {
    let package_dir = steam_dir.join("package");
    let manifest_build = match channel {
        SteamChannel::Beta => {
            parse_kv1_manifest_version(&package_dir.join("steam_client_publicbeta_win64.manifest"))
                .or_else(|| {
                    parse_kv1_manifest_version(&package_dir.join("steam_client_win64.manifest"))
                })
        }
        SteamChannel::Stable | SteamChannel::Unknown => {
            parse_kv1_manifest_version(&package_dir.join("steam_client_win64.manifest"))
        }
    };

    manifest_build
        .or_else(|| {
            if package_dir.join("steam_client_win64.installed").is_file() {
                None
            } else {
                parse_kv1_manifest_version(&package_dir.join("steam_client_win32.manifest"))
            }
        })
        .or_else(|| parse_status_json_build(&steam_dir.join("aethercore").join("status.json")))
}

fn parse_kv1_manifest_version(path: &Path) -> Option<u64> {
    let content = fs::read_to_string(path).ok()?;
    let mut depth: usize = 0;

    for line in content.lines() {
        if depth <= 1 {
            if let Some((key, value)) = parse_kv1_quoted_pair(line) {
                if key.eq_ignore_ascii_case("version") {
                    if let Ok(build) = value.trim().parse::<u64>() {
                        if build > 0 {
                            return Some(build);
                        }
                    }
                }
            }
        }

        let mut in_quotes = false;
        let mut escaped = false;
        for ch in line.chars() {
            if escaped {
                escaped = false;
                continue;
            }
            match ch {
                '\\' if in_quotes => escaped = true,
                '"' => in_quotes = !in_quotes,
                '{' if !in_quotes => depth = depth.saturating_add(1),
                '}' if !in_quotes => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
    }

    None
}

fn parse_kv1_quoted_pair(line: &str) -> Option<(&str, &str)> {
    let bytes = line.as_bytes();
    let mut spans: [(usize, usize); 2] = [(0, 0); 2];
    let mut count = 0;
    let mut i = 0;

    while i < bytes.len() && count < 2 {
        if bytes[i] == b'"' {
            let start = i + 1;
            i = start;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    spans[count] = (start, i);
                    count += 1;
                    i += 1;
                    break;
                }
                i += 1;
            }
        } else {
            i += 1;
        }
    }

    if count == 2 {
        Some((&line[spans[0].0..spans[0].1], &line[spans[1].0..spans[1].1]))
    } else {
        None
    }
}

fn parse_status_json_build(path: &Path) -> Option<u64> {
    let content = fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&content).ok()?;
    let field = value.get("build_id")?;

    if let Some(build) = field.as_u64() {
        return (build > 0).then_some(build);
    }
    if let Some(raw) = field.as_str() {
        let build = raw.trim().parse::<u64>().ok()?;
        return (build > 0).then_some(build);
    }
    None
}

/// Parses `MigoReleases/state/steam_update.json` and rejects unsupported schema
/// versions so unknown future formats fail closed.
pub fn parse_remote_policy(raw: &str) -> Result<RemoteSteamUpdatePolicy, String> {
    let policy: RemoteSteamUpdatePolicy = serde_json::from_str(raw)
        .map_err(|err| format!("Invalid steam_update.json payload: {}", err))?;
    if policy.schema_version != SUPPORTED_SCHEMA_VERSION {
        return Err(format!(
            "Unsupported steam_update.json schema_version: {}",
            policy.schema_version
        ));
    }
    Ok(policy)
}

/// Returns true when a manifest URL from the remote policy is a non-empty HTTPS
/// URL suitable for fetching a pinned Steam client manifest.
pub(crate) fn has_valid_manifest_url(url: Option<&str>) -> bool {
    let Some(trimmed) = url.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    trimmed.starts_with("https://")
}

/// Pure fail-closed state machine evaluating whether updating Steam is safe.
pub fn evaluate_advisory(input: &AdvisoryInput) -> SteamUpdateAdvisory {
    let dll_update_recommended = match (
        input
            .min_dll
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        input.installed_dll_version.as_deref(),
    ) {
        (Some(min_dll), Some(installed)) => {
            GithubReleaseManager::latest_is_newer_than(installed, min_dll)
        }
        _ => false,
    };

    let state = match (
        input.channel,
        input.local_build.filter(|&b| b > 0),
        input.latest_build.filter(|&b| b > 0),
        input.approved_build,
    ) {
        (SteamChannel::Unknown, _, _, _) | (_, None, _, _) | (_, _, None, _) | (_, _, _, None) => {
            SteamUpdateState::Unknown
        }
        (_, Some(local), Some(latest), Some(approved)) => {
            if approved > 0 && latest == approved {
                if local < approved {
                    if input.is_blocked {
                        SteamUpdateState::UpdateSafe
                    } else {
                        SteamUpdateState::UnblockedWaitingForUpdate
                    }
                } else if local == approved {
                    SteamUpdateState::UpToDate
                } else {
                    SteamUpdateState::LocalAhead
                }
            } else if local < latest {
                SteamUpdateState::UpdatePendingReview
            } else if approved > 0 && local > approved {
                SteamUpdateState::LocalAhead
            } else if approved == 0 || local == approved {
                SteamUpdateState::UpToDate
            } else {
                SteamUpdateState::UpdatePendingReview
            }
        }
    };

    let stable_target = if has_valid_manifest_url(input.stable_manifest_url.as_deref()) {
        input.stable_approved_build.filter(|&b| b > 0)
    } else {
        None
    };

    // Pinned Update and Downgrade apply strictly on the Stable channel; Beta
    // installations are never interfered with by AetherDesk.
    let (update_available, downgrade_available) = match (
        input.channel,
        input.local_build.filter(|&b| b > 0),
        stable_target,
    ) {
        (SteamChannel::Stable, Some(local), Some(target)) if local < target => (true, false),
        (SteamChannel::Stable, Some(local), Some(target)) if local > target => (false, true),
        _ => (false, false),
    };
    let downgrade_target_build = if downgrade_available {
        stable_target
    } else {
        None
    };

    SteamUpdateAdvisory {
        state,
        channel: input.channel,
        local_build: input.local_build,
        latest_build: input.latest_build,
        approved_build: input.approved_build,
        is_blocked: input.is_blocked,
        min_dll: input.min_dll.clone(),
        dll_update_recommended,
        update_available,
        downgrade_available,
        downgrade_target_build,
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CachedRemoteEntry {
    pub fetched_at: Instant,
    pub policy: RemoteSteamUpdatePolicy,
}

pub(crate) struct RemoteCache {
    entry: Option<CachedRemoteEntry>,
    ttl: Duration,
}

impl RemoteCache {
    pub(crate) fn new(ttl: Duration) -> Self {
        Self { entry: None, ttl }
    }

    pub(crate) fn get_fresh(
        &self,
        now: Instant,
        force_refresh: bool,
    ) -> Option<RemoteSteamUpdatePolicy> {
        if force_refresh {
            return None;
        }
        let entry = self.entry.as_ref()?;
        if now.saturating_duration_since(entry.fetched_at) < self.ttl {
            Some(entry.policy.clone())
        } else {
            None
        }
    }

    pub(crate) fn store(&mut self, policy: RemoteSteamUpdatePolicy, now: Instant) {
        self.entry = Some(CachedRemoteEntry {
            fetched_at: now,
            policy,
        });
    }
}

fn global_remote_cache() -> &'static Mutex<RemoteCache> {
    static CACHE: OnceLock<Mutex<RemoteCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(RemoteCache::new(REMOTE_CACHE_TTL)))
}

async fn fetch_text(client: &reqwest::Client, url: &str) -> Result<String, String> {
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|err| format!("HTTP request failed for {}: {}", url, err))?;
    if !response.status().is_success() {
        return Err(format!(
            "HTTP status {} for {}",
            response.status().as_u16(),
            url
        ));
    }
    response
        .text()
        .await
        .map_err(|err| format!("Failed to read response body from {}: {}", url, err))
}

async fn fetch_remote_policy() -> Result<RemoteSteamUpdatePolicy, String> {
    let client =
        crate::updater::http::update_client_with(REMOTE_REQUEST_TIMEOUT, REMOTE_REQUEST_TIMEOUT);

    let epoch_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let url = format!("{}?t={}", REMOTE_POLICY_URL, epoch_secs);
    let policy_raw = fetch_text(&client, &url).await?;
    parse_remote_policy(&policy_raw)
}

pub(crate) async fn resolve_remote_policy(
    force_refresh: bool,
) -> Result<RemoteSteamUpdatePolicy, String> {
    let now = Instant::now();
    if let Ok(guard) = global_remote_cache().lock() {
        if let Some(cached) = guard.get_fresh(now, force_refresh) {
            return Ok(cached);
        }
    }

    let policy = fetch_remote_policy().await?;
    if let Ok(mut guard) = global_remote_cache().lock() {
        guard.store(policy.clone(), Instant::now());
    }
    Ok(policy)
}

/// Evaluates the Steam client update advisory for the configured Steam root.
///
/// Local disk state (channel, build ID, update block, installed DLL version) is
/// always read fresh; the unified remote policy (`state/steam_update.json`) is
/// cached in memory for 15 minutes unless `force_refresh` is true. Any network,
/// HTTP, or parse error degrades silently to `SteamUpdateState::Unknown`.
pub async fn check_steam_client_advisory(
    steam_path: &str,
    force_refresh: bool,
) -> SteamUpdateAdvisory {
    if steam_path.trim().is_empty() {
        return SteamUpdateAdvisory::unknown();
    }

    let steam_dir = Path::new(steam_path);
    let channel = detect_local_steam_channel(steam_dir);
    let local_build = detect_local_steam_build(steam_dir);
    let is_blocked = SteamUpdateGuard::new(steam_path)
        .is_blocked()
        .unwrap_or(false);
    let installed_dll_version = crate::updater::dll_version::read_installed_dll_version(steam_dir);

    if channel == SteamChannel::Unknown || local_build.is_none() {
        return evaluate_advisory(&AdvisoryInput {
            channel,
            local_build,
            latest_build: None,
            approved_build: None,
            min_dll: None,
            installed_dll_version,
            is_blocked,
            stable_approved_build: None,
            stable_manifest_url: None,
        });
    }

    let policy = match resolve_remote_policy(force_refresh).await {
        Ok(remote) => remote,
        Err(err) => {
            crate::desk_log_warn!("steam", "Steam client update advisory unavailable: {}", err);
            return evaluate_advisory(&AdvisoryInput {
                channel,
                local_build,
                latest_build: None,
                approved_build: None,
                min_dll: None,
                installed_dll_version,
                is_blocked,
                stable_approved_build: None,
                stable_manifest_url: None,
            });
        }
    };

    let channel_policy = policy.policy_for(channel);
    evaluate_advisory(&AdvisoryInput {
        channel,
        local_build,
        latest_build: channel_policy
            .and_then(|p| p.latest_build)
            .filter(|&b| b > 0),
        approved_build: channel_policy.map(|p| p.approved_build),
        min_dll: channel_policy.and_then(|p| p.min_dll.clone()),
        installed_dll_version,
        is_blocked,
        stable_approved_build: Some(policy.stable.approved_build),
        stable_manifest_url: policy.stable.manifest_url.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_steam_dir() -> tempfile::TempDir {
        tempfile::tempdir().expect("temp dir")
    }

    #[test]
    fn detect_channel_absent_file_is_stable() {
        let dir = temp_steam_dir();
        assert_eq!(detect_local_steam_channel(dir.path()), SteamChannel::Stable);
    }

    #[test]
    fn detect_channel_empty_or_whitespace_is_stable() {
        let dir = temp_steam_dir();
        let package = dir.path().join("package");
        fs::create_dir_all(&package).expect("create package");

        fs::write(package.join("beta"), "").expect("write empty beta");
        assert_eq!(detect_local_steam_channel(dir.path()), SteamChannel::Stable);

        fs::write(package.join("beta"), "  \r\n\t ").expect("write spaces");
        assert_eq!(detect_local_steam_channel(dir.path()), SteamChannel::Stable);
    }

    #[test]
    fn detect_channel_publicbeta_is_beta() {
        let dir = temp_steam_dir();
        let package = dir.path().join("package");
        fs::create_dir_all(&package).expect("create package");

        fs::write(package.join("beta"), "publicbeta\n").expect("write beta");
        assert_eq!(detect_local_steam_channel(dir.path()), SteamChannel::Beta);

        fs::write(package.join("beta"), "\u{FEFF} PublicBeta \r\n").expect("write bom beta");
        assert_eq!(detect_local_steam_channel(dir.path()), SteamChannel::Beta);
    }

    #[test]
    fn detect_channel_other_branch_is_unknown() {
        let dir = temp_steam_dir();
        let package = dir.path().join("package");
        fs::create_dir_all(&package).expect("create package");

        fs::write(package.join("beta"), "steamdeck_publicbeta\n").expect("write other");
        assert_eq!(
            detect_local_steam_channel(dir.path()),
            SteamChannel::Unknown
        );
    }

    #[test]
    fn detect_channel_oversized_file_is_unknown() {
        let dir = temp_steam_dir();
        let package = dir.path().join("package");
        fs::create_dir_all(&package).expect("create package");

        fs::write(package.join("beta"), "a".repeat(65)).expect("write oversized");
        assert_eq!(
            detect_local_steam_channel(dir.path()),
            SteamChannel::Unknown
        );
    }

    #[test]
    fn detect_build_prefers_win64_manifest_over_win32_and_status() {
        let dir = temp_steam_dir();
        let package = dir.path().join("package");
        let aethercore = dir.path().join("aethercore");
        fs::create_dir_all(&package).expect("create package");
        fs::create_dir_all(&aethercore).expect("create aethercore");

        fs::write(
            package.join("steam_client_win64.manifest"),
            "\"steam_client_win64\"\n{\n\t\"version\"\t\t\"1794536281\"\n}\n",
        )
        .expect("write win64");
        fs::write(
            package.join("steam_client_win32.manifest"),
            "\"steam_client_win32\"\n{\n\t\"version\"\t\t\"1700000001\"\n}\n",
        )
        .expect("write win32");
        fs::write(
            aethercore.join("status.json"),
            r#"{"build_id": 1600000001}"#,
        )
        .expect("write status");

        assert_eq!(detect_local_steam_build(dir.path()), Some(1794536281));
    }

    #[test]
    fn detect_build_falls_back_to_win32_manifest() {
        let dir = temp_steam_dir();
        let package = dir.path().join("package");
        fs::create_dir_all(&package).expect("create package");

        fs::write(
            package.join("steam_client_win32.manifest"),
            "\"steam_client_win32\"\n{\n\t\"version\"\t\t\"1794536281\"\n}\n",
        )
        .expect("write win32");

        assert_eq!(detect_local_steam_build(dir.path()), Some(1794536281));
    }

    #[test]
    fn detect_build_falls_back_to_status_json() {
        let dir = temp_steam_dir();
        let aethercore = dir.path().join("aethercore");
        fs::create_dir_all(&aethercore).expect("create aethercore");

        fs::write(
            aethercore.join("status.json"),
            r#"{"build_id": "1794536281"}"#,
        )
        .expect("write status");

        assert_eq!(detect_local_steam_build(dir.path()), Some(1794536281));
    }

    #[test]
    fn detect_build_returns_none_for_corrupt_or_missing_files() {
        let dir = temp_steam_dir();
        assert_eq!(detect_local_steam_build(dir.path()), None);

        let package = dir.path().join("package");
        let aethercore = dir.path().join("aethercore");
        fs::create_dir_all(&package).expect("create package");
        fs::create_dir_all(&aethercore).expect("create aethercore");

        fs::write(
            package.join("steam_client_win64.manifest"),
            "\"version\" \"not_a_number\"",
        )
        .expect("write corrupt win64");
        fs::write(
            package.join("steam_client_win32.manifest"),
            "\"version\" \"0\"",
        )
        .expect("write zero win32");
        fs::write(aethercore.join("status.json"), "{invalid json").expect("write corrupt status");

        assert_eq!(detect_local_steam_build(dir.path()), None);
    }

    #[test]
    fn parse_remote_policy_accepts_v1_and_rejects_unsupported_schema() {
        let valid = r#"{
            "schema_version": 1,
            "stable": { "latest_build": 1794536281, "approved_build": 1794536281, "min_dll": "1.1.1" },
            "beta": { "latest_build": 1797035034, "approved_build": 0, "min_dll": null }
        }"#;
        let policy = parse_remote_policy(valid).expect("valid v1 policy");
        assert_eq!(policy.stable.latest_build, Some(1794536281));
        assert_eq!(policy.stable.approved_build, 1794536281);
        assert_eq!(policy.stable.min_dll.as_deref(), Some("1.1.1"));
        assert_eq!(policy.beta.latest_build, Some(1797035034));
        assert_eq!(policy.beta.approved_build, 0);
        assert_eq!(policy.beta.min_dll, None);

        let missing_latest = r#"{
            "schema_version": 1,
            "stable": { "approved_build": 1794536281, "min_dll": "1.1.1" },
            "beta": { "latest_build": 0, "approved_build": 0, "min_dll": null }
        }"#;
        let parsed = parse_remote_policy(missing_latest).expect("missing latest_build allowed");
        assert_eq!(parsed.stable.latest_build, None);
        assert_eq!(parsed.beta.latest_build, Some(0));

        let with_manifest = r#"{
            "schema_version": 1,
            "stable": {
                "latest_build": 1794536281,
                "approved_build": 1794536281,
                "min_dll": "1.1.1",
                "manifest_url": "https://raw.githubusercontent.com/SteamDatabase/SteamTracking/abc/ClientManifest/steam_client_win64"
            },
            "beta": { "latest_build": 1797035034, "approved_build": 0, "min_dll": null }
        }"#;
        let parsed_manifest = parse_remote_policy(with_manifest).expect("manifest_url allowed");
        assert_eq!(
            parsed_manifest.stable.manifest_url.as_deref(),
            Some("https://raw.githubusercontent.com/SteamDatabase/SteamTracking/abc/ClientManifest/steam_client_win64")
        );
        assert_eq!(parsed_manifest.beta.manifest_url, None);

        let unsupported = r#"{
            "schema_version": 2,
            "stable": { "latest_build": 1, "approved_build": 1, "min_dll": null },
            "beta": { "latest_build": 0, "approved_build": 0, "min_dll": null }
        }"#;
        assert!(parse_remote_policy(unsupported).is_err());
    }

    fn base_input() -> AdvisoryInput {
        AdvisoryInput {
            channel: SteamChannel::Stable,
            local_build: Some(1700000000),
            latest_build: Some(1794536281),
            approved_build: Some(1794536281),
            min_dll: None,
            installed_dll_version: None,
            is_blocked: true,
            stable_approved_build: Some(1794536281),
            stable_manifest_url: Some(
                "https://raw.githubusercontent.com/SteamDatabase/SteamTracking/abc/ClientManifest/steam_client_win64"
                    .to_string(),
            ),
        }
    }

    #[test]
    fn evaluate_advisory_update_safe_when_blocked_and_latest_matches_approved() {
        let advisory = evaluate_advisory(&AdvisoryInput {
            min_dll: Some("1.1.1".to_string()),
            installed_dll_version: Some("1.0.3".to_string()),
            ..base_input()
        });

        assert_eq!(advisory.state, SteamUpdateState::UpdateSafe);
        assert!(advisory.dll_update_recommended);
        assert!(advisory.update_available);
        assert!(!advisory.downgrade_available);
        assert_eq!(advisory.downgrade_target_build, None);
    }

    #[test]
    fn evaluate_advisory_unblocked_waiting_when_not_blocked() {
        let advisory = evaluate_advisory(&AdvisoryInput {
            min_dll: Some("1.1.1".to_string()),
            installed_dll_version: Some("1.1.1".to_string()),
            is_blocked: false,
            ..base_input()
        });

        assert_eq!(advisory.state, SteamUpdateState::UnblockedWaitingForUpdate);
        assert!(!advisory.dll_update_recommended);
        assert!(!advisory.downgrade_available);
    }

    #[test]
    fn evaluate_advisory_pending_review_when_latest_exceeds_approved() {
        let advisory = evaluate_advisory(&AdvisoryInput {
            latest_build: Some(1800000000),
            ..base_input()
        });

        assert_eq!(advisory.state, SteamUpdateState::UpdatePendingReview);
        assert!(!advisory.downgrade_available);
    }

    #[test]
    fn evaluate_advisory_never_safe_when_approved_is_zero() {
        let advisory = evaluate_advisory(&AdvisoryInput {
            channel: SteamChannel::Beta,
            approved_build: Some(0),
            ..base_input()
        });

        assert_eq!(advisory.state, SteamUpdateState::UpdatePendingReview);
    }

    #[test]
    fn evaluate_advisory_up_to_date_and_local_ahead() {
        let up_to_date = evaluate_advisory(&AdvisoryInput {
            local_build: Some(1794536281),
            min_dll: Some("1.1.1".to_string()),
            installed_dll_version: Some("1.1.1".to_string()),
            ..base_input()
        });
        assert_eq!(up_to_date.state, SteamUpdateState::UpToDate);
        assert!(!up_to_date.dll_update_recommended);
        assert!(!up_to_date.downgrade_available);

        let closed_up_to_date = evaluate_advisory(&AdvisoryInput {
            channel: SteamChannel::Beta,
            local_build: Some(1794536281),
            approved_build: Some(0),
            ..base_input()
        });
        assert_eq!(closed_up_to_date.state, SteamUpdateState::UpToDate);

        let local_ahead = evaluate_advisory(&AdvisoryInput {
            local_build: Some(1800000000),
            ..base_input()
        });
        assert_eq!(local_ahead.state, SteamUpdateState::LocalAhead);
    }

    #[test]
    fn evaluate_advisory_downgrade_and_pinned_update_are_stable_only() {
        let stable_ahead = evaluate_advisory(&AdvisoryInput {
            channel: SteamChannel::Stable,
            local_build: Some(1800000000),
            ..base_input()
        });
        assert!(!stable_ahead.update_available);
        assert!(stable_ahead.downgrade_available);
        assert_eq!(stable_ahead.downgrade_target_build, Some(1794536281));

        let stable_behind_while_latest_unapproved = evaluate_advisory(&AdvisoryInput {
            channel: SteamChannel::Stable,
            local_build: Some(1700000000),
            latest_build: Some(1800000000),
            approved_build: Some(1794536281),
            ..base_input()
        });
        assert!(stable_behind_while_latest_unapproved.update_available);
        assert!(!stable_behind_while_latest_unapproved.downgrade_available);

        let stable_ahead_no_manifest = evaluate_advisory(&AdvisoryInput {
            channel: SteamChannel::Stable,
            local_build: Some(1800000000),
            stable_manifest_url: None,
            ..base_input()
        });
        assert!(!stable_ahead_no_manifest.update_available);
        assert!(!stable_ahead_no_manifest.downgrade_available);
        assert_eq!(stable_ahead_no_manifest.downgrade_target_build, None);

        let stable_behind_no_manifest = evaluate_advisory(&AdvisoryInput {
            channel: SteamChannel::Stable,
            local_build: Some(1700000000),
            stable_manifest_url: None,
            ..base_input()
        });
        assert!(!stable_behind_no_manifest.update_available);

        let stable_ahead_http_rejected = evaluate_advisory(&AdvisoryInput {
            channel: SteamChannel::Stable,
            local_build: Some(1800000000),
            stable_manifest_url: Some("http://insecure.example/manifest".to_string()),
            ..base_input()
        });
        assert!(!stable_ahead_http_rejected.downgrade_available);

        // Beta channel is never interfered with: neither Update nor Downgrade.
        let beta_unapproved = evaluate_advisory(&AdvisoryInput {
            channel: SteamChannel::Beta,
            local_build: Some(1797035034),
            latest_build: Some(1797035034),
            approved_build: Some(0),
            ..base_input()
        });
        assert!(!beta_unapproved.update_available);
        assert!(!beta_unapproved.downgrade_available);
        assert_eq!(beta_unapproved.downgrade_target_build, None);

        let beta_behind = evaluate_advisory(&AdvisoryInput {
            channel: SteamChannel::Beta,
            local_build: Some(1700000000),
            latest_build: Some(1797035034),
            approved_build: Some(1797035034),
            ..base_input()
        });
        assert!(!beta_behind.update_available);
        assert!(!beta_behind.downgrade_available);
    }

    #[test]
    fn evaluate_advisory_unknown_when_inputs_missing_or_unknown_channel() {
        let missing_local = evaluate_advisory(&AdvisoryInput {
            local_build: None,
            ..base_input()
        });
        assert_eq!(missing_local.state, SteamUpdateState::Unknown);
        assert!(!missing_local.downgrade_available);

        let unknown_channel = evaluate_advisory(&AdvisoryInput {
            channel: SteamChannel::Unknown,
            ..base_input()
        });
        assert_eq!(unknown_channel.state, SteamUpdateState::Unknown);
        assert!(!unknown_channel.downgrade_available);

        let missing_latest = evaluate_advisory(&AdvisoryInput {
            latest_build: None,
            ..base_input()
        });
        assert_eq!(missing_latest.state, SteamUpdateState::Unknown);

        let zero_latest = evaluate_advisory(&AdvisoryInput {
            latest_build: Some(0),
            ..base_input()
        });
        assert_eq!(zero_latest.state, SteamUpdateState::Unknown);
    }

    fn sample_policy() -> RemoteSteamUpdatePolicy {
        RemoteSteamUpdatePolicy {
            schema_version: SUPPORTED_SCHEMA_VERSION,
            stable: RemoteChannelPolicy {
                latest_build: Some(1794536281),
                approved_build: 1794536281,
                min_dll: Some("1.1.1".to_string()),
                manifest_url: None,
            },
            beta: RemoteChannelPolicy {
                latest_build: Some(1797035034),
                approved_build: 0,
                min_dll: None,
                manifest_url: None,
            },
        }
    }

    #[test]
    fn remote_cache_hits_within_ttl_and_misses_after_expiry() {
        let ttl = Duration::from_secs(900);
        let mut cache = RemoteCache::new(ttl);
        let t0 = Instant::now();
        let policy = sample_policy();

        cache.store(policy.clone(), t0);

        let hit = cache.get_fresh(t0 + Duration::from_secs(60), false);
        assert_eq!(hit, Some(policy));

        let expired = cache.get_fresh(t0 + ttl, false);
        assert_eq!(expired, None);
    }

    #[test]
    fn remote_cache_bypasses_when_force_refresh_is_true() {
        let ttl = Duration::from_secs(900);
        let mut cache = RemoteCache::new(ttl);
        let t0 = Instant::now();

        cache.store(sample_policy(), t0);

        let bypassed = cache.get_fresh(t0 + Duration::from_secs(1), true);
        assert_eq!(bypassed, None);
    }

    #[test]
    fn detect_build_skips_stale_win32_manifest_when_win64_installed_exists() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pkg = dir.path().join("package");
        fs::create_dir_all(&pkg).expect("package dir");
        fs::write(pkg.join("steam_client_win64.installed"), b"installed\n")
            .expect("win64.installed");
        fs::write(
            pkg.join("steam_client_win32.manifest"),
            "\"win32\"\n{\n\t\"version\"\t\t\"1769731672\"\n}\n",
        )
        .expect("win32.manifest");

        assert_eq!(detect_local_steam_build(dir.path()), None);
    }

    #[test]
    fn detect_build_prefers_publicbeta_win64_manifest_on_beta_channel() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pkg = dir.path().join("package");
        fs::create_dir_all(&pkg).expect("package dir");
        fs::write(pkg.join("beta"), "publicbeta\n").expect("beta");
        fs::write(
            pkg.join("steam_client_publicbeta_win64.manifest"),
            "\"win64\"\n{\n\t\"version\"\t\t\"1797035034\"\n}\n",
        )
        .expect("publicbeta manifest");
        fs::write(
            pkg.join("steam_client_win64.manifest"),
            "\"win64\"\n{\n\t\"version\"\t\t\"1794536281\"\n}\n",
        )
        .expect("stable manifest");

        assert_eq!(detect_local_steam_build(dir.path()), Some(1797035034));
    }
}
