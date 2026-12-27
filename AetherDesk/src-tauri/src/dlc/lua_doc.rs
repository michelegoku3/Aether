//! Pure line-preserving Lua parser, merger, toggle, remover, and bundle
//! extractor for DLC management.
//!
//! Owned base games use DLC-only `<base_app_id>.lua` files that never declare
//! `addappid(<base_app_id>)`. Every transformation here preserves that
//! invariant, never touches base-game depots, and leaves unrelated lines and
//! comments intact.

use regex::Regex;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

/// Matches an active or `--`-commented `addappid(...)` call.
/// Groups:
/// 1: leading whitespace
/// 2: optional `--` comment prefix
/// 3: app/depot id
/// 4: optional flag (e.g. `0` or `1`)
/// 5: optional 64-hex decryption key
/// 6: trailing remainder (inline comment, etc.)
static ADDAPPID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)^(\s*)(--\s*)?addappid\s*\(\s*(\d+)(?:\s*,\s*(\d+)\s*,\s*"([0-9a-f]{64})")?\s*\)(.*)$"#,
    )
    .expect("valid ADDAPPID_RE")
});

/// Matches an active or `--`-commented `setManifestid(...)` call.
/// Groups:
/// 1: leading whitespace
/// 2: optional `--` comment prefix
/// 3: depot id
/// 4: manifest gid (decimal uint64)
/// 5: optional size
/// 6: trailing remainder
static SETMANIFEST_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)^(\s*)(--\s*)?setManifestid\s*\(\s*(\d+)\s*,\s*"(\d+)"(?:\s*,\s*(\d+))?\s*\)(.*)$"#,
    )
    .expect("valid SETMANIFEST_RE")
});

pub const OWNED_DLC_HEADER: &str = "-- Aether DLCs (owned base game)";

/// Parsed view of `<base_app_id>.lua` for DLC state computation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DlcLuaState {
    pub has_active_base_app: bool,
    pub is_dlc_only: bool,
    pub active_app_ids: BTreeSet<u32>,
    pub disabled_app_ids: BTreeSet<u32>,
    pub keyed_depots: BTreeMap<u32, String>,
    pub disabled_keyed_depots: BTreeMap<u32, String>,
    pub pinned_manifests: BTreeMap<u32, String>,
    pub disabled_pinned_manifests: BTreeMap<u32, String>,
}

/// One depot belonging to a DLC that should be written to `<base_app_id>.lua`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DlcDepotLuaEntry {
    pub depot_id: u32,
    pub decryption_key: Option<String>,
    /// Only populated when the manifest file is verified on disk in `depotcache`.
    pub manifest_gid: Option<String>,
    pub manifest_size: Option<u64>,
}

/// One DLC (entitlement + optional exclusive depots) to merge into Lua.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DlcLuaEntry {
    pub dlc_id: u32,
    pub name: Option<String>,
    pub depots: Vec<DlcDepotLuaEntry>,
}

/// Outcome of removing one DLC from a Lua document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DlcRemoveResult {
    pub content: String,
    pub removed_lines: usize,
    /// True when the file is DLC-only (no base `addappid`) and no active or
    /// disabled DLC/depot statements remain, so the file should be deleted.
    pub is_empty_dlc_only: bool,
}

pub fn is_valid_hex_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn is_valid_manifest_gid(gid: &str) -> bool {
    !gid.is_empty()
        && gid.bytes().all(|b| b.is_ascii_digit())
        && gid.parse::<u64>().is_ok_and(|v| v > 0)
}

/// Inspects `<base_app_id>.lua` without mutating it.
pub fn inspect_dlc_lua(content: &str, base_app_id: u32) -> DlcLuaState {
    let mut state = DlcLuaState::default();

    for line in content.lines() {
        if let Some(caps) = ADDAPPID_RE.captures(line) {
            let commented = caps.get(2).is_some();
            let Ok(id) = caps[3].parse::<u32>() else {
                continue;
            };
            let key = caps.get(5).map(|m| m.as_str().to_ascii_lowercase());

            if commented {
                state.disabled_app_ids.insert(id);
                if let Some(k) = key {
                    state.disabled_keyed_depots.entry(id).or_insert(k);
                }
            } else {
                state.active_app_ids.insert(id);
                if let Some(k) = key {
                    state.keyed_depots.insert(id, k);
                }
            }
            continue;
        }

        if let Some(caps) = SETMANIFEST_RE.captures(line) {
            let commented = caps.get(2).is_some();
            let Ok(depot_id) = caps[3].parse::<u32>() else {
                continue;
            };
            let gid = caps[4].to_string();
            if commented {
                state
                    .disabled_pinned_manifests
                    .entry(depot_id)
                    .or_insert(gid);
            } else {
                state.pinned_manifests.insert(depot_id, gid);
            }
        }
    }

    // Active declarations win over commented duplicates.
    for id in &state.active_app_ids {
        state.disabled_app_ids.remove(id);
    }
    for id in state.keyed_depots.keys() {
        state.disabled_keyed_depots.remove(id);
    }
    for id in state.pinned_manifests.keys() {
        state.disabled_pinned_manifests.remove(id);
    }

    state.has_active_base_app = state.active_app_ids.contains(&base_app_id);
    state.is_dlc_only = !state.has_active_base_app;
    state
}

fn sanitize_comment(name: &str) -> String {
    name.replace(['\r', '\n'], " ").trim().to_string()
}

/// Merges `entries` into `existing` while preserving unrelated lines, comments,
/// and the owned-base-game DLC-only invariant.
pub fn merge_dlc_entries(
    existing: &str,
    base_app_id: u32,
    is_dlc_only: bool,
    entries: &[DlcLuaEntry],
) -> String {
    let mut desired_entitlements: BTreeMap<u32, Option<String>> = BTreeMap::new();
    let mut desired_keys: BTreeMap<u32, String> = BTreeMap::new();
    let mut desired_pins: BTreeMap<u32, (String, Option<u64>)> = BTreeMap::new();

    for entry in entries {
        if entry.dlc_id == 0 || entry.dlc_id == base_app_id {
            continue;
        }
        desired_entitlements.entry(entry.dlc_id).or_insert_with(|| {
            entry
                .name
                .as_deref()
                .map(sanitize_comment)
                .filter(|s| !s.is_empty())
        });

        for depot in &entry.depots {
            if depot.depot_id == 0 || depot.depot_id == base_app_id {
                continue;
            }
            if let Some(ref key) = depot.decryption_key {
                if is_valid_hex_key(key) {
                    desired_keys.insert(depot.depot_id, key.to_ascii_lowercase());
                }
            }
            if let Some(ref gid) = depot.manifest_gid {
                if is_valid_manifest_gid(gid) {
                    desired_pins.insert(depot.depot_id, (gid.clone(), depot.manifest_size));
                }
            }
        }
    }

    let mut out_lines: Vec<String> = Vec::new();
    let mut satisfied_bare_or_keyed: HashSet<u32> = HashSet::new();
    let mut satisfied_keyed: HashSet<u32> = HashSet::new();
    let mut satisfied_pins: HashSet<u32> = HashSet::new();

    for line in existing.lines() {
        if let Some(caps) = ADDAPPID_RE.captures(line) {
            let indent = &caps[1];
            let commented = caps.get(2).is_some();
            let id = caps[3].parse::<u32>().unwrap_or(0);
            let existing_key = caps.get(5).map(|m| m.as_str().to_ascii_lowercase());
            let trailing = &caps[6];

            if id != base_app_id {
                if let Some(wanted_key) = desired_keys.get(&id) {
                    if satisfied_keyed.insert(id) {
                        satisfied_bare_or_keyed.insert(id);
                        let flag = caps.get(4).map(|m| m.as_str()).unwrap_or("1");
                        out_lines.push(format!(
                            "{indent}addappid({id}, {flag}, \"{wanted_key}\"){trailing}"
                        ));
                        continue;
                    } else if commented || existing_key.is_none() {
                        // Drop redundant duplicate for an already-emitted keyed depot.
                        continue;
                    }
                } else if desired_entitlements.contains_key(&id) {
                    if !commented {
                        satisfied_bare_or_keyed.insert(id);
                        if existing_key.is_some() {
                            satisfied_keyed.insert(id);
                        }
                        out_lines.push(line.to_string());
                        continue;
                    } else if satisfied_bare_or_keyed.insert(id) {
                        if let Some(k) = existing_key {
                            let flag = caps.get(4).map(|m| m.as_str()).unwrap_or("1");
                            satisfied_keyed.insert(id);
                            out_lines
                                .push(format!("{indent}addappid({id}, {flag}, \"{k}\"){trailing}"));
                        } else {
                            out_lines.push(format!("{indent}addappid({id}){trailing}"));
                        }
                        continue;
                    }
                }
            }
        } else if let Some(caps) = SETMANIFEST_RE.captures(line) {
            let indent = &caps[1];
            let depot_id = caps[3].parse::<u32>().unwrap_or(0);
            let trailing = &caps[6];

            if depot_id != base_app_id {
                if let Some((wanted_gid, wanted_size)) = desired_pins.get(&depot_id) {
                    if satisfied_pins.insert(depot_id) {
                        let size_arg = wanted_size
                            .map(|s| format!(", {s}"))
                            .or_else(|| caps.get(5).map(|m| format!(", {}", m.as_str())))
                            .unwrap_or_default();
                        out_lines.push(format!(
                            "{indent}setManifestid({depot_id}, \"{wanted_gid}\"{size_arg}){trailing}"
                        ));
                        continue;
                    } else {
                        // Drop duplicate pin for the same depot.
                        continue;
                    }
                }
            }
        }

        out_lines.push(line.to_string());
    }

    let mut appended: Vec<String> = Vec::new();

    for (dlc_id, name) in &desired_entitlements {
        if !satisfied_bare_or_keyed.contains(dlc_id) && !desired_keys.contains_key(dlc_id) {
            let comment = name
                .as_deref()
                .map(|n| format!(" -- {n}"))
                .unwrap_or_default();
            appended.push(format!("addappid({dlc_id}){comment}"));
            satisfied_bare_or_keyed.insert(*dlc_id);
        }
    }

    for (depot_id, key) in &desired_keys {
        if !satisfied_keyed.contains(depot_id) {
            appended.push(format!("addappid({depot_id}, 1, \"{key}\")"));
            satisfied_keyed.insert(*depot_id);
        }
    }

    for (depot_id, (gid, size)) in &desired_pins {
        if !satisfied_pins.contains(depot_id) {
            let size_arg = size.map(|s| format!(", {s}")).unwrap_or_default();
            appended.push(format!("setManifestid({depot_id}, \"{gid}\"{size_arg})"));
            satisfied_pins.insert(*depot_id);
        }
    }

    if !appended.is_empty() {
        if out_lines.is_empty() && is_dlc_only {
            out_lines.push(OWNED_DLC_HEADER.to_string());
        }
        out_lines.extend(appended);
    }

    if out_lines.is_empty() {
        return String::new();
    }

    let mut result = out_lines.join("\n");
    result.push('\n');
    result
}

/// Comments or uncomments all `addappid` / `setManifestid` lines belonging to
/// `dlc_id` and its exclusive `exclusive_depots`. Never touches `base_app_id`.
pub fn set_dlc_enabled(
    existing: &str,
    base_app_id: u32,
    dlc_id: u32,
    exclusive_depots: &[u32],
    enabled: bool,
) -> (String, usize) {
    let mut targets: HashSet<u32> = HashSet::new();
    if dlc_id != 0 && dlc_id != base_app_id {
        targets.insert(dlc_id);
    }
    for &depot_id in exclusive_depots {
        if depot_id != 0 && depot_id != base_app_id {
            targets.insert(depot_id);
        }
    }
    if targets.is_empty() {
        return (existing.to_string(), 0);
    }

    let mut changed = 0usize;
    let mut out_lines: Vec<String> = Vec::new();

    for line in existing.lines() {
        if let Some(caps) = ADDAPPID_RE.captures(line) {
            let id = caps[3].parse::<u32>().unwrap_or(0);
            if targets.contains(&id) {
                let indent = &caps[1];
                let is_commented = caps.get(2).is_some();
                if enabled && is_commented {
                    let rest = line[indent.len()..].trim_start_matches('-').trim_start();
                    out_lines.push(format!("{indent}{rest}"));
                    changed += 1;
                    continue;
                } else if !enabled && !is_commented {
                    out_lines.push(format!("{indent}-- {}", &line[indent.len()..]));
                    changed += 1;
                    continue;
                }
            }
        } else if let Some(caps) = SETMANIFEST_RE.captures(line) {
            let depot_id = caps[3].parse::<u32>().unwrap_or(0);
            if targets.contains(&depot_id) {
                let indent = &caps[1];
                let is_commented = caps.get(2).is_some();
                if enabled && is_commented {
                    let rest = line[indent.len()..].trim_start_matches('-').trim_start();
                    out_lines.push(format!("{indent}{rest}"));
                    changed += 1;
                    continue;
                } else if !enabled && !is_commented {
                    out_lines.push(format!("{indent}-- {}", &line[indent.len()..]));
                    changed += 1;
                    continue;
                }
            }
        }
        out_lines.push(line.to_string());
    }

    if out_lines.is_empty() {
        return (String::new(), changed);
    }
    let mut content = out_lines.join("\n");
    content.push('\n');
    (content, changed)
}

/// Removes all active or commented `addappid` / `setManifestid` lines for
/// `dlc_id` and its `exclusive_depots`. Never touches `base_app_id`.
pub fn remove_dlc_entries(
    existing: &str,
    base_app_id: u32,
    dlc_id: u32,
    exclusive_depots: &[u32],
) -> DlcRemoveResult {
    let before = inspect_dlc_lua(existing, base_app_id);
    let mut targets: HashSet<u32> = HashSet::new();
    if dlc_id != 0 && dlc_id != base_app_id {
        targets.insert(dlc_id);
    }
    for &depot_id in exclusive_depots {
        if depot_id != 0 && depot_id != base_app_id {
            targets.insert(depot_id);
        }
    }

    let mut removed_lines = 0usize;
    let mut out_lines: Vec<String> = Vec::new();

    for line in existing.lines() {
        let matched_id = if let Some(caps) = ADDAPPID_RE.captures(line) {
            caps[3].parse::<u32>().ok()
        } else if let Some(caps) = SETMANIFEST_RE.captures(line) {
            caps[3].parse::<u32>().ok()
        } else {
            None
        };

        if matched_id.is_some_and(|id| targets.contains(&id)) {
            removed_lines += 1;
            continue;
        }
        out_lines.push(line.to_string());
    }

    let content = if out_lines.is_empty() {
        String::new()
    } else {
        let mut s = out_lines.join("\n");
        s.push('\n');
        s
    };

    let after = inspect_dlc_lua(&content, base_app_id);
    let has_any_statement = !after.active_app_ids.is_empty()
        || !after.disabled_app_ids.is_empty()
        || !after.pinned_manifests.is_empty()
        || !after.disabled_pinned_manifests.is_empty();
    let is_empty_dlc_only = before.is_dlc_only && !has_any_statement;

    DlcRemoveResult {
        content,
        removed_lines,
        is_empty_dlc_only,
    }
}

/// Extracts only the selected DLCs and their exclusive depots from a full-game
/// provider `.lua` bundle, completely omitting `base_app_id` and base depots.
pub fn extract_dlc_entries_from_bundle(
    bundle_lua: &str,
    base_app_id: u32,
    selected_dlcs: &[u32],
    dlc_depot_map: &HashMap<u32, Vec<u32>>,
    dlc_names: &HashMap<u32, String>,
) -> Vec<DlcLuaEntry> {
    let parsed = inspect_dlc_lua(bundle_lua, base_app_id);
    let mut result = Vec::new();

    for &dlc_id in selected_dlcs {
        if dlc_id == 0 || dlc_id == base_app_id {
            continue;
        }
        let mut depot_ids: BTreeSet<u32> = BTreeSet::new();
        if let Some(mapped) = dlc_depot_map.get(&dlc_id) {
            for &d in mapped {
                if d != 0 && d != base_app_id {
                    depot_ids.insert(d);
                }
            }
        }
        // Self-depot DLC: the bundle itself may carry a key directly under `dlc_id`.
        if parsed.keyed_depots.contains_key(&dlc_id)
            || parsed.disabled_keyed_depots.contains_key(&dlc_id)
        {
            depot_ids.insert(dlc_id);
        }

        let mut depots = Vec::new();
        for depot_id in depot_ids {
            let key = parsed
                .keyed_depots
                .get(&depot_id)
                .or_else(|| parsed.disabled_keyed_depots.get(&depot_id))
                .cloned();
            let gid = parsed
                .pinned_manifests
                .get(&depot_id)
                .or_else(|| parsed.disabled_pinned_manifests.get(&depot_id))
                .cloned();
            if key.is_some() || gid.is_some() {
                depots.push(DlcDepotLuaEntry {
                    depot_id,
                    decryption_key: key,
                    manifest_gid: gid,
                    manifest_size: None,
                });
            }
        }

        result.push(DlcLuaEntry {
            dlc_id,
            name: dlc_names.get(&dlc_id).cloned(),
            depots,
        });
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const KEY_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    #[test]
    fn inspect_classifies_owned_dlc_only_vs_full_lua() {
        let dlc_only = format!("{OWNED_DLC_HEADER}\naddappid(2001)\n-- addappid(2002)\n");
        let state = inspect_dlc_lua(&dlc_only, 1000);
        assert!(state.is_dlc_only);
        assert!(!state.has_active_base_app);
        assert!(state.active_app_ids.contains(&2001));
        assert!(state.disabled_app_ids.contains(&2002));

        let full = "addappid(1000)\naddappid(2001)\n";
        let full_state = inspect_dlc_lua(full, 1000);
        assert!(!full_state.is_dlc_only);
        assert!(full_state.has_active_base_app);
    }

    #[test]
    fn merge_creates_owned_dlc_only_file_without_base_appid() {
        let entries = vec![DlcLuaEntry {
            dlc_id: 2001,
            name: Some("Shadow Expansion".into()),
            depots: vec![DlcDepotLuaEntry {
                depot_id: 2002,
                decryption_key: Some(KEY_A.into()),
                manifest_gid: Some("123456789".into()),
                manifest_size: Some(4096),
            }],
        }];
        let merged = merge_dlc_entries("", 1000, true, &entries);
        assert!(merged.starts_with(OWNED_DLC_HEADER));
        assert!(!merged.contains("addappid(1000)"));
        assert!(merged.contains("addappid(2001) -- Shadow Expansion"));
        assert!(merged.contains(&format!("addappid(2002, 1, \"{KEY_A}\")")));
        assert!(merged.contains("setManifestid(2002, \"123456789\", 4096)"));
    }

    #[test]
    fn merge_uncomments_disabled_dlc_and_upgrades_bare_to_keyed() {
        let existing = "-- addappid(2001)\naddappid(2002)\n";
        let entries = vec![DlcLuaEntry {
            dlc_id: 2001,
            name: None,
            depots: vec![DlcDepotLuaEntry {
                depot_id: 2002,
                decryption_key: Some(KEY_B.into()),
                manifest_gid: None,
                manifest_size: None,
            }],
        }];
        let merged = merge_dlc_entries(existing, 1000, true, &entries);
        assert!(merged.contains("addappid(2001)"));
        assert!(!merged.contains("-- addappid(2001)"));
        assert!(merged.contains(&format!("addappid(2002, 1, \"{KEY_B}\")")));
        // Must not duplicate 2002 as both bare and keyed.
        assert_eq!(merged.matches("addappid(2002").count(), 1);
    }

    #[test]
    fn merge_never_touches_base_app_or_base_depots() {
        let existing = format!("addappid(1000)\naddappid(1001, 1, \"{KEY_A}\")\n");
        let entries = vec![DlcLuaEntry {
            dlc_id: 1000,
            name: Some("Base".into()),
            depots: vec![DlcDepotLuaEntry {
                depot_id: 1000,
                decryption_key: Some(KEY_B.into()),
                manifest_gid: Some("999".into()),
                manifest_size: None,
            }],
        }];
        let merged = merge_dlc_entries(&existing, 1000, false, &entries);
        assert_eq!(merged, existing);
    }

    #[test]
    fn toggle_comments_and_uncomments_dlc_and_exclusive_depots_only() {
        let existing = format!(
            "addappid(1000)\naddappid(1001, 1, \"{KEY_A}\")\naddappid(2001)\naddappid(2002, 1, \"{KEY_B}\")\nsetManifestid(2002, \"555\", 100)\n"
        );
        let (disabled, changed) = set_dlc_enabled(&existing, 1000, 2001, &[2002, 1000], false);
        assert_eq!(changed, 3);
        assert!(disabled.contains("addappid(1000)\n"));
        assert!(disabled.contains(&format!("addappid(1001, 1, \"{KEY_A}\")\n")));
        assert!(disabled.contains("-- addappid(2001)\n"));
        assert!(disabled.contains(&format!("-- addappid(2002, 1, \"{KEY_B}\")\n")));
        assert!(disabled.contains("-- setManifestid(2002, \"555\", 100)\n"));

        let (reenabled, changed_back) = set_dlc_enabled(&disabled, 1000, 2001, &[2002], true);
        assert_eq!(changed_back, 3);
        assert_eq!(reenabled, existing);
    }

    #[test]
    fn remove_marks_empty_dlc_only_file_for_deletion_but_keeps_full_game_lua() {
        let dlc_only =
            format!("{OWNED_DLC_HEADER}\naddappid(2001)\naddappid(2002, 1, \"{KEY_A}\")\n");
        let res = remove_dlc_entries(&dlc_only, 1000, 2001, &[2002]);
        assert_eq!(res.removed_lines, 2);
        assert!(res.is_empty_dlc_only);

        let full_game = "addappid(1000)\naddappid(2001)\n";
        let res_full = remove_dlc_entries(full_game, 1000, 2001, &[]);
        assert_eq!(res_full.removed_lines, 1);
        assert!(!res_full.is_empty_dlc_only);
        assert!(res_full.content.contains("addappid(1000)"));
    }

    #[test]
    fn extract_from_bundle_isolates_selected_dlcs_and_drops_base_depots() {
        let bundle = format!(
            "addappid(1000)\naddappid(1001, 1, \"{KEY_A}\")\nsetManifestid(1001, \"111\")\naddappid(2001)\naddappid(2002, 1, \"{KEY_B}\")\nsetManifestid(2002, \"222\")\naddappid(3001)\n"
        );
        let mut depot_map = HashMap::new();
        depot_map.insert(2001, vec![2002]);
        let mut names = HashMap::new();
        names.insert(2001, "DLC One".to_string());

        let extracted = extract_dlc_entries_from_bundle(&bundle, 1000, &[2001], &depot_map, &names);
        assert_eq!(extracted.len(), 1);
        assert_eq!(extracted[0].dlc_id, 2001);
        assert_eq!(extracted[0].depots.len(), 1);
        assert_eq!(extracted[0].depots[0].depot_id, 2002);
        assert_eq!(
            extracted[0].depots[0].decryption_key.as_deref(),
            Some(KEY_B)
        );
        assert_eq!(extracted[0].depots[0].manifest_gid.as_deref(), Some("222"));
    }
}
