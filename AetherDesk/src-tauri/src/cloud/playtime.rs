//! Monotone playtime merge and lossless `localconfig.vdf` patcher.
//!
//! `UserPlaytimeSnapshot` matches the exact JSON schema and single-line entry
//! formatting written and parsed by `AetherDLL/AetherCore/hooks/wire/PlaytimeMirror.cpp`
//! (`<AetherData>/backup/playtime/UserPlaytime_<account>.json`).

use crate::cloud::types::CloudError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::steam::loginusers::STEAM_ID64_INDIVIDUAL_BASE;

pub const PLAYTIME_MIRROR_FORMAT: &str = "aether-playtime-mirror-v1";
const PLAYTIME_MIRROR_NOTE: &str = "minutes; source userdata/<account>/config/localconfig.vdf";

/// Single game playtime record inside `UserPlaytime_<account>.json`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaytimeAppEntry {
    pub appid: u32,
    #[serde(default)]
    pub playtime_min: u32,
    #[serde(default)]
    pub playtime_2wks_min: u32,
    #[serde(default)]
    pub playtime_disconnected_min: u32,
    #[serde(default)]
    pub last_played: u32,
    #[serde(default)]
    pub last_launch: u32,
    #[serde(default)]
    pub last_exit: u32,
}

/// Per-account playtime mirror written by `AetherDLL` and merged by `AetherDesk`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserPlaytimeSnapshot {
    #[serde(rename = "_format", default = "default_format")]
    pub format: String,
    #[serde(rename = "_note", default = "default_note")]
    pub note: String,
    #[serde(default)]
    pub account_id: u32,
    #[serde(default)]
    pub steamid64: u64,
    #[serde(default)]
    pub updated: String,
    #[serde(default)]
    pub updated_unix: i64,
    #[serde(default)]
    pub apps: Vec<PlaytimeAppEntry>,
}

fn default_format() -> String {
    PLAYTIME_MIRROR_FORMAT.to_string()
}

fn default_note() -> String {
    PLAYTIME_MIRROR_NOTE.to_string()
}

impl UserPlaytimeSnapshot {
    pub fn empty_for_account(account_id: u32) -> Self {
        Self {
            format: PLAYTIME_MIRROR_FORMAT.to_string(),
            note: PLAYTIME_MIRROR_NOTE.to_string(),
            account_id,
            steamid64: STEAM_ID64_INDIVIDUAL_BASE + u64::from(account_id),
            updated: String::new(),
            updated_unix: now_unix(),
            apps: Vec::new(),
        }
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(0))
        .unwrap_or(0)
}

/// Serializes `snapshot` in the exact single-line entry format parsed by
/// `PlaytimeMirror.cpp::LoadPlaytimeSnapshot`.
pub fn format_playtime_snapshot_json(snapshot: &UserPlaytimeSnapshot) -> String {
    let mut apps = snapshot.apps.clone();
    apps.sort_by_key(|a| a.appid);

    let updated = if snapshot.updated.is_empty() {
        format!("{}", snapshot.updated_unix)
    } else {
        snapshot.updated.clone()
    };

    let mut out = String::new();
    out.push_str("{\n");
    out.push_str(&format!("  \"_format\": \"{}\",\n", snapshot.format));
    out.push_str(&format!("  \"_note\": \"{}\",\n", snapshot.note));
    out.push_str(&format!("  \"account_id\": {},\n", snapshot.account_id));
    out.push_str(&format!("  \"steamid64\": {},\n", snapshot.steamid64));
    out.push_str(&format!("  \"updated\": \"{}\",\n", updated));
    out.push_str(&format!("  \"updated_unix\": {},\n", snapshot.updated_unix));
    out.push_str("  \"apps\": [\n");
    for (idx, e) in apps.iter().enumerate() {
        let comma = if idx + 1 < apps.len() { "," } else { "" };
        out.push_str(&format!(
            "    {{\"appid\": {}, \"playtime_min\": {}, \"playtime_2wks_min\": {}, \"playtime_disconnected_min\": {}, \"last_played\": {}, \"last_launch\": {}, \"last_exit\": {}}}{}\n",
            e.appid,
            e.playtime_min,
            e.playtime_2wks_min,
            e.playtime_disconnected_min,
            e.last_played,
            e.last_launch,
            e.last_exit,
            comma
        ));
    }
    out.push_str("  ]\n}\n");
    out
}

/// Merges two playtime snapshots monotonically (field-by-field `max` per AppID).
///
/// The resulting snapshot keeps `local`'s `account_id` and `steamid64` so
/// restoring a snapshot exported from another account maps cleanly onto the
/// active local account.
pub fn merge_playtime_monotone(
    local: &UserPlaytimeSnapshot,
    remote: &UserPlaytimeSnapshot,
) -> UserPlaytimeSnapshot {
    let mut merged: BTreeMap<u32, PlaytimeAppEntry> = BTreeMap::new();

    for entry in local.apps.iter().chain(remote.apps.iter()) {
        merged
            .entry(entry.appid)
            .and_modify(|acc| {
                acc.playtime_min = acc.playtime_min.max(entry.playtime_min);
                acc.playtime_2wks_min = acc.playtime_2wks_min.max(entry.playtime_2wks_min);
                acc.playtime_disconnected_min = acc
                    .playtime_disconnected_min
                    .max(entry.playtime_disconnected_min);
                acc.last_played = acc.last_played.max(entry.last_played);
                acc.last_launch = acc.last_launch.max(entry.last_launch);
                acc.last_exit = acc.last_exit.max(entry.last_exit);
            })
            .or_insert(*entry);
    }

    let account_id = if local.account_id != 0 {
        local.account_id
    } else {
        remote.account_id
    };
    let steamid64 = if local.steamid64 != 0 {
        local.steamid64
    } else if account_id != 0 {
        STEAM_ID64_INDIVIDUAL_BASE + u64::from(account_id)
    } else {
        remote.steamid64
    };

    UserPlaytimeSnapshot {
        format: PLAYTIME_MIRROR_FORMAT.to_string(),
        note: PLAYTIME_MIRROR_NOTE.to_string(),
        account_id,
        steamid64,
        updated: String::new(),
        updated_unix: local.updated_unix.max(remote.updated_unix).max(now_unix()),
        apps: merged.into_values().collect(),
    }
}

/// Parses a VDF line into quoted tokens (ignoring `//` comments outside quotes).
fn parse_vdf_quoted_tokens(line: &str) -> Vec<(String, usize, usize)> {
    let bytes = line.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            break;
        }
        if bytes[i] == b'"' {
            let start = i;
            i += 1;
            let mut val = String::new();
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    val.push(bytes[i + 1] as char);
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    let end = i + 1;
                    tokens.push((val, start, end));
                    i = end;
                    break;
                }
                val.push(bytes[i] as char);
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    tokens
}

fn find_unquoted_brace(line: &str) -> Option<char> {
    let bytes = line.as_bytes();
    let mut in_quotes = false;
    let mut i = 0;
    while i < bytes.len() {
        if !in_quotes && bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            break;
        }
        if bytes[i] == b'\\' && in_quotes && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'"' {
            in_quotes = !in_quotes;
        } else if !in_quotes && (bytes[i] == b'{' || bytes[i] == b'}') {
            return Some(bytes[i] as char);
        }
        i += 1;
    }
    None
}

fn leading_whitespace(line: &str) -> &str {
    let count = line
        .bytes()
        .take_while(|b| *b == b'\t' || *b == b' ')
        .count();
    &line[..count]
}

#[derive(Default)]
struct SeenKeys {
    playtime: bool,
    playtime_2wks: bool,
    playtime_disconnected: bool,
    last_played: bool,
    child_indent: Option<String>,
}

/// Lossless textual patcher for Steam's `localconfig.vdf`.
///
/// Updates only `Playtime`, `Playtime2wks`, `PlaytimeDisconnected`, and
/// `LastPlayed` directly under `Apps/<appid>` (case-insensitive on `Apps`)
/// whenever the merged value is strictly greater than the existing value,
/// inserting missing non-zero keys before the closing brace of matching app
/// blocks. Every other section, comment, casing, and line ending is preserved
/// byte-for-byte.
///
/// Returns `(patched_content, fields_updated)`.
pub fn patch_localconfig_vdf_str(
    vdf_content: &str,
    entries: &[PlaytimeAppEntry],
) -> (String, usize) {
    if entries.is_empty() {
        return (vdf_content.to_string(), 0);
    }

    let entry_map: HashMap<u32, PlaytimeAppEntry> = entries.iter().map(|e| (e.appid, *e)).collect();
    let line_ending = if vdf_content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let had_trailing_newline = vdf_content.ends_with('\n');

    let mut stack: Vec<String> = Vec::new();
    let mut pending_section: Option<String> = None;
    let mut active_app_seen: Option<(u32, SeenKeys)> = None;
    let mut output_lines: Vec<String> = Vec::new();
    let mut changes: usize = 0;

    for raw_line in vdf_content.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let brace = find_unquoted_brace(line);

        if brace == Some('{') {
            let section = pending_section.take().unwrap_or_default();
            stack.push(section);

            if let Some(app_id) = current_direct_app_id(&stack) {
                if entry_map.contains_key(&app_id) {
                    active_app_seen = Some((app_id, SeenKeys::default()));
                }
            }
            output_lines.push(line.to_string());
            continue;
        }

        if brace == Some('}') {
            // If we are closing a tracked Apps/<appid> block, insert any missing
            // keys with non-zero merged values before the closing brace.
            if let Some(app_id) = current_direct_app_id(&stack) {
                if let Some((seen_id, seen)) = active_app_seen.take() {
                    if seen_id == app_id {
                        if let Some(entry) = entry_map.get(&app_id) {
                            let indent = seen
                                .child_indent
                                .unwrap_or_else(|| format!("{}\t", leading_whitespace(line)));
                            let missing = [
                                ("Playtime", entry.playtime_min, seen.playtime),
                                ("Playtime2wks", entry.playtime_2wks_min, seen.playtime_2wks),
                                (
                                    "PlaytimeDisconnected",
                                    entry.playtime_disconnected_min,
                                    seen.playtime_disconnected,
                                ),
                                ("LastPlayed", entry.last_played, seen.last_played),
                            ];
                            for (key, val, already_seen) in missing {
                                if !already_seen && val > 0 {
                                    output_lines.push(format!("{indent}\"{key}\"\t\t\"{val}\""));
                                    changes += 1;
                                }
                            }
                        }
                    }
                }
            }
            stack.pop();
            output_lines.push(line.to_string());
            continue;
        }

        let tokens = parse_vdf_quoted_tokens(line);
        if tokens.len() == 1 {
            pending_section = Some(tokens[0].0.clone());
            output_lines.push(line.to_string());
            continue;
        }

        if tokens.len() >= 2 {
            pending_section = None;
            if let Some(app_id) = current_direct_app_id(&stack) {
                if let (Some(entry), Some((seen_id, seen))) =
                    (entry_map.get(&app_id), active_app_seen.as_mut())
                {
                    if *seen_id == app_id {
                        if seen.child_indent.is_none() {
                            seen.child_indent = Some(leading_whitespace(line).to_string());
                        }
                        let (ref key, _, _) = tokens[0];
                        let (ref val_str, val_start, val_end) = tokens[1];
                        let target_val = match key.as_str() {
                            "Playtime" => {
                                seen.playtime = true;
                                Some(entry.playtime_min)
                            }
                            "Playtime2wks" => {
                                seen.playtime_2wks = true;
                                Some(entry.playtime_2wks_min)
                            }
                            "PlaytimeDisconnected" => {
                                seen.playtime_disconnected = true;
                                Some(entry.playtime_disconnected_min)
                            }
                            "LastPlayed" => {
                                seen.last_played = true;
                                Some(entry.last_played)
                            }
                            _ => None,
                        };

                        if let Some(merged_val) = target_val {
                            let current_val = val_str.trim().parse::<u32>().unwrap_or(0);
                            if merged_val > current_val {
                                let mut patched_line = String::with_capacity(line.len() + 16);
                                patched_line.push_str(&line[..val_start]);
                                patched_line.push('"');
                                patched_line.push_str(&merged_val.to_string());
                                patched_line.push('"');
                                patched_line.push_str(&line[val_end..]);
                                output_lines.push(patched_line);
                                changes += 1;
                                continue;
                            }
                        }
                    }
                }
            }
        }

        output_lines.push(line.to_string());
    }

    // Reconstruct while avoiding a duplicate trailing newline when input ended with `\n`.
    let mut joined = if had_trailing_newline && output_lines.last().is_some_and(String::is_empty) {
        output_lines.pop();
        let mut s = output_lines.join(line_ending);
        s.push_str(line_ending);
        s
    } else {
        output_lines.join(line_ending)
    };
    if !had_trailing_newline && joined.ends_with(line_ending) && !vdf_content.is_empty() {
        joined.truncate(joined.len() - line_ending.len());
    }

    (joined, changes)
}

/// Returns `Some(app_id)` only when the stack currently points directly inside
/// `.../Apps/<numeric_appid>` (not inside a nested subsection like `autocloud`).
fn current_direct_app_id(stack: &[String]) -> Option<u32> {
    if stack.len() < 2 {
        return None;
    }
    let parent = &stack[stack.len() - 2];
    if !parent.eq_ignore_ascii_case("apps") {
        return None;
    }
    stack.last()?.parse::<u32>().ok()
}

/// Patches `localconfig.vdf` on disk after verifying Steam is closed.
///
/// Creates a `.bak` sibling backup and commits via `core::state_io::write_atomic`.
pub fn patch_localconfig_vdf<F>(
    vdf_path: &Path,
    entries: &[PlaytimeAppEntry],
    is_steam_running: F,
) -> Result<usize, CloudError>
where
    F: Fn() -> bool,
{
    if is_steam_running() {
        return Err(CloudError::SteamRunning(
            "Steam must be closed before restoring playtime into localconfig.vdf.".to_string(),
        ));
    }

    let raw = fs::read_to_string(vdf_path)
        .map_err(|e| CloudError::Io(format!("read {}: {e}", vdf_path.display())))?;
    let (patched, changes) = patch_localconfig_vdf_str(&raw, entries);
    if changes == 0 {
        return Ok(0);
    }

    let bak_path = vdf_path.with_extension("vdf.bak");
    fs::write(&bak_path, raw.as_bytes())
        .map_err(|e| CloudError::Io(format!("write backup {}: {e}", bak_path.display())))?;
    crate::core::state_io::write_atomic(vdf_path, patched.as_bytes())
        .map_err(|e| CloudError::Io(format!("write {}: {e}", vdf_path.display())))?;

    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const DLL_FIXTURE: &str = r#"{
  "_format": "aether-playtime-mirror-v1",
  "_note": "minutes; source userdata/<account>/config/localconfig.vdf",
  "account_id": 123456,
  "steamid64": 76561197960389184,
  "updated": "2026-01-10 12:00:00",
  "updated_unix": 1768046400,
  "apps": [
    {"appid": 620, "playtime_min": 420, "playtime_2wks_min": 60, "playtime_disconnected_min": 15, "last_played": 1768040000, "last_launch": 1768030000, "last_exit": 1768040000},
    {"appid": 730, "playtime_min": 1000, "playtime_2wks_min": 0, "playtime_disconnected_min": 0, "last_played": 1760000000, "last_launch": 0, "last_exit": 0}
  ]
}
"#;

    #[test]
    fn parses_playtime_mirror_cpp_fixture_and_preserves_line_format() {
        let snap: UserPlaytimeSnapshot = serde_json::from_str(DLL_FIXTURE).unwrap();
        assert_eq!(snap.format, PLAYTIME_MIRROR_FORMAT);
        assert_eq!(snap.account_id, 123_456);
        assert_eq!(snap.apps.len(), 2);
        assert_eq!(snap.apps[0].appid, 620);
        assert_eq!(snap.apps[0].playtime_min, 420);

        let formatted = format_playtime_snapshot_json(&snap);
        assert!(formatted.contains(
            r#"    {"appid": 620, "playtime_min": 420, "playtime_2wks_min": 60, "playtime_disconnected_min": 15, "last_played": 1768040000, "last_launch": 1768030000, "last_exit": 1768040000},"#
        ));
        let reparsed: UserPlaytimeSnapshot = serde_json::from_str(&formatted).unwrap();
        assert_eq!(reparsed.apps, snap.apps);
    }

    #[test]
    fn merge_playtime_monotone_is_commutative_idempotent_and_non_regressing() {
        let local = UserPlaytimeSnapshot {
            apps: vec![
                PlaytimeAppEntry {
                    appid: 620,
                    playtime_min: 100,
                    playtime_2wks_min: 50,
                    playtime_disconnected_min: 5,
                    last_played: 1000,
                    last_launch: 900,
                    last_exit: 1000,
                },
                PlaytimeAppEntry {
                    appid: 400,
                    playtime_min: 30,
                    ..Default::default()
                },
            ],
            ..UserPlaytimeSnapshot::empty_for_account(111)
        };
        let remote = UserPlaytimeSnapshot {
            apps: vec![
                PlaytimeAppEntry {
                    appid: 620,
                    playtime_min: 250,
                    playtime_2wks_min: 20,
                    playtime_disconnected_min: 10,
                    last_played: 2000,
                    last_launch: 800,
                    last_exit: 2000,
                },
                PlaytimeAppEntry {
                    appid: 730,
                    playtime_min: 80,
                    ..Default::default()
                },
            ],
            ..UserPlaytimeSnapshot::empty_for_account(222)
        };

        let m1 = merge_playtime_monotone(&local, &remote);
        let m2 = merge_playtime_monotone(&remote, &local);
        assert_eq!(m1.apps, m2.apps);
        assert_eq!(m1.account_id, 111); // keeps local account
        assert_eq!(m1.apps.len(), 3);

        let app620 = m1.apps.iter().find(|a| a.appid == 620).unwrap();
        assert_eq!(app620.playtime_min, 250);
        assert_eq!(app620.playtime_2wks_min, 50);
        assert_eq!(app620.playtime_disconnected_min, 10);
        assert_eq!(app620.last_played, 2000);
        assert_eq!(app620.last_launch, 900);
        assert_eq!(app620.last_exit, 2000);

        // Idempotent
        let m3 = merge_playtime_monotone(&m1, &m1);
        assert_eq!(m3.apps, m1.apps);
    }

    #[test]
    fn patch_localconfig_vdf_handles_casing_monotonicity_and_preserves_other_sections() {
        let vdf = concat!(
            "\"UserLocalConfigStore\"\r\n",
            "{\r\n",
            "\t\"friends\"\r\n",
            "\t{\r\n",
            "\t\t\"PersonaName\"\t\t\"PlayerOne\"\r\n",
            "\t}\r\n",
            "\t\"Software\"\r\n",
            "\t{\r\n",
            "\t\t\"Valve\"\r\n",
            "\t\t{\r\n",
            "\t\t\t\"Steam\"\r\n",
            "\t\t\t{\r\n",
            "\t\t\t\t\"Apps\"\r\n",
            "\t\t\t\t{\r\n",
            "\t\t\t\t\t\"620\"\r\n",
            "\t\t\t\t\t{\r\n",
            "\t\t\t\t\t\t\"Playtime\"\t\t\"100\"\r\n",
            "\t\t\t\t\t\t\"Playtime2wks\"\t\t\"50\"\r\n",
            "\t\t\t\t\t\t\"autocloud\"\r\n",
            "\t\t\t\t\t\t{\r\n",
            "\t\t\t\t\t\t\t\"lastlaunch\"\t\t\"1700000000\"\r\n",
            "\t\t\t\t\t\t}\r\n",
            "\t\t\t\t\t}\r\n",
            "\t\t\t\t}\r\n",
            "\t\t\t}\r\n",
            "\t\t}\r\n",
            "\t}\r\n",
            "\t\"WebStorage\"\r\n",
            "\t{\r\n",
            "\t\t\"key\"\t\t\"keep-me\"\r\n",
            "\t}\r\n",
            "}\r\n"
        );

        let entries = vec![PlaytimeAppEntry {
            appid: 620,
            playtime_min: 300,     // higher -> updated
            playtime_2wks_min: 10, // lower -> kept at 50
            playtime_disconnected_min: 0,
            last_played: 1_750_000_000, // missing -> inserted
            last_launch: 0,
            last_exit: 0,
        }];

        let (patched, changes) = patch_localconfig_vdf_str(vdf, &entries);
        assert_eq!(changes, 2);
        assert!(patched.contains("\"Playtime\"\t\t\"300\""));
        assert!(patched.contains("\"Playtime2wks\"\t\t\"50\""));
        assert!(patched.contains("\"LastPlayed\"\t\t\"1750000000\""));
        // Untouched sections preserved byte-for-byte
        assert!(patched.contains("\"PersonaName\"\t\t\"PlayerOne\""));
        assert!(patched.contains("\"lastlaunch\"\t\t\"1700000000\""));
        assert!(patched.contains("\"key\"\t\t\"keep-me\""));
    }

    #[test]
    fn patch_localconfig_vdf_handles_lowercase_apps_and_refuses_when_steam_running() {
        let tmp = TempDir::new().unwrap();
        let vdf_path = tmp.path().join("localconfig.vdf");
        let vdf = "\"UserLocalConfigStore\"\n{\n\t\"apps\"\n\t{\n\t\t\"620\"\n\t\t{\n\t\t\t\"Playtime\"\t\t\"10\"\n\t\t}\n\t}\n}\n";
        fs::write(&vdf_path, vdf).unwrap();

        let entries = vec![PlaytimeAppEntry {
            appid: 620,
            playtime_min: 90,
            ..Default::default()
        }];

        // Refuses when Steam is running
        let err = patch_localconfig_vdf(&vdf_path, &entries, || true).unwrap_err();
        assert!(err.to_string().starts_with("STEAM_RUNNING:"));
        assert_eq!(fs::read_to_string(&vdf_path).unwrap(), vdf);

        // Succeeds when Steam is closed and creates .bak
        let updated = patch_localconfig_vdf(&vdf_path, &entries, || false).unwrap();
        assert_eq!(updated, 1);
        assert!(vdf_path.with_extension("vdf.bak").is_file());
        assert!(fs::read_to_string(&vdf_path)
            .unwrap()
            .contains("\"Playtime\"\t\t\"90\""));
    }
}
