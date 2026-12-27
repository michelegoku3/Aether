//! Valve `steam_client_win64` manifest parsing and package SHA-256 verification.

use std::collections::HashMap;
use std::path::Path;

use regex::Regex;

pub(super) const MANIFEST_FILE_NAME: &str = "steam_client_win64";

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

pub(super) fn is_safe_package_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && !name.contains('\0')
        && !name.contains('?')
        && !name.contains('#')
}

pub(super) fn is_valid_sha256_hex(value: &str) -> bool {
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
    crate::util::fs::sha256_file(path)
}

pub(super) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}
