#![allow(clippy::too_many_lines)] // integration test fixtures

use super::*;
use crate::achievements::kv1::{parse_binary, serialize_binary, KvDict, KvDocument, KvValue};
use crate::achievements::state::{
    backup_user_bin_path, backup_user_json_path, parse_backup_json, parse_user_stats_bin,
    steam_user_bin_path,
};
use tempfile::TempDir;

fn kv_dict(entries: Vec<(&str, KvValue)>) -> KvValue {
    KvValue::Dict(KvDict {
        entries: entries
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    })
}

fn write_test_schema(steam_root: &Path, app_id: u32) {
    let doc = KvDocument {
        root: KvDict {
            entries: vec![(
                app_id.to_string(),
                kv_dict(vec![
                    (
                        "stats",
                        kv_dict(vec![
                            (
                                "0",
                                kv_dict(vec![
                                    ("type", KvValue::Str("ACHIEVEMENTS".to_string())),
                                    (
                                        "bits",
                                        kv_dict(vec![
                                            (
                                                "0",
                                                kv_dict(vec![
                                                    ("name", KvValue::Str("ACH_ONE".to_string())),
                                                    (
                                                        "display",
                                                        kv_dict(vec![
                                                            (
                                                                "name",
                                                                kv_dict(vec![(
                                                                    "english",
                                                                    KvValue::Str("One".to_string()),
                                                                )]),
                                                            ),
                                                            (
                                                                "desc",
                                                                kv_dict(vec![(
                                                                    "english",
                                                                    KvValue::Str(
                                                                        "First".to_string(),
                                                                    ),
                                                                )]),
                                                            ),
                                                            ("hidden", KvValue::Int32(0)),
                                                            (
                                                                "icon",
                                                                KvValue::Str("one.jpg".to_string()),
                                                            ),
                                                            (
                                                                "icon_gray",
                                                                KvValue::Str(
                                                                    "one_g.jpg".to_string(),
                                                                ),
                                                            ),
                                                        ]),
                                                    ),
                                                ]),
                                            ),
                                            (
                                                "1",
                                                kv_dict(vec![
                                                    ("name", KvValue::Str("ACH_TWO".to_string())),
                                                    (
                                                        "display",
                                                        kv_dict(vec![
                                                            (
                                                                "name",
                                                                kv_dict(vec![(
                                                                    "english",
                                                                    KvValue::Str("Two".to_string()),
                                                                )]),
                                                            ),
                                                            ("hidden", KvValue::Int32(1)),
                                                        ]),
                                                    ),
                                                ]),
                                            ),
                                        ]),
                                    ),
                                ]),
                            ),
                            (
                                "5",
                                kv_dict(vec![
                                    ("name", KvValue::Str("KILLS".to_string())),
                                    ("type", KvValue::Str("FLOAT".to_string())),
                                ]),
                            ),
                        ]),
                    ),
                    ("version", KvValue::Int32(3)),
                    ("gamename", KvValue::Str("Demo Game".to_string())),
                ]),
            )],
        },
        has_outer_end: true,
    };
    let path = crate::achievements::schema::steam_schema_path(steam_root, app_id);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serialize_binary(&doc)).unwrap();
}

fn write_loginusers(steam_root: &Path, account_id: u32) {
    let steam64 = crate::steam::loginusers::STEAM_ID64_INDIVIDUAL_BASE + u64::from(account_id);
    let cfg = steam_root.join("config");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(
        cfg.join("loginusers.vdf"),
        format!(
            "\"users\"\n{{\n\t\"{steam64}\"\n\t{{\n\t\t\"AccountName\"\t\t\"player1\"\n\t\t\"PersonaName\"\t\t\"Player One\"\n\t\t\"MostRecent\"\t\t\"1\"\n\t}}\n}}\n"
        ),
    )
    .unwrap();
}

fn make_existing_bin(data_mask: i32, pending_mask: i32, times: Vec<(&str, i32)>) -> Vec<u8> {
    let doc = KvDocument {
        root: KvDict {
            entries: vec![(
                "cache".to_string(),
                KvValue::Dict(KvDict {
                    entries: vec![
                        ("crc".to_string(), KvValue::Int32(42)),
                        ("PendingChanges".to_string(), KvValue::Int32(0)),
                        (
                            "0".to_string(),
                            kv_dict(vec![
                                ("data", KvValue::Int32(data_mask)),
                                ("pendingbits", KvValue::Int32(pending_mask)),
                                ("state", KvValue::Int32(2)),
                                (
                                    "AchievementTimes",
                                    kv_dict(
                                        times
                                            .into_iter()
                                            .map(|(k, v)| (k, KvValue::Int32(v)))
                                            .collect(),
                                    ),
                                ),
                            ]),
                        ),
                        (
                            "5".to_string(),
                            kv_dict(vec![("data", KvValue::Float32(42.5))]),
                        ),
                    ],
                }),
            )],
        },
        has_outer_end: true,
    };
    serialize_binary(&doc)
}

#[allow(clippy::unnecessary_wraps)]
fn noop_gate(_steam: &Path, _allow: bool) -> Result<(), String> {
    Ok(())
}

fn refuse_gate(_steam: &Path, allow: bool) -> Result<(), String> {
    if allow {
        Ok(())
    } else {
        Err(STEAM_RUNNING_ACHIEVEMENTS_ERROR.to_string())
    }
}

#[test]
fn unlock_preserves_unrelated_stat_buckets_and_writes_all_three_targets() {
    let tmp = TempDir::new().unwrap();
    let steam = tmp.path().join("steam");
    let data = tmp.path().join("AetherData");
    let acct = 920691037u32;
    let app = 2124490u32;

    write_test_schema(&steam, app);
    write_loginusers(&steam, acct);
    std::fs::create_dir_all(steam.join("config").join("stplug-in")).unwrap();
    std::fs::write(
        steam
            .join("config")
            .join("stplug-in")
            .join(format!("{app}.lua")),
        "addappid(2124490)\n",
    )
    .unwrap();

    let steam_bin = steam_user_bin_path(&steam, acct, app);
    std::fs::create_dir_all(steam_bin.parent().unwrap()).unwrap();
    std::fs::write(&steam_bin, make_existing_bin(0, 0, vec![])).unwrap();

    let report = commit_achievement_changes_blocking(
        &steam,
        &data,
        app,
        acct,
        &[AchievementChange {
            id: 1,
            unlocked: true,
            unlock_time: Some(1_760_000_111),
        }],
        false,
        1_760_000_999,
        noop_gate,
    )
    .expect("commit should succeed");

    assert_eq!(report.unlocked_after, 1);
    assert_eq!(report.applied_unlocks, 1);
    assert!(report.lua_managed);

    let steam_parsed =
        parse_user_stats_bin(&std::fs::read(&steam_bin).unwrap(), &BTreeSet::from([0])).unwrap();
    let backup_parsed = parse_user_stats_bin(
        &std::fs::read(backup_user_bin_path(&data, acct, app)).unwrap(),
        &BTreeSet::from([0]),
    )
    .unwrap();
    assert_eq!(steam_parsed.unlocked.get(&1), Some(&1_760_000_111));
    assert_eq!(backup_parsed.unlocked, steam_parsed.unlocked);
    // Float stat bucket 5 must be untouched!
    assert_eq!(steam_parsed.stat_values.get(&5), Some(&42.5));

    let parsed_json = parse_backup_json(
        &std::fs::read_to_string(backup_user_json_path(&data, acct, app)).unwrap(),
    )
    .unwrap();
    assert_eq!(parsed_json.unlocks.get(&1), Some(&1_760_000_111));
}

#[test]
fn relock_clears_data_pendingbits_times_and_both_backup_files() {
    let tmp = TempDir::new().unwrap();
    let steam = tmp.path().join("steam");
    let data = tmp.path().join("AetherData");
    let acct = 99u32;
    let app = 2124490u32;

    write_test_schema(&steam, app);
    write_loginusers(&steam, acct);

    let initial_bin = make_existing_bin(0b11, 0b10, vec![("0", 100), ("1", 200)]);
    let sb = steam_user_bin_path(&steam, acct, app);
    let bb = backup_user_bin_path(&data, acct, app);
    let bj = backup_user_json_path(&data, acct, app);
    std::fs::create_dir_all(sb.parent().unwrap()).unwrap();
    std::fs::create_dir_all(bb.parent().unwrap()).unwrap();
    std::fs::write(&sb, &initial_bin).unwrap();
    std::fs::write(&bb, &initial_bin).unwrap();
    std::fs::write(
        &bj,
        r#"{"_format":"aether-achievement-mirror-v1","appid":2124490,"account_id":99,"achievements":[{"id":0,"unlock_time":100},{"id":1,"unlock_time":200}],"stats":[]}"#,
    )
    .unwrap();

    let report = commit_achievement_changes_blocking(
        &steam,
        &data,
        app,
        acct,
        &[AchievementChange {
            id: 1,
            unlocked: false,
            unlock_time: None,
        }],
        false,
        999,
        noop_gate,
    )
    .expect("relock commit should succeed");

    assert_eq!(report.unlocked_after, 1);
    assert_eq!(report.applied_relocks, 1);

    // Verify data AND pendingbits AND AchievementTimes no longer contain bit 1
    let doc = parse_binary(&std::fs::read(&sb).unwrap()).unwrap();
    let b0 = doc.root.get_dict("cache").unwrap().get_dict("0").unwrap();
    assert_eq!(b0.get("data"), Some(&KvValue::Int32(0b01)));
    assert_eq!(b0.get("pendingbits"), Some(&KvValue::Int32(0b00)));
    assert_eq!(b0.get_dict("AchievementTimes").unwrap().get("1"), None);

    // Backup bin & json must also drop achievement 1 so AetherDLL's monotone guard won't revert it!
    let backup_parsed =
        parse_user_stats_bin(&std::fs::read(&bb).unwrap(), &BTreeSet::from([0])).unwrap();
    assert_eq!(backup_parsed.unlocked.len(), 1);
    assert!(backup_parsed.unlocked.contains_key(&0));
    assert!(!backup_parsed.unlocked.contains_key(&1));

    let parsed_json = parse_backup_json(&std::fs::read_to_string(&bj).unwrap()).unwrap();
    assert_eq!(parsed_json.unlocks.len(), 1);
    assert!(!parsed_json.unlocks.contains_key(&1));
}

#[test]
fn cold_creates_all_three_files_when_user_cache_never_existed() {
    let tmp = TempDir::new().unwrap();
    let steam = tmp.path().join("steam");
    let data = tmp.path().join("AetherData");
    let acct = 55u32;
    let app = 2124490u32;

    write_test_schema(&steam, app);
    write_loginusers(&steam, acct);

    let report = commit_achievement_changes_blocking(
        &steam,
        &data,
        app,
        acct,
        &[AchievementChange {
            id: 0,
            unlocked: true,
            unlock_time: None,
        }],
        false,
        1_760_123_456,
        noop_gate,
    )
    .expect("cold commit should succeed");

    assert_eq!(report.unlocked_after, 1);
    assert!(steam_user_bin_path(&steam, acct, app).is_file());
    assert!(backup_user_bin_path(&data, acct, app).is_file());
    assert!(backup_user_json_path(&data, acct, app).is_file());
}

#[test]
fn refuses_commit_when_steam_is_running_without_kill_consent() {
    let tmp = TempDir::new().unwrap();
    let steam = tmp.path().join("steam");
    let data = tmp.path().join("AetherData");
    write_test_schema(&steam, 2124490);
    write_loginusers(&steam, 77);

    let err = commit_achievement_changes_blocking(
        &steam,
        &data,
        2124490,
        77,
        &[AchievementChange {
            id: 0,
            unlocked: true,
            unlock_time: None,
        }],
        false,
        500,
        refuse_gate,
    )
    .expect_err("must refuse when Steam running without consent");
    assert!(err.starts_with("STEAM_RUNNING:"));
}

#[test]
fn inspect_reports_lua_managed_state_and_icons() {
    let tmp = TempDir::new().unwrap();
    let steam = tmp.path().join("steam");
    let data = tmp.path().join("AetherData");
    write_test_schema(&steam, 2124490);
    write_loginusers(&steam, 77);

    assert!(now_unix_seconds() > 0);
    let snap = inspect_game_achievements(&steam, &data, 2124490, None).unwrap();
    assert!(!snap.lua_managed);
    assert_eq!(snap.account_id, 77);
    assert_eq!(snap.total_count, 2);
    assert_eq!(
        snap.achievements[0].icon_urls,
        vec![
            "https://shared.fastly.steamstatic.com/community_assets/images/apps/2124490/one.jpg",
            "https://shared.akamai.steamstatic.com/community_assets/images/apps/2124490/one.jpg",
            "https://cdn.fastly.steamstatic.com/steamcommunity/public/images/apps/2124490/one.jpg",
        ]
    );
}

#[test]
fn rolls_back_backup_files_if_steam_cache_write_fails() {
    let tmp = TempDir::new().unwrap();
    let steam = tmp.path().join("steam");
    let data = tmp.path().join("AetherData");
    let acct = 88u32;
    let app = 2124490u32;
    write_test_schema(&steam, app);
    write_loginusers(&steam, acct);

    let sb = steam_user_bin_path(&steam, acct, app);
    let bb = backup_user_bin_path(&data, acct, app);
    let bj = backup_user_json_path(&data, acct, app);
    std::fs::create_dir_all(sb.parent().unwrap()).unwrap();
    std::fs::create_dir_all(bb.parent().unwrap()).unwrap();
    let orig_bin = make_existing_bin(0, 0, vec![]);
    let orig_json = "{\"original\":true}\n";
    std::fs::write(&sb, &orig_bin).unwrap();
    std::fs::write(&bb, &orig_bin).unwrap();
    std::fs::write(&bj, orig_json).unwrap();

    let ctx = CommitContext {
        steam_root: &steam,
        data_root: &data,
        app_id: app,
        account_id: acct,
        changes: &[AchievementChange {
            id: 0,
            unlocked: true,
            unlock_time: Some(12345),
        }],
        allow_steam_kill: false,
        now_unix: 12345,
        steam_gate_fn: noop_gate,
    };
    let err = commit_achievement_changes_with_writer(&ctx, |path, bytes| {
        if path == sb {
            Err("simulated steam bin write error".to_string())
        } else {
            write_atomic(path, bytes)
        }
    })
    .expect_err("must fail when Steam bin write fails");
    assert!(err.contains("simulated steam bin write error"));
    assert_eq!(std::fs::read(&sb).unwrap(), orig_bin);
    assert_eq!(std::fs::read(&bb).unwrap(), orig_bin);
    assert_eq!(std::fs::read_to_string(&bj).unwrap(), orig_json);
}

fn write_progress_schema(steam_root: &Path, app_id: u32) {
    let doc = KvDocument {
        root: KvDict {
            entries: vec![(
                app_id.to_string(),
                kv_dict(vec![
                    (
                        "stats",
                        kv_dict(vec![
                            (
                                "0",
                                kv_dict(vec![
                                    ("type", KvValue::Str("ACHIEVEMENTS".to_string())),
                                    (
                                        "bits",
                                        kv_dict(vec![
                                            (
                                                "0",
                                                kv_dict(vec![
                                                    ("name", KvValue::Str("ACH_INT".to_string())),
                                                    (
                                                        "progress",
                                                        kv_dict(vec![
                                                            (
                                                                "min_val",
                                                                KvValue::Str("0".to_string()),
                                                            ),
                                                            (
                                                                "max_val",
                                                                KvValue::Str("17".to_string()),
                                                            ),
                                                            (
                                                                "value",
                                                                kv_dict(vec![
                                                                    (
                                                                        "operation",
                                                                        KvValue::Str(
                                                                            "statvalue".to_string(),
                                                                        ),
                                                                    ),
                                                                    (
                                                                        "operand1",
                                                                        KvValue::Str(
                                                                            "LESSONS".to_string(),
                                                                        ),
                                                                    ),
                                                                ]),
                                                            ),
                                                        ]),
                                                    ),
                                                ]),
                                            ),
                                            (
                                                "1",
                                                kv_dict(vec![
                                                    ("name", KvValue::Str("ACH_FLT".to_string())),
                                                    (
                                                        "progress",
                                                        kv_dict(vec![
                                                            (
                                                                "min_val",
                                                                KvValue::Str("0".to_string()),
                                                            ),
                                                            (
                                                                "max_val",
                                                                KvValue::Str("100".to_string()),
                                                            ),
                                                            (
                                                                "value",
                                                                kv_dict(vec![
                                                                    (
                                                                        "operation",
                                                                        KvValue::Str(
                                                                            "statvalue".to_string(),
                                                                        ),
                                                                    ),
                                                                    (
                                                                        "operand1",
                                                                        KvValue::Str(
                                                                            "DIST".to_string(),
                                                                        ),
                                                                    ),
                                                                ]),
                                                            ),
                                                        ]),
                                                    ),
                                                ]),
                                            ),
                                            (
                                                "2",
                                                kv_dict(vec![
                                                    ("name", KvValue::Str("ACH_HIGH".to_string())),
                                                    (
                                                        "progress",
                                                        kv_dict(vec![
                                                            (
                                                                "min_val",
                                                                KvValue::Str("0".to_string()),
                                                            ),
                                                            (
                                                                "max_val",
                                                                KvValue::Str("50".to_string()),
                                                            ),
                                                            (
                                                                "value",
                                                                kv_dict(vec![
                                                                    (
                                                                        "operation",
                                                                        KvValue::Str(
                                                                            "statvalue".to_string(),
                                                                        ),
                                                                    ),
                                                                    (
                                                                        "operand1",
                                                                        KvValue::Str(
                                                                            "WINS".to_string(),
                                                                        ),
                                                                    ),
                                                                ]),
                                                            ),
                                                        ]),
                                                    ),
                                                ]),
                                            ),
                                            (
                                                "3",
                                                kv_dict(vec![
                                                    (
                                                        "name",
                                                        KvValue::Str("ACH_COLD_FLT".to_string()),
                                                    ),
                                                    (
                                                        "progress",
                                                        kv_dict(vec![
                                                            (
                                                                "min_val",
                                                                KvValue::Str("0".to_string()),
                                                            ),
                                                            (
                                                                "max_val",
                                                                KvValue::Str("25.5".to_string()),
                                                            ),
                                                            (
                                                                "value",
                                                                kv_dict(vec![
                                                                    (
                                                                        "operation",
                                                                        KvValue::Str(
                                                                            "statvalue".to_string(),
                                                                        ),
                                                                    ),
                                                                    (
                                                                        "operand1",
                                                                        KvValue::Str(
                                                                            "HOURS".to_string(),
                                                                        ),
                                                                    ),
                                                                ]),
                                                            ),
                                                        ]),
                                                    ),
                                                ]),
                                            ),
                                            (
                                                "4",
                                                kv_dict(vec![
                                                    (
                                                        "name",
                                                        KvValue::Str("ACH_TIER_1".to_string()),
                                                    ),
                                                    (
                                                        "progress",
                                                        kv_dict(vec![
                                                            (
                                                                "min_val",
                                                                KvValue::Str("0".to_string()),
                                                            ),
                                                            (
                                                                "max_val",
                                                                KvValue::Str("1000".to_string()),
                                                            ),
                                                            (
                                                                "value",
                                                                kv_dict(vec![
                                                                    (
                                                                        "operation",
                                                                        KvValue::Str(
                                                                            "statvalue".to_string(),
                                                                        ),
                                                                    ),
                                                                    (
                                                                        "operand1",
                                                                        KvValue::Str(
                                                                            "COINS".to_string(),
                                                                        ),
                                                                    ),
                                                                ]),
                                                            ),
                                                        ]),
                                                    ),
                                                ]),
                                            ),
                                            (
                                                "5",
                                                kv_dict(vec![
                                                    (
                                                        "name",
                                                        KvValue::Str("ACH_TIER_2".to_string()),
                                                    ),
                                                    (
                                                        "progress",
                                                        kv_dict(vec![
                                                            (
                                                                "min_val",
                                                                KvValue::Str("0".to_string()),
                                                            ),
                                                            (
                                                                "max_val",
                                                                KvValue::Str("100000".to_string()),
                                                            ),
                                                            (
                                                                "value",
                                                                kv_dict(vec![
                                                                    (
                                                                        "operation",
                                                                        KvValue::Str(
                                                                            "statvalue".to_string(),
                                                                        ),
                                                                    ),
                                                                    (
                                                                        "operand1",
                                                                        KvValue::Str(
                                                                            "COINS".to_string(),
                                                                        ),
                                                                    ),
                                                                ]),
                                                            ),
                                                        ]),
                                                    ),
                                                ]),
                                            ),
                                        ]),
                                    ),
                                ]),
                            ),
                            (
                                "9",
                                kv_dict(vec![
                                    ("name", KvValue::Str("LESSONS".to_string())),
                                    ("type", KvValue::Str("INT".to_string())),
                                ]),
                            ),
                            (
                                "10",
                                kv_dict(vec![
                                    ("name", KvValue::Str("DIST".to_string())),
                                    ("type", KvValue::Str("FLOAT".to_string())),
                                ]),
                            ),
                            (
                                "11",
                                kv_dict(vec![
                                    ("name", KvValue::Str("WINS".to_string())),
                                    ("type", KvValue::Str("INT".to_string())),
                                ]),
                            ),
                            (
                                "12",
                                kv_dict(vec![
                                    ("name", KvValue::Str("HOURS".to_string())),
                                    ("type", KvValue::Str("FLOAT".to_string())),
                                ]),
                            ),
                            (
                                "13",
                                kv_dict(vec![
                                    ("name", KvValue::Str("COINS".to_string())),
                                    ("type", KvValue::Str("INT".to_string())),
                                ]),
                            ),
                        ]),
                    ),
                    ("version", KvValue::Int32(1)),
                ]),
            )],
        },
        has_outer_end: true,
    };
    let path = crate::achievements::schema::steam_schema_path(steam_root, app_id);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serialize_binary(&doc)).unwrap();
}

#[test]
fn unlock_maxes_linked_int_and_float_progress_stats_and_preserves_higher() {
    let tmp = TempDir::new().unwrap();
    let steam = tmp.path().join("steam");
    let data = tmp.path().join("AetherData");
    let acct = 101u32;
    let app = 383980u32;
    write_progress_schema(&steam, app);
    write_loginusers(&steam, acct);

    let initial = KvDocument {
        root: KvDict {
            entries: vec![(
                "cache".to_string(),
                kv_dict(vec![
                    ("crc", KvValue::Int32(1)),
                    ("PendingChanges", KvValue::Int32(0)),
                    ("9", kv_dict(vec![("data", KvValue::Int32(3))])),
                    ("10", kv_dict(vec![("data", KvValue::Float32(12.5))])),
                    ("11", kv_dict(vec![("data", KvValue::Int32(75))])),
                ]),
            )],
        },
        has_outer_end: true,
    };
    let sb = steam_user_bin_path(&steam, acct, app);
    std::fs::create_dir_all(sb.parent().unwrap()).unwrap();
    std::fs::write(&sb, serialize_binary(&initial)).unwrap();

    commit_achievement_changes_blocking(
        &steam,
        &data,
        app,
        acct,
        &[
            AchievementChange {
                id: 0,
                unlocked: true,
                unlock_time: None,
            },
            AchievementChange {
                id: 1,
                unlocked: true,
                unlock_time: None,
            },
            AchievementChange {
                id: 2,
                unlocked: true,
                unlock_time: None,
            },
            AchievementChange {
                id: 3,
                unlocked: true,
                unlock_time: None,
            },
        ],
        false,
        1_760_000_000,
        noop_gate,
    )
    .expect("unlock with progress stats must succeed");

    for bin_path in [&sb, &backup_user_bin_path(&data, acct, app)] {
        let doc = parse_binary(&std::fs::read(bin_path).unwrap()).unwrap();
        let cache = doc.root.get_dict("cache").unwrap();
        assert_eq!(
            cache.get_dict("9").unwrap().get("data"),
            Some(&KvValue::Int32(17))
        );
        assert_eq!(
            cache.get_dict("10").unwrap().get("data"),
            Some(&KvValue::Float32(100.0))
        );
        assert_eq!(
            cache.get_dict("11").unwrap().get("data"),
            Some(&KvValue::Int32(75))
        );
        assert_eq!(
            cache.get_dict("12").unwrap().get("data"),
            Some(&KvValue::Float32(25.5))
        );
    }

    let snap = inspect_game_achievements(&steam, &data, app, Some(acct)).unwrap();
    assert_eq!(
        snap.achievements[0].progress.as_ref().unwrap().current,
        17.0
    );
    assert_eq!(
        snap.achievements[1].progress.as_ref().unwrap().current,
        100.0
    );
    assert_eq!(
        snap.achievements[2].progress.as_ref().unwrap().current,
        75.0
    );
    assert_eq!(
        snap.achievements[3].progress.as_ref().unwrap().current,
        25.5
    );
}

#[test]
fn tiered_progress_stats_take_highest_unlocked_and_clamp_cleanly_on_relock() {
    let tmp = TempDir::new().unwrap();
    let steam = tmp.path().join("steam");
    let data = tmp.path().join("AetherData");
    let acct = 202u32;
    let app = 383980u32;
    write_progress_schema(&steam, app);
    write_loginusers(&steam, acct);

    // Unlock Tier 2 (100000) and Tier 1 (1000) in reverse order.
    commit_achievement_changes_blocking(
        &steam,
        &data,
        app,
        acct,
        &[
            AchievementChange {
                id: 5,
                unlocked: true,
                unlock_time: None,
            },
            AchievementChange {
                id: 4,
                unlocked: true,
                unlock_time: None,
            },
        ],
        false,
        1_760_000_000,
        noop_gate,
    )
    .expect("tiered unlock must succeed");

    let sb = steam_user_bin_path(&steam, acct, app);
    let doc = parse_binary(&std::fs::read(&sb).unwrap()).unwrap();
    assert_eq!(
        doc.root
            .get_dict("cache")
            .unwrap()
            .get_dict("13")
            .unwrap()
            .get("data"),
        Some(&KvValue::Int32(100_000))
    );

    // Relock Tier 2 while Tier 1 remains unlocked -> clamp to Tier 1 max (1000).
    commit_achievement_changes_blocking(
        &steam,
        &data,
        app,
        acct,
        &[AchievementChange {
            id: 5,
            unlocked: false,
            unlock_time: None,
        }],
        false,
        1_760_000_100,
        noop_gate,
    )
    .expect("tier 2 relock must succeed");

    let doc = parse_binary(&std::fs::read(&sb).unwrap()).unwrap();
    assert_eq!(
        doc.root
            .get_dict("cache")
            .unwrap()
            .get_dict("13")
            .unwrap()
            .get("data"),
        Some(&KvValue::Int32(1_000))
    );

    // Relock Tier 1 too -> reset to min_val (0).
    commit_achievement_changes_blocking(
        &steam,
        &data,
        app,
        acct,
        &[AchievementChange {
            id: 4,
            unlocked: false,
            unlock_time: None,
        }],
        false,
        1_760_000_200,
        noop_gate,
    )
    .expect("tier 1 relock must succeed");

    let doc = parse_binary(&std::fs::read(&sb).unwrap()).unwrap();
    assert_eq!(
        doc.root
            .get_dict("cache")
            .unwrap()
            .get_dict("13")
            .unwrap()
            .get("data"),
        Some(&KvValue::Int32(0))
    );
}

#[test]
fn build_mirror_json_emits_integer_steamid64_and_round_trips() {
    let unlocked = BTreeMap::from([(0, 1_700_000_000), (33, 0)]);
    let stats = BTreeMap::from([(12, 42)]);
    let raw = build_mirror_json(2124490, 99, &unlocked, &stats, 1_700_000_500);
    assert!(raw.ends_with('\n'));

    let val: serde_json::Value = serde_json::from_str(&raw).expect("valid mirror JSON");
    assert_eq!(val["_format"], "aether-achievement-mirror-v1");
    assert_eq!(val["appid"], 2124490);
    assert_eq!(val["account_id"], 99);
    assert_eq!(
        val["steamid64"].as_u64(),
        Some(crate::steam::loginusers::STEAM_ID64_INDIVIDUAL_BASE + 99)
    );
    assert_eq!(val["updated"], "unix:1700000500");
    assert_eq!(val["updated_unix"], 1_700_000_500);
    assert_eq!(val["achievements"][0]["id"], 0);
    assert_eq!(val["achievements"][0]["unlocked_at"], "unix:1700000000");
    assert_eq!(val["achievements"][1]["bucket"], 1);
    assert_eq!(val["achievements"][1]["bit"], 1);
    assert_eq!(val["achievements"][1]["unlocked_at"], "unknown");
    assert_eq!(val["stats"][0]["sid"], 12);
    assert_eq!(val["stats"][0]["value"], 42);

    let parsed = parse_backup_json(&raw).expect("round-trips via parse_backup_json");
    assert_eq!(parsed.unlocks, unlocked);
    assert_eq!(parsed.stats, stats);
}

#[test]
fn resolve_accounts_selects_most_recent_vdf_account_from_single_read() {
    let temp = TempDir::new().unwrap();
    let steam = temp.path().join("steam");
    let data = temp.path().join("data");
    std::fs::create_dir_all(steam.join("config")).unwrap();
    let id1 = crate::steam::loginusers::STEAM_ID64_INDIVIDUAL_BASE + 101;
    let id2 = crate::steam::loginusers::STEAM_ID64_INDIVIDUAL_BASE + 202;
    let vdf = format!(
        "\"users\"\n{{\n\t\"{id1}\"\n\t{{\n\t\t\"AccountName\"\t\t\"first\"\n\t\t\"PersonaName\"\t\t\"First\"\n\t\t\"MostRecent\"\t\t\"0\"\n\t}}\n\t\"{id2}\"\n\t{{\n\t\t\"AccountName\"\t\t\"second\"\n\t\t\"PersonaName\"\t\t\"Second\"\n\t\t\"MostRecent\"\t\t\"1\"\n\t}}\n}}\n"
    );
    std::fs::write(steam.join("config").join("loginusers.vdf"), vdf).unwrap();

    // Registry user outside this Steam tree is ignored in favor of MostRecent.
    let (selected, options) =
        resolve_accounts(&steam, &data, 480, None, Some(999)).expect("accounts");
    assert_eq!(selected, 202);
    assert_eq!(options.len(), 2);
    assert!(options
        .iter()
        .any(|o| o.account_id == 202 && o.is_active && o.persona_name == "Second"));
}
