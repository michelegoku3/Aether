//! Registry and strict version/integrity inspection for on-demand external tools.
//!
//! External tools (Steamless, UCOnline2) are not bundled inside the AetherDesk
//! archive. Each tool is pinned here by exact version and archive SHA-256 so
//! AetherDesk never runs an incompatible or corrupted bundle.

use crate::core::paths::LocalAppPaths;
use crate::external_tools::manifest::read_manifest;
use crate::online::bundle::Uco2Bundle;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Identifier of an on-demand external tool managed by AetherDesk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExternalToolId {
    Steamless,
    Uco2,
    Ludusavi,
    Rclone,
}

impl ExternalToolId {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Steamless => "steamless",
            Self::Uco2 => "uco2",
            Self::Ludusavi => "ludusavi",
            Self::Rclone => "rclone",
        }
    }
}

/// On-disk readiness state of an external tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExternalToolState {
    /// Required files are present and `.aether-manifest.json` matches the pinned tool and version.
    Ready,
    /// Tool directory does not exist or is empty.
    Missing,
    /// Tool directory exists with files, but required binaries/plugins are missing.
    Corrupted,
    /// Required files exist, but `.aether-manifest.json` is missing, unreadable, or differs from the pinned version.
    Outdated,
}

/// Status snapshot returned to the frontend over IPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalToolStatus {
    pub tool_id: ExternalToolId,
    pub display_name: String,
    pub state: ExternalToolState,
    pub installed_version: Option<String>,
    pub required_version: String,
    pub download_size_bytes: u64,
}

/// Static specification of a pinned external tool release.
#[derive(Clone, Copy)]
pub struct ExternalToolSpec {
    pub id: ExternalToolId,
    pub display_name: &'static str,
    pub expected_version: &'static str,
    pub download_url: &'static str,
    pub sha256: &'static str,
    pub download_size_bytes: u64,
    pub install_dir_fn: fn() -> PathBuf,
    pub validator: fn(&Path) -> bool,
}

impl ExternalToolSpec {
    pub fn install_dir(&self) -> PathBuf {
        (self.install_dir_fn)()
    }

    pub fn is_valid_dir(&self, dir: &Path) -> bool {
        (self.validator)(dir)
    }
}

const STEAMLESS_SPEC: ExternalToolSpec = ExternalToolSpec {
    id: ExternalToolId::Steamless,
    display_name: "Steamless",
    expected_version: "v3.1.0.5",
    download_url:
        "https://github.com/atom0s/Steamless/releases/download/v3.1.0.5/Steamless.v3.1.0.5.-.by.atom0s.zip",
    sha256: "e3e2d22e098ff3fb359b2876aa2bed9596f0501e6ff588cbffae90a76d2dc4f5",
    download_size_bytes: 610_646,
    install_dir_fn: LocalAppPaths::steamless_dir,
    validator: is_valid_steamless_dir,
};

const UCO2_SPEC: ExternalToolSpec = ExternalToolSpec {
    id: ExternalToolId::Uco2,
    display_name: "UCOnline2",
    expected_version: "v1.19.8",
    download_url:
        "https://github.com/LukeWarmSodas/uc-online2/releases/download/v1.19.8/uc-online2-v1.19.8-release.zip",
    sha256: "690c4b18e26181c3f3c2ad7616ab8ebce6529df057fe8d1f837f143183947701",
    download_size_bytes: 1_107_149,
    install_dir_fn: LocalAppPaths::uco2_dir,
    validator: Uco2Bundle::is_valid_dir,
};

const LUDUSAVI_SPEC: ExternalToolSpec = ExternalToolSpec {
    id: ExternalToolId::Ludusavi,
    display_name: "Ludusavi",
    expected_version: "v0.31.0",
    download_url:
        "https://github.com/mtkennerly/ludusavi/releases/download/v0.31.0/ludusavi-v0.31.0-win64.zip",
    sha256: "f47a8ad8c708f01d2eb124704973beffab205e292f5287a10fc4a101f8d68706",
    download_size_bytes: 13_802_820,
    install_dir_fn: LocalAppPaths::ludusavi_dir,
    validator: is_valid_ludusavi_dir,
};

const RCLONE_SPEC: ExternalToolSpec = ExternalToolSpec {
    id: ExternalToolId::Rclone,
    display_name: "rclone",
    expected_version: "v1.76.1",
    download_url:
        "https://github.com/rclone/rclone/releases/download/v1.76.1/rclone-v1.76.1-windows-amd64.zip",
    sha256: "dd427474e0cdb8bf1461c742340c893f153ec7bede92e5c1c80659248ec1dfa8",
    download_size_bytes: 31_728_496,
    install_dir_fn: LocalAppPaths::rclone_dir,
    validator: is_valid_rclone_dir,
};

/// Ordered list of every external tool managed by AetherDesk.
pub const ALL_EXTERNAL_TOOLS: [ExternalToolId; 4] = [
    ExternalToolId::Steamless,
    ExternalToolId::Uco2,
    ExternalToolId::Ludusavi,
    ExternalToolId::Rclone,
];

/// Returns the static specification for a given tool.
pub fn spec_for(id: ExternalToolId) -> &'static ExternalToolSpec {
    match id {
        ExternalToolId::Steamless => &STEAMLESS_SPEC,
        ExternalToolId::Uco2 => &UCO2_SPEC,
        ExternalToolId::Ludusavi => &LUDUSAVI_SPEC,
        ExternalToolId::Rclone => &RCLONE_SPEC,
    }
}

/// Resolves the active specification for a given tool.
///
/// Decouples callers from the static compile-time catalog so a curated remote
/// policy layer can later override versions/URLs per AetherDesk release without
/// changing installer, uninstaller, or UI call sites.
pub fn resolve_spec(id: ExternalToolId) -> &'static ExternalToolSpec {
    spec_for(id)
}

/// Validates a Steamless installation directory.
pub fn is_valid_steamless_dir(dir: &Path) -> bool {
    dir.join("Steamless.CLI.exe").is_file() && dir.join("Plugins").is_dir()
}

/// Validates a Ludusavi installation directory.
pub fn is_valid_ludusavi_dir(dir: &Path) -> bool {
    dir.join("ludusavi.exe").is_file()
}

/// Validates an rclone installation directory.
pub fn is_valid_rclone_dir(dir: &Path) -> bool {
    dir.join("rclone.exe").is_file()
}

/// Reads the installed version from `.aether-manifest.json` inside `dir` when
/// it belongs to `expected_tool_id` and carries a non-empty version string.
pub fn read_installed_version(dir: &Path, expected_tool_id: ExternalToolId) -> Option<String> {
    let manifest = read_manifest(dir).ok()??;
    if manifest.tool_id != expected_tool_id.as_str() {
        return None;
    }
    let trimmed = manifest.version.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Evaluates the strict readiness state of `spec` at `dir`.
pub fn inspect_status_at(spec: &ExternalToolSpec, dir: &Path) -> ExternalToolStatus {
    let installed_version = read_installed_version(dir, spec.id);

    let state = if !dir.is_dir() {
        ExternalToolState::Missing
    } else if !spec.is_valid_dir(dir) {
        if dir_is_empty(dir) {
            ExternalToolState::Missing
        } else {
            ExternalToolState::Corrupted
        }
    } else if installed_version.as_deref() == Some(spec.expected_version) {
        ExternalToolState::Ready
    } else {
        ExternalToolState::Outdated
    };

    ExternalToolStatus {
        tool_id: spec.id,
        display_name: spec.display_name.to_string(),
        state,
        installed_version,
        required_version: spec.expected_version.to_string(),
        download_size_bytes: spec.download_size_bytes,
    }
}

/// Evaluates the strict readiness state of `id` in its configured install path.
pub fn inspect_status(id: ExternalToolId) -> ExternalToolStatus {
    let spec = resolve_spec(id);
    inspect_status_at(spec, &spec.install_dir())
}

/// Evaluates the strict readiness state of every managed external tool.
pub fn inspect_all_statuses() -> Vec<ExternalToolStatus> {
    ALL_EXTERNAL_TOOLS
        .iter()
        .copied()
        .map(inspect_status)
        .collect()
}

fn dir_is_empty(dir: &Path) -> bool {
    fs::read_dir(dir)
        .map(|mut entries| entries.next().is_none())
        .unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn assert_tool_states(id: ExternalToolId, exe_name: &str) {
        let spec = spec_for(id);
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join(spec.display_name);

        // Missing: directory does not exist.
        let status = inspect_status_at(spec, &dir);
        assert_eq!(status.state, ExternalToolState::Missing);

        // Corrupted: directory exists with unrelated file only.
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("junk.txt"), b"x").unwrap();
        let status = inspect_status_at(spec, &dir);
        assert_eq!(status.state, ExternalToolState::Corrupted);

        // Outdated: required executable exists, `.aether-manifest.json` missing or stale.
        fs::write(dir.join(exe_name), b"mz").unwrap();
        let status = inspect_status_at(spec, &dir);
        assert_eq!(status.state, ExternalToolState::Outdated);

        let stale_manifest = crate::external_tools::manifest::build_manifest_for_dir(
            spec.id.as_str(),
            "v0.0.1",
            &dir,
        )
        .unwrap();
        crate::external_tools::manifest::write_manifest(&dir, &stale_manifest).unwrap();
        let status = inspect_status_at(spec, &dir);
        assert_eq!(status.state, ExternalToolState::Outdated);
        assert_eq!(status.installed_version.as_deref(), Some("v0.0.1"));

        // Ready: required executable + `.aether-manifest.json` matching toolId and version.
        let current_manifest = crate::external_tools::manifest::build_manifest_for_dir(
            spec.id.as_str(),
            spec.expected_version,
            &dir,
        )
        .unwrap();
        crate::external_tools::manifest::write_manifest(&dir, &current_manifest).unwrap();
        let status = inspect_status_at(spec, &dir);
        assert_eq!(status.state, ExternalToolState::Ready);
        assert_eq!(
            status.installed_version.as_deref(),
            Some(spec.expected_version)
        );
    }

    #[test]
    fn ludusavi_and_rclone_inspect_all_states() {
        assert_tool_states(ExternalToolId::Ludusavi, "ludusavi.exe");
        assert_tool_states(ExternalToolId::Rclone, "rclone.exe");
    }

    #[test]
    fn official_github_release_specs_are_pinned() {
        assert!(spec_for(ExternalToolId::Steamless)
            .download_url
            .starts_with("https://github.com/atom0s/Steamless/releases/download/"));
        assert!(spec_for(ExternalToolId::Uco2)
            .download_url
            .starts_with("https://github.com/LukeWarmSodas/uc-online2/releases/download/"));
        assert!(spec_for(ExternalToolId::Ludusavi)
            .download_url
            .starts_with("https://github.com/mtkennerly/ludusavi/releases/download/"));
        assert!(spec_for(ExternalToolId::Rclone)
            .download_url
            .starts_with("https://github.com/rclone/rclone/releases/download/"));
    }

    #[test]
    fn resolve_spec_and_all_external_tools_cover_every_tool() {
        assert_eq!(
            ALL_EXTERNAL_TOOLS,
            [
                ExternalToolId::Steamless,
                ExternalToolId::Uco2,
                ExternalToolId::Ludusavi,
                ExternalToolId::Rclone,
            ]
        );
        for id in ALL_EXTERNAL_TOOLS {
            let resolved = resolve_spec(id);
            let pinned = spec_for(id);
            assert_eq!(resolved.id, pinned.id);
            assert_eq!(resolved.expected_version, pinned.expected_version);
            assert_eq!(resolved.download_url, pinned.download_url);
            assert_eq!(resolved.sha256, pinned.sha256);
        }
    }
}
