//! Registry and strict version/integrity inspection for on-demand external tools.
//!
//! External tools (Steamless, UCOnline2) are not bundled inside the AetherDesk
//! archive. Each tool is pinned here by exact version and archive SHA-256 so
//! AetherDesk never runs an incompatible or corrupted bundle.

use crate::core::paths::LocalAppPaths;
use crate::external_tools::manifest::TOOL_VERSION_FILE;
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
}

impl ExternalToolId {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Steamless => "steamless",
            Self::Uco2 => "uco2",
        }
    }
}

/// On-disk readiness state of an external tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExternalToolState {
    /// Required files are present and local `VERSION` matches the pinned version.
    Ready,
    /// Tool directory does not exist or is empty.
    Missing,
    /// Tool directory exists with files, but required binaries/plugins are missing.
    Corrupted,
    /// Required files exist, but `VERSION` is missing or differs from the pinned version.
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
        "https://raw.githubusercontent.com/michelegoku3/MigoReleases/external-tools/Steamless-v3.1.0.5.zip",
    sha256: "7c2dea6125def459d2998fc70995c9f1611294570d8f2f71a5d389f5b5e4dc43",
    download_size_bytes: 624_337,
    install_dir_fn: LocalAppPaths::steamless_dir,
    validator: is_valid_steamless_dir,
};

const UCO2_SPEC: ExternalToolSpec = ExternalToolSpec {
    id: ExternalToolId::Uco2,
    display_name: "UCOnline2",
    expected_version: "v1.19.8",
    download_url:
        "https://raw.githubusercontent.com/michelegoku3/MigoReleases/external-tools/UCO2-v1.19.8.zip",
    sha256: "62758b54eff7673c216508b89dfc53fb139bfed7803ea8a7665dd44d13b16c35",
    download_size_bytes: 1_042_103,
    install_dir_fn: LocalAppPaths::uco2_dir,
    validator: Uco2Bundle::is_valid_dir,
};

/// Returns the static specification for a given tool.
pub fn spec_for(id: ExternalToolId) -> &'static ExternalToolSpec {
    match id {
        ExternalToolId::Steamless => &STEAMLESS_SPEC,
        ExternalToolId::Uco2 => &UCO2_SPEC,
    }
}

/// Validates a Steamless installation directory.
pub fn is_valid_steamless_dir(dir: &Path) -> bool {
    dir.join("Steamless.CLI.exe").is_file() && dir.join("Plugins").is_dir()
}

/// Reads the trimmed `VERSION` marker inside `dir`, if present and non-empty.
pub fn read_installed_version(dir: &Path) -> Option<String> {
    let raw = fs::read_to_string(dir.join(TOOL_VERSION_FILE)).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Evaluates the strict readiness state of `spec` at `dir`.
pub fn inspect_status_at(spec: &ExternalToolSpec, dir: &Path) -> ExternalToolStatus {
    let installed_version = read_installed_version(dir);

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
    let spec = spec_for(id);
    inspect_status_at(spec, &spec.install_dir())
}

fn dir_is_empty(dir: &Path) -> bool {
    fs::read_dir(dir)
        .map(|mut entries| entries.next().is_none())
        .unwrap_or(true)
}
