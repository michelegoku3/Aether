use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::updater::github::GithubReleaseManager;

/// Supported schema version for `MigoReleases/state/steam_update.json`.
pub const SUPPORTED_SCHEMA_VERSION: u32 = 1;

/// Matches `AetherDLL/AetherCore/core/SteamVersion.cpp`: a branch name is a
/// handful of bytes ("publicbeta"); larger files are not valid channel markers.
const MAX_BETA_BRANCH_BYTES: u64 = 64;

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

/// Per-channel manual approval entry in `state/steam_update.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteChannelPolicy {
    pub approved_build: u64,
    pub min_dll: Option<String>,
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

    let bytes = match fs::read(&marker) {
        Ok(bytes) => bytes,
        Err(_) => return SteamChannel::Unknown,
    };
    let raw = match std::str::from_utf8(&bytes) {
        Ok(raw) => raw,
        Err(_) => return SteamChannel::Unknown,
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
pub fn detect_local_steam_build(steam_dir: &Path) -> Option<u64> {
    let package_dir = steam_dir.join("package");
    parse_kv1_manifest_version(&package_dir.join("steam_client_win64.manifest"))
        .or_else(|| parse_kv1_manifest_version(&package_dir.join("steam_client_win32.manifest")))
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

/// Parses `state/stable.txt` or `state/beta.txt` into a positive Steam build ID.
pub fn parse_latest_build(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    let cleaned = trimmed.strip_prefix('\u{FEFF}').unwrap_or(trimmed).trim();
    let build = cleaned
        .parse::<u64>()
        .map_err(|err| format!("Invalid Steam latest build '{}': {}", cleaned, err))?;
    if build == 0 {
        return Err("Steam latest build must be greater than zero".to_string());
    }
    Ok(build)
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
            } else if approved > 0 && local == approved {
                SteamUpdateState::UpToDate
            } else if approved == 0 {
                SteamUpdateState::UpToDate
            } else {
                SteamUpdateState::UpdatePendingReview
            }
        }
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
    }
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
            "stable": { "approved_build": 1794536281, "min_dll": "1.1.1" },
            "beta": { "approved_build": 0, "min_dll": null }
        }"#;
        let policy = parse_remote_policy(valid).expect("valid v1 policy");
        assert_eq!(policy.stable.approved_build, 1794536281);
        assert_eq!(policy.stable.min_dll.as_deref(), Some("1.1.1"));
        assert_eq!(policy.beta.approved_build, 0);
        assert_eq!(policy.beta.min_dll, None);

        let unsupported = r#"{
            "schema_version": 2,
            "stable": { "approved_build": 1, "min_dll": null },
            "beta": { "approved_build": 0, "min_dll": null }
        }"#;
        assert!(parse_remote_policy(unsupported).is_err());
    }

    #[test]
    fn parse_latest_build_trims_whitespace_and_rejects_invalid() {
        assert_eq!(parse_latest_build("  1794536281\r\n").unwrap(), 1794536281);
        assert!(parse_latest_build("0\n").is_err());
        assert!(parse_latest_build("not-a-build").is_err());
        assert!(parse_latest_build("").is_err());
    }

    #[test]
    fn evaluate_advisory_update_safe_when_blocked_and_latest_matches_approved() {
        let advisory = evaluate_advisory(&AdvisoryInput {
            channel: SteamChannel::Stable,
            local_build: Some(1700000000),
            latest_build: Some(1794536281),
            approved_build: Some(1794536281),
            min_dll: Some("1.1.1".to_string()),
            installed_dll_version: Some("1.0.3".to_string()),
            is_blocked: true,
        });

        assert_eq!(advisory.state, SteamUpdateState::UpdateSafe);
        assert!(advisory.dll_update_recommended);
    }

    #[test]
    fn evaluate_advisory_unblocked_waiting_when_not_blocked() {
        let advisory = evaluate_advisory(&AdvisoryInput {
            channel: SteamChannel::Stable,
            local_build: Some(1700000000),
            latest_build: Some(1794536281),
            approved_build: Some(1794536281),
            min_dll: Some("1.1.1".to_string()),
            installed_dll_version: Some("1.1.1".to_string()),
            is_blocked: false,
        });

        assert_eq!(advisory.state, SteamUpdateState::UnblockedWaitingForUpdate);
        assert!(!advisory.dll_update_recommended);
    }

    #[test]
    fn evaluate_advisory_pending_review_when_latest_exceeds_approved() {
        let advisory = evaluate_advisory(&AdvisoryInput {
            channel: SteamChannel::Stable,
            local_build: Some(1700000000),
            latest_build: Some(1800000000),
            approved_build: Some(1794536281),
            min_dll: None,
            installed_dll_version: None,
            is_blocked: true,
        });

        assert_eq!(advisory.state, SteamUpdateState::UpdatePendingReview);
    }

    #[test]
    fn evaluate_advisory_never_safe_when_approved_is_zero() {
        let advisory = evaluate_advisory(&AdvisoryInput {
            channel: SteamChannel::Beta,
            local_build: Some(1700000000),
            latest_build: Some(1794536281),
            approved_build: Some(0),
            min_dll: None,
            installed_dll_version: None,
            is_blocked: true,
        });

        assert_eq!(advisory.state, SteamUpdateState::UpdatePendingReview);
    }

    #[test]
    fn evaluate_advisory_up_to_date_and_local_ahead() {
        let up_to_date = evaluate_advisory(&AdvisoryInput {
            channel: SteamChannel::Stable,
            local_build: Some(1794536281),
            latest_build: Some(1794536281),
            approved_build: Some(1794536281),
            min_dll: Some("1.1.1".to_string()),
            installed_dll_version: Some("1.1.1".to_string()),
            is_blocked: true,
        });
        assert_eq!(up_to_date.state, SteamUpdateState::UpToDate);
        assert!(!up_to_date.dll_update_recommended);

        let closed_up_to_date = evaluate_advisory(&AdvisoryInput {
            channel: SteamChannel::Beta,
            local_build: Some(1794536281),
            latest_build: Some(1794536281),
            approved_build: Some(0),
            min_dll: None,
            installed_dll_version: None,
            is_blocked: true,
        });
        assert_eq!(closed_up_to_date.state, SteamUpdateState::UpToDate);

        let local_ahead = evaluate_advisory(&AdvisoryInput {
            channel: SteamChannel::Stable,
            local_build: Some(1800000000),
            latest_build: Some(1794536281),
            approved_build: Some(1794536281),
            min_dll: None,
            installed_dll_version: None,
            is_blocked: true,
        });
        assert_eq!(local_ahead.state, SteamUpdateState::LocalAhead);
    }

    #[test]
    fn evaluate_advisory_unknown_when_inputs_missing_or_unknown_channel() {
        let missing_local = evaluate_advisory(&AdvisoryInput {
            channel: SteamChannel::Stable,
            local_build: None,
            latest_build: Some(1794536281),
            approved_build: Some(1794536281),
            min_dll: None,
            installed_dll_version: None,
            is_blocked: true,
        });
        assert_eq!(missing_local.state, SteamUpdateState::Unknown);

        let unknown_channel = evaluate_advisory(&AdvisoryInput {
            channel: SteamChannel::Unknown,
            local_build: Some(1700000000),
            latest_build: Some(1794536281),
            approved_build: Some(1794536281),
            min_dll: None,
            installed_dll_version: None,
            is_blocked: true,
        });
        assert_eq!(unknown_channel.state, SteamUpdateState::Unknown);
    }
}
