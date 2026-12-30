//! Conflicting third-party stplug-in script cleanup tests.
//!
//! Ensures AetherDesk removes known conflicting scripts (such as
//! `00_LetUpdate_override.lua`) case-insensitively while leaving legitimate
//! `<appid>.lua` files and directories untouched.

use crate::steam::compat::{cleanup_conflicting_plugin_scripts, is_conflicting_plugin_script};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

struct TempSteamRoot(PathBuf);

impl TempSteamRoot {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "aether-conflicting-scripts-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("config").join("stplug-in")).unwrap();
        Self(root)
    }

    fn plugin_dir(&self) -> PathBuf {
        self.0.join("config").join("stplug-in")
    }
}

impl Drop for TempSteamRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn matches_conflicting_script_names_case_insensitively() {
    assert!(is_conflicting_plugin_script("00_LetUpdate_override.lua"));
    assert!(is_conflicting_plugin_script("00_letupdate_override.lua"));
    assert!(is_conflicting_plugin_script("00_LETUPDATE_OVERRIDE.LUA"));
    assert!(!is_conflicting_plugin_script("3259780.lua"));
    assert!(!is_conflicting_plugin_script(
        "00_LetUpdate_override.lua.bak"
    ));
    assert!(!is_conflicting_plugin_script(""));
}

#[test]
fn cleanup_removes_conflicting_script_and_preserves_valid_lua() {
    let steam = TempSteamRoot::new();
    let plugin_dir = steam.plugin_dir();
    let conflict = plugin_dir.join("00_LetUpdate_override.lua");
    let valid = plugin_dir.join("3259780.lua");
    fs::write(&conflict, "setManifestid = function() end\n").unwrap();
    fs::write(&valid, "addappid(3259780)\n").unwrap();

    let report = cleanup_conflicting_plugin_scripts(&steam.0, "test");
    assert_eq!(report.removed, 1);
    assert_eq!(report.failed, 0);
    assert_eq!(report.removed_files, vec!["00_LetUpdate_override.lua"]);
    assert!(!conflict.exists());
    assert!(valid.is_file());
}

#[test]
fn cleanup_removes_readonly_conflicting_script() {
    let steam = TempSteamRoot::new();
    let conflict = steam.plugin_dir().join("00_LetUpdate_override.lua");
    fs::write(&conflict, "-- readonly\n").unwrap();
    let mut perms = fs::metadata(&conflict).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&conflict, perms).unwrap();

    let report = cleanup_conflicting_plugin_scripts(&steam.0, "test");
    assert_eq!(report.removed, 1);
    assert_eq!(report.failed, 0);
    assert!(!conflict.exists());
}

#[test]
fn cleanup_skips_directory_with_matching_name_and_missing_plugin_dir() {
    let steam = TempSteamRoot::new();
    let conflict_dir = steam.plugin_dir().join("00_LetUpdate_override.lua");
    fs::create_dir(&conflict_dir).unwrap();

    let report = cleanup_conflicting_plugin_scripts(&steam.0, "test");
    assert_eq!(report.removed, 0);
    assert_eq!(report.failed, 0);
    assert!(conflict_dir.is_dir());

    let missing_root = steam.0.join("nonexistent-steam");
    let empty_report = cleanup_conflicting_plugin_scripts(&missing_root, "test");
    assert_eq!(empty_report.removed, 0);
    assert_eq!(empty_report.failed, 0);
}
