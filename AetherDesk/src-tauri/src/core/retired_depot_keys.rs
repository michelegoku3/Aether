//! Persistent store for depot decryption keys retired when a `.lua` is removed.
//!
//! Twin of `AetherDLL/AetherCore/scripting/RetiredDepotKeys.{h,cpp}`
//! (shared contract in `docs/shared_contracts.md`).
//!
//! When a user removes a `.lua` for an installed, legitimately owned game,
//! Steam runs a `Reconfiguring` update to uninstall the removed DLC depots and
//! needs each removed depot's decryption key to read its local manifest.
//! Persisting the keys here before deleting the `.lua` ensures Steam can finish
//! teardown cleanly even when Steam is closed during removal or restarted
//! before the update runs.

use crate::core::paths::LocalAppPaths;
use crate::core::state_io;
use regex::Regex;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

const LOCK_STALE_AFTER: Duration = Duration::from_secs(60);
const LOCK_TIMEOUT: Duration = Duration::from_secs(5);
const LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(25);

/// Matches an uncommented `addappid(depot_id, <anything>, "<hex>")` or `'hex'`
/// line. Comments starting with `--` are skipped before matching.
static ADDAPPID_KEY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\baddappid\s*\(\s*(\d+)\s*,\s*[^,]+,\s*["']([0-9a-fA-F]+)["']\s*\)"#)
        .expect("static regex")
});

fn is_valid_hex_key(hex: &str) -> bool {
    !hex.is_empty() && hex.len().is_multiple_of(2) && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Extracts `(depot_id, hex_key)` pairs from a `.lua` file, ignoring commented
/// lines, inline `--` comments, and invalid/empty keys. Supports multi-line
/// `addappid(...)` calls.
pub fn extract_depot_keys_from_lua(lua_text: &str) -> BTreeMap<u32, String> {
    let mut stripped = String::with_capacity(lua_text.len());
    for line in lua_text.lines() {
        let code = line.split("--").next().unwrap_or(line);
        stripped.push_str(code);
        stripped.push('\n');
    }
    let mut keys = BTreeMap::new();
    for caps in ADDAPPID_KEY_RE.captures_iter(&stripped) {
        let Ok(depot_id) = caps[1].parse::<u32>() else {
            continue;
        };
        let hex = &caps[2];
        if depot_id > 0 && is_valid_hex_key(hex) {
            keys.insert(depot_id, hex.to_string());
        }
    }
    keys
}

pub fn default_store_path() -> PathBuf {
    LocalAppPaths::state_dir().join("retired_depot_keys.json")
}

const RETIRED_KEYS_LOCK_CONFIG: crate::core::state_io::ExclusiveLockConfig =
    crate::core::state_io::ExclusiveLockConfig {
        log_category: "library",
        label: "retired depot keys",
        timeout: LOCK_TIMEOUT,
        retry_interval: LOCK_RETRY_INTERVAL,
        stale_after: LOCK_STALE_AFTER,
    };

fn acquire_store_lock(
    store_path: &Path,
) -> Result<crate::core::state_io::ExclusiveFileLock, String> {
    crate::core::state_io::ExclusiveFileLock::acquire(store_path, RETIRED_KEYS_LOCK_CONFIG)
}

fn preserve_corrupt_store_copy(path: &Path) {
    crate::core::state_io::quarantine_corrupt_file(path, "library", "retired depot keys store");
}

/// Reads the retired depot keys store for a read-modify-write cycle.
/// Missing file returns an empty map; a present file that cannot be read or
/// parsed is quarantined to `.corrupt-<epoch>` and returns `Err` so existing
/// keys are never silently wiped.
fn read_store_strict(path: &Path) -> Result<BTreeMap<u32, String>, String> {
    let body = match fs::read_to_string(path) {
        Ok(body) => body,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => {
            crate::desk_log_warn!(
                "library",
                "Could not read retired depot keys store path={}: {}",
                path.display(),
                error
            );
            preserve_corrupt_store_copy(path);
            return Err(format!(
                "Retired depot keys store is unreadable (see {}.corrupt-*): {}",
                path.display(),
                error
            ));
        }
    };
    let value: serde_json::Value = match serde_json::from_str(&body) {
        Ok(value) => value,
        Err(error) => {
            crate::desk_log_warn!(
                "library",
                "Corrupt retired depot keys store path={}: {}",
                path.display(),
                error
            );
            preserve_corrupt_store_copy(path);
            return Err(format!(
                "Retired depot keys store is corrupt (see {}.corrupt-*): {}",
                path.display(),
                error
            ));
        }
    };
    let Some(map) = value.get("keys").and_then(|v| v.as_object()) else {
        crate::desk_log_warn!(
            "library",
            "Corrupt retired depot keys store (missing keys object) path={}",
            path.display()
        );
        preserve_corrupt_store_copy(path);
        return Err(format!(
            "Retired depot keys store is corrupt (missing keys object; see {}.corrupt-*)",
            path.display()
        ));
    };
    let mut out = BTreeMap::new();
    for (k, v) in map {
        let Ok(depot_id) = k.parse::<u32>() else {
            continue;
        };
        if let Some(hex) = v.as_str() {
            if depot_id > 0 && is_valid_hex_key(hex) {
                out.insert(depot_id, hex.to_string());
            }
        }
    }
    Ok(out)
}

fn serialize_store(keys: &BTreeMap<u32, String>) -> String {
    let mut out = String::from("{\"version\":1,\"keys\":{");
    for (idx, (depot_id, hex)) in keys.iter().enumerate() {
        if idx != 0 {
            out.push(',');
        }
        out.push('"');
        out.push_str(&depot_id.to_string());
        out.push_str("\":\"");
        out.push_str(hex);
        out.push('"');
    }
    out.push_str("}}");
    out
}

/// Merges `keys` into the retired depot keys JSON store at `path` under the
/// cross-process `.lock` file and publishes it atomically.
///
/// Returns the number of keys added or updated.
pub fn persist_retired_depot_keys_at(
    path: &Path,
    keys: &BTreeMap<u32, String>,
) -> Result<usize, String> {
    if keys.is_empty() {
        return Ok(0);
    }

    let _guard = acquire_store_lock(path)?;
    let mut merged = read_store_strict(path)?;
    let mut changed = 0usize;
    for (depot_id, hex) in keys {
        if *depot_id == 0 || !is_valid_hex_key(hex) {
            continue;
        }
        if merged.get(depot_id).map(String::as_str) != Some(hex.as_str()) {
            merged.insert(*depot_id, hex.clone());
            changed += 1;
        }
    }
    if changed == 0 {
        return Ok(0);
    }

    let body = serialize_store(&merged);
    state_io::write_atomic(path, body.as_bytes())?;
    crate::desk_log_info!(
        "library",
        "Persisted retired depot keys changed={} total={} path={}",
        changed,
        merged.len(),
        path.display()
    );
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrupt_store_is_quarantined_and_not_overwritten() {
        let dir = std::env::temp_dir().join(format!(
            "aether_retired_keys_corrupt_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp dir create");
        let path = dir.join("retired_depot_keys.json");
        fs::write(&path, "{broken json").expect("write corrupt fixture");

        let mut incoming = BTreeMap::new();
        incoming.insert(12345u32, "aabbccdd".to_string());

        let err = persist_retired_depot_keys_at(&path, &incoming)
            .expect_err("corrupt retired_depot_keys.json must fail instead of wiping keys");
        assert!(
            err.to_lowercase().contains("corrupt") || err.to_lowercase().contains("unreadable"),
            "unexpected error: {err}"
        );
        assert_eq!(
            fs::read_to_string(&path).expect("original corrupt file preserved"),
            "{broken json",
            "corrupt retired depot keys store must not be overwritten"
        );
        let has_corrupt_copy = fs::read_dir(&dir)
            .expect("read temp dir")
            .filter_map(Result::ok)
            .any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("retired_depot_keys.json.corrupt-")
            });
        assert!(has_corrupt_copy, "expected a .corrupt-<ts> forensic copy");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn extracts_multiline_addappid_and_ignores_comments() {
        let lua = r#"
            -- addappid(999, 1, "deadbeef")
            addappid(
                1001,
                1,
                "aabbccdd"
            ) -- inline comment
            addappid(1002, 0, '00112233')
        "#;
        let keys = extract_depot_keys_from_lua(lua);
        assert_eq!(keys.get(&1001).map(String::as_str), Some("aabbccdd"));
        assert_eq!(keys.get(&1002).map(String::as_str), Some("00112233"));
        assert!(!keys.contains_key(&999));
    }
}
