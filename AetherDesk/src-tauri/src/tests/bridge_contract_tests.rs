//! Tests for FE <-> BE bridge contracts, IPC command schemas, and serde serialization.
//!
//! Validates that backend structures serialize with the exact field names
//! and shapes expected by the frontend TypeScript consumers, and that critical command
//! identifiers are accounted for.

use serde_json::Value;

use crate::manifest::pins::LuaManifestRow;
use crate::providers::hubcap::{HubcapGenerationBucket, HubcapGenerationUsage};
use crate::steamless::runner::SteamlessRunResult;
use crate::updater::github::ComponentUpdateInfo;

#[test]
fn test_component_update_info_contract() {
    let info = ComponentUpdateInfo {
        installed_version: "1.4.0".to_string(),
        latest_version: "1.4.1".to_string(),
        latest_tag: "desk-1.4.1".to_string(),
        update_available: true,
        is_test: false,
        release_url: "https://github.com/example/release".to_string(),
        notes: "Release notes".to_string(),
    };

    let serialized = serde_json::to_value(&info).expect("serialize ComponentUpdateInfo");
    assert!(serialized.is_object());

    // The frontend DeskUpdateInfo (src/app/types.ts) expects snake_case properties:
    assert_eq!(
        serialized.get("installed_version"),
        Some(&Value::String("1.4.0".to_string()))
    );
    assert_eq!(
        serialized.get("latest_version"),
        Some(&Value::String("1.4.1".to_string()))
    );
    assert_eq!(
        serialized.get("latest_tag"),
        Some(&Value::String("desk-1.4.1".to_string()))
    );
    assert_eq!(serialized.get("update_available"), Some(&Value::Bool(true)));
    assert_eq!(serialized.get("is_test"), Some(&Value::Bool(false)));
    assert_eq!(
        serialized.get("release_url"),
        Some(&Value::String(
            "https://github.com/example/release".to_string()
        ))
    );
    assert_eq!(
        serialized.get("notes"),
        Some(&Value::String("Release notes".to_string()))
    );
}

#[test]
fn test_steamless_run_result_camel_case_contract() {
    let result = SteamlessRunResult {
        success: true,
        cancelled: false,
        message: "Unpacked successfully".to_string(),
        exe_path: Some("C:\\Games\\game.exe".to_string()),
        backup_path: Some("C:\\Games\\game.exe.bak".to_string()),
        stdout_tail: "stdout".to_string(),
        stderr_tail: "stderr".to_string(),
    };

    let serialized = serde_json::to_value(&result).expect("serialize SteamlessRunResult");
    assert_eq!(serialized.get("success"), Some(&Value::Bool(true)));
    assert_eq!(serialized.get("cancelled"), Some(&Value::Bool(false)));
    assert!(serialized.get("exePath").is_some());
    assert!(serialized.get("backupPath").is_some());
    assert!(serialized.get("stdoutTail").is_some());
    assert!(serialized.get("stderrTail").is_some());

    assert!(serialized.get("exe_path").is_none());
    assert!(serialized.get("backup_path").is_none());
    assert!(serialized.get("stdout_tail").is_none());
}

#[test]
fn test_hubcap_generation_usage_serialization() {
    let usage = HubcapGenerationUsage {
        single: HubcapGenerationBucket {
            usage: Some(5),
            limit: Some(50),
            remaining: Some(45),
        },
        bundle: HubcapGenerationBucket::default(),
        workshop: HubcapGenerationBucket {
            usage: Some(0),
            limit: Some(10),
            remaining: Some(10),
        },
        steam_service_ready: Some(true),
    };

    let serialized = serde_json::to_value(&usage).expect("serialize HubcapGenerationUsage");
    assert!(serialized.get("single").is_some());
    assert!(serialized.get("bundle").is_some());
    assert!(serialized.get("workshop").is_some());
    assert_eq!(
        serialized.get("steam_service_ready"),
        Some(&Value::Bool(true))
    );
}

#[test]
fn test_lua_manifest_row_camel_case_contract() {
    use crate::steam::appinfo::{DepotHostSkip, DepotHostSkipReason};

    let row = LuaManifestRow {
        row_id: 1,
        app_id: 12345,
        manifest_id: "987654321012345678".to_string(),
        enabled: true,
        issue: None,
        host_skip: None,
    };

    let serialized = serde_json::to_value(&row).expect("serialize LuaManifestRow");
    // LuaManifestRow uses #[serde(rename_all = "camelCase")]
    assert_eq!(serialized.get("rowId"), Some(&Value::Number(1.into())));
    assert_eq!(serialized.get("appId"), Some(&Value::Number(12345.into())));
    assert_eq!(
        serialized.get("manifestId"),
        Some(&Value::String("987654321012345678".to_string()))
    );
    assert_eq!(serialized.get("enabled"), Some(&Value::Bool(true)));
    assert!(serialized.get("issue").is_none());
    assert!(serialized.get("hostSkip").is_none());

    let skipped_row = LuaManifestRow {
        host_skip: Some(DepotHostSkip {
            reason: DepotHostSkipReason::WrongArch,
            label: "32-bit".to_string(),
            detail: "Targets 32-bit Windows".to_string(),
        }),
        ..row
    };
    let skipped_json = serde_json::to_value(&skipped_row).expect("serialize hostSkip");
    assert_eq!(
        skipped_json
            .get("hostSkip")
            .and_then(|v| v.get("reason"))
            .and_then(Value::as_str),
        Some("wrongArch")
    );
    assert_eq!(
        skipped_json
            .get("hostSkip")
            .and_then(|v| v.get("label"))
            .and_then(Value::as_str),
        Some("32-bit")
    );

    for (variant, wire_name) in [
        (DepotHostSkipReason::WrongCpu, "wrongCpu"),
        (DepotHostSkipReason::WrongRealm, "wrongRealm"),
        (DepotHostSkipReason::LowViolence, "lowViolence"),
    ] {
        let extra_json = serde_json::to_value(DepotHostSkip {
            reason: variant,
            label: "x".to_string(),
            detail: "x".to_string(),
        })
        .expect("serialize variant");
        assert_eq!(
            extra_json.get("reason").and_then(Value::as_str),
            Some(wire_name)
        );
    }
}

// The FE <-> BE contract is verified against the real sources in
// `src/tests/ipc_contract_tests.rs`: registered vs defined commands, frontend-
// invoked names vs registered ones, argument keys vs Rust signatures, wire key
// shape (the `showonline` case), no `steam_path` in payloads, and an explicit
// list of unused commands.

// ---------------------------------------------------------------------------
// RESPONSE contract: synchronizer snapshot shape
// ---------------------------------------------------------------------------
//
// The serialization guard below: every lane key must be present even when
// empty, so a consumer (or the `sync://status-changed` push event payload)
// never gets `undefined` where it expects a value. The argument direction is
// covered in `ipc_contract_tests.rs`.

use std::collections::BTreeSet;

use crate::core::hubcap_update_monitor::MonitorStatusSnapshot;

/// Top-level keys of a JSON object.
fn json_object_keys(value: &Value) -> BTreeSet<String> {
    value
        .as_object()
        .expect("the serialized value must be an object")
        .keys()
        .cloned()
        .collect()
}

#[test]
fn monitor_status_snapshot_serializes_every_field_even_when_empty() {
    // The snapshot still travels as the `get_hubcap_monitor_status` response
    // and the push event payload: if an `Option` field were omitted when
    // `None` (skip_serializing_if), a consumer would get `undefined` where it
    // expects a number or an array.
    let json = serde_json::to_value(MonitorStatusSnapshot::default()).expect("serialize default");
    let keys = json_object_keys(&json);
    for expected in [
        "running",
        "startedEpoch",
        "lastScanEpoch",
        "steamPathConfigured",
        "hubcapKeyConfigured",
        "checkpointInitialized",
        "pinSync",
        "pinRefresh",
        "repair",
        "workshop",
    ] {
        assert!(
            keys.contains(expected),
            "the empty snapshot must still expose `{expected}` (keys: {keys:?})"
        );
    }
    let lane = json.get("workshop").expect("workshop lane");
    for expected in [
        "pending",
        "unresolved",
        "processedCount",
        "lastRunEpoch",
        "lastError",
    ] {
        assert!(
            json_object_keys(lane).contains(expected),
            "the empty lane must still expose `{expected}`"
        );
    }
}
