//! Per-tool installed file manifest used for conservative uninstall.
//!
//! Each on-demand tool writes `.aether-manifest.json` inside its directory
//! (`ExternalTools/<Tool>/`) right after extraction. The portable uninstaller
//! reads this manifest and removes only files whose on-disk SHA-256 still
//! matches what AetherDesk installed, leaving user-modified or unrelated files
//! untouched.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::path::{Component, Path};

pub const TOOL_MANIFEST_FILE: &str = ".aether-manifest.json";
pub const TOOL_VERSION_FILE: &str = "VERSION";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ManifestFileEntry {
    /// Forward-slash relative path inside the tool directory (normal components only).
    pub path: String,
    /// Lowercase hex SHA-256 digest of the installed file.
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InstalledToolManifest {
    pub tool_id: String,
    pub version: String,
    pub files: Vec<ManifestFileEntry>,
}

/// Computes the lowercase hex SHA-256 digest of a file on disk.
pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file =
        fs::File::open(path).map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 16 * 1024];
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

/// Builds a deterministic manifest for every regular file under `dir`,
/// excluding the manifest file itself.
pub fn build_manifest_for_dir(
    tool_id: &str,
    version: &str,
    dir: &Path,
) -> Result<InstalledToolManifest, String> {
    let mut files = Vec::new();
    for path in crate::external_tools::fs::walk_files(dir) {
        let Ok(rel) = path.strip_prefix(dir) else {
            continue;
        };
        let rel_str = path_to_forward_slash(rel)?;
        if rel_str == TOOL_MANIFEST_FILE {
            continue;
        }
        let sha256 = sha256_file(&path)?;
        files.push(ManifestFileEntry {
            path: rel_str,
            sha256,
        });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(InstalledToolManifest {
        tool_id: tool_id.to_string(),
        version: version.to_string(),
        files,
    })
}

/// Writes `.aether-manifest.json` inside `dir`.
pub fn write_manifest(dir: &Path, manifest: &InstalledToolManifest) -> Result<(), String> {
    let json = serde_json::to_string_pretty(manifest)
        .map_err(|e| format!("Failed to serialize tool manifest: {e}"))?;
    let path = dir.join(TOOL_MANIFEST_FILE);
    fs::write(&path, json).map_err(|e| format!("Failed to write {}: {e}", path.display()))
}

/// Reads and validates `.aether-manifest.json` inside `dir`.
///
/// Returns `Ok(None)` when the manifest file does not exist. Rejects any entry
/// whose relative path attempts traversal (`..`), root/prefix escapes, or empty
/// segments so a tampered manifest can never escape the tool directory.
pub fn read_manifest(dir: &Path) -> Result<Option<InstalledToolManifest>, String> {
    let path = dir.join(TOOL_MANIFEST_FILE);
    if !path.is_file() {
        return Ok(None);
    }
    let raw =
        fs::read_to_string(&path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    let manifest: InstalledToolManifest = serde_json::from_str(&raw)
        .map_err(|e| format!("Failed to parse {}: {e}", path.display()))?;
    for entry in &manifest.files {
        validate_relative_path(&entry.path)?;
    }
    Ok(Some(manifest))
}

fn path_to_forward_slash(rel: &Path) -> Result<String, String> {
    let mut parts = Vec::new();
    for component in rel.components() {
        match component {
            Component::Normal(part) => {
                let s = part
                    .to_str()
                    .ok_or_else(|| format!("Non-UTF-8 path component in {}", rel.display()))?;
                parts.push(s);
            }
            _ => {
                return Err(format!(
                    "Invalid relative path component in {}",
                    rel.display()
                ));
            }
        }
    }
    if parts.is_empty() {
        return Err("Empty relative path in tool manifest".to_string());
    }
    Ok(parts.join("/"))
}

fn validate_relative_path(raw: &str) -> Result<(), String> {
    if raw.is_empty() || raw.contains('\\') || raw.starts_with('/') {
        return Err(format!("Unsafe manifest path: {raw}"));
    }
    let path = Path::new(raw);
    let mut saw_normal = false;
    for component in path.components() {
        match component {
            Component::Normal(_) => saw_normal = true,
            _ => return Err(format!("Unsafe manifest path: {raw}")),
        }
    }
    if !saw_normal {
        return Err(format!("Empty manifest path: {raw}"));
    }
    Ok(())
}
