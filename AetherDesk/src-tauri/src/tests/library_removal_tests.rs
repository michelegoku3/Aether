//! Removing a game's Lua from the Library is not an uninstall.
//!
//! The Lua is the DLL's ownership/depot trigger, while Steam's `appmanifest`
//! is what makes a game "installed". A legitimate owner who installed the Lua
//! to unlock DLC must be able to delete it and go back to the base game, so an
//! installed app is exactly the case this action exists for. The only state
//! that still refuses is Steam actively writing the appmanifest: the file is
//! being replaced and the removal would race it.

use crate::core::backup::GameBackup;
use crate::core::library_removal::remove_lua_from_library_with_state_path;
use std::fs;
use std::path::{Path, PathBuf};

fn steam_root() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("temp steam root");
    fs::create_dir_all(dir.path().join("config").join("stplug-in")).expect("stplug-in");
    fs::create_dir_all(dir.path().join("steamapps").join("common")).expect("steamapps/common");
    fs::write(dir.path().join("steam.exe"), b"").expect("steam.exe");
    dir
}

fn data_root() -> tempfile::TempDir {
    tempfile::tempdir().expect("temp AetherData root")
}

fn plugin_dir(root: &Path) -> std::path::PathBuf {
    root.join("config").join("stplug-in")
}

fn write_lua(root: &Path, app_id: u32, body: &str) {
    fs::write(plugin_dir(root).join(format!("{app_id}.lua")), body).expect("write lua");
}

fn write_acf(root: &Path, app_id: u32, state_flags: &str) {
    let body = format!(
        "\"AppState\"\n{{\n\t\"appid\"\t\t\"{app_id}\"\n\t\"name\"\t\t\"Game {app_id}\"\n\t\"StateFlags\"\t\t\"{state_flags}\"\n\t\"installdir\"\t\t\"Game {app_id}\"\n\t\"buildid\"\t\t\"1\"\n}}\n"
    );
    fs::write(
        root.join("steamapps")
            .join(format!("appmanifest_{app_id}.acf")),
        body,
    )
    .expect("write acf");
}

fn retired_keys_path(data: &Path) -> PathBuf {
    data.join("state").join("retired_depot_keys.json")
}

fn remove(
    steam: &tempfile::TempDir,
    data: &tempfile::TempDir,
    app_id: u32,
) -> Result<crate::core::library_removal::LuaRemovalReport, String> {
    let backup = GameBackup::for_tests(data.path().to_path_buf());
    remove_lua_from_library_with_state_path(
        &steam.path().display().to_string(),
        app_id,
        Some(&backup),
        &retired_keys_path(data.path()),
    )
}

#[test]
fn removes_the_lua_of_a_fully_installed_game_and_archives_it() {
    let steam = steam_root();
    let data = data_root();
    write_lua(steam.path(), 730, "-- Counter-Strike 2\n");
    // 0x4: Steam's "Fully Installed" bit.
    write_acf(steam.path(), 730, "4");

    let report = remove(&steam, &data, 730).expect("an installed game can be removed");

    assert!(report.lua_removed);
    assert!(report.archived, "the deleted Lua must stay restorable");
    assert!(!plugin_dir(steam.path()).join("730.lua").exists());
    let backup = GameBackup::for_tests(data.path().to_path_buf());
    assert!(backup.has_lua_version(730, b"-- Counter-Strike 2\n"));
}

#[test]
fn refuses_while_steam_is_still_writing_the_game() {
    let steam = steam_root();
    let data = data_root();
    write_lua(steam.path(), 700, "-- Game 700\n");
    // 0x402: Update Required + Update Started, Steam is writing.
    write_acf(steam.path(), 700, "1026");

    let error = remove(&steam, &data, 700).expect_err("a running update must not lose its Lua");

    assert!(error.contains("still writing"), "unexpected error: {error}");
    assert!(plugin_dir(steam.path()).join("700.lua").exists());
}

#[test]
fn a_paused_update_still_allows_removal() {
    let steam = steam_root();
    let data = data_root();
    write_lua(steam.path(), 701, "-- Game 701\n");
    // 0x202: Update Required + Update Paused, the content is already complete.
    write_acf(steam.path(), 701, "514");

    let report = remove(&steam, &data, 701).expect("a paused update is not a write");

    assert!(report.lua_removed);
}

#[test]
fn removes_the_stale_lua_bak_with_the_lua() {
    let steam = steam_root();
    let data = data_root();
    write_lua(steam.path(), 702, "-- Game 702\n");
    fs::write(
        plugin_dir(steam.path()).join("702.lua.bak"),
        b"-- old copy\n",
    )
    .expect("write bak");

    let report = remove(&steam, &data, 702).expect("remove");

    assert!(report.lua_removed);
    assert!(report.backup_removed);
    assert!(!plugin_dir(steam.path()).join("702.lua.bak").exists());
}

#[test]
fn a_missing_lua_is_reported_not_an_error() {
    let steam = steam_root();
    let data = data_root();

    let report = remove(&steam, &data, 703).expect("an absent Lua is not a failure");

    assert!(!report.lua_removed);
    assert!(!report.archived);
    assert!(!report.backup_removed);
}

#[test]
fn removes_installed_game_lua_persists_retired_keys_and_restores_missing_manifests() {
    let steam = steam_root();
    let data = data_root();
    let key_a = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let key_b = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
    let lua_body = format!(
        "addappid(250900)\naddappid(250905, 1, \"{key_a}\")\naddappid(250908, 1, '{key_b}')\n-- addappid(250999, 1, \"{key_a}\")\n"
    );
    write_lua(steam.path(), 250900, &lua_body);

    let acf = "\"AppState\"\n{\n\t\"appid\"\t\t\"250900\"\n\t\"name\"\t\t\"Isaac\"\n\t\"StateFlags\"\t\t\"4\"\n\t\"installdir\"\t\t\"Isaac\"\n\t\"buildid\"\t\t\"1\"\n\t\"InstalledDepots\"\n\t{\n\t\t\"250905\"\n\t\t{\n\t\t\t\"manifest\"\t\t\"1709017229885880564\"\n\t\t\t\"size\"\t\t\"100\"\n\t\t}\n\t}\n}\n";
    fs::write(
        steam
            .path()
            .join("steamapps")
            .join("appmanifest_250900.acf"),
        acf,
    )
    .expect("write acf");

    let backup = GameBackup::for_tests(data.path().to_path_buf());
    assert!(backup.backup_manifest_bytes("250905_1709017229885880564.manifest", b"manifest-bytes"));

    let report = remove(&steam, &data, 250900).expect("remove installed game");

    assert!(report.lua_removed);
    assert_eq!(report.retired_keys_persisted, 2);
    assert_eq!(report.manifests_restored, 1);

    let restored = steam
        .path()
        .join("depotcache")
        .join("250905_1709017229885880564.manifest");
    assert_eq!(
        fs::read(&restored).expect("restored manifest"),
        b"manifest-bytes"
    );

    let stored: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(retired_keys_path(data.path())).expect("json"))
            .expect("parse json");
    assert_eq!(stored["version"], 1);
    assert_eq!(stored["keys"]["250905"], key_a);
    assert_eq!(stored["keys"]["250908"], key_b);
    assert!(stored["keys"].get("250900").is_none());
    assert!(stored["keys"].get("250999").is_none());
}

#[test]
fn removes_uninstalled_game_lua_without_persisting_retired_keys() {
    let steam = steam_root();
    let data = data_root();
    let key_a = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    write_lua(
        steam.path(),
        250900,
        &format!("addappid(250905, 1, \"{key_a}\")\n"),
    );

    let report = remove(&steam, &data, 250900).expect("remove uninstalled game");

    assert!(report.lua_removed);
    assert_eq!(report.retired_keys_persisted, 0);
    assert_eq!(report.manifests_restored, 0);
    assert!(!retired_keys_path(data.path()).exists());
}

#[test]
fn persisting_retired_keys_merges_with_existing_store() {
    let steam = steam_root();
    let data = data_root();
    let key_a = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let key_existing = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let store_path = retired_keys_path(data.path());
    fs::create_dir_all(store_path.parent().unwrap()).expect("state dir");
    fs::write(
        &store_path,
        format!("{{\"version\":1,\"keys\":{{\"999001\":\"{key_existing}\"}}}}"),
    )
    .expect("seed store");

    write_lua(
        steam.path(),
        250900,
        &format!("addappid(250905, 1, \"{key_a}\")\n"),
    );
    write_acf(steam.path(), 250900, "4");

    let report = remove(&steam, &data, 250900).expect("remove");
    assert_eq!(report.retired_keys_persisted, 1);

    let stored: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&store_path).expect("json")).expect("parse json");
    assert_eq!(stored["keys"]["999001"], key_existing);
    assert_eq!(stored["keys"]["250905"], key_a);
}
