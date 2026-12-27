//! Transactional achievement editor and account resolver.
//!
//! Commits changes across all three synchronized locations:
//!   1. `<AetherData>/backup/<appid>/achievements/UserGameStats_<account>_<appid>.json`
//!   2. `<AetherData>/backup/<appid>/achievements/UserGameStats_<account>_<appid>.bin`
//!   3. `<Steam>/appcache/stats/UserGameStats_<account>_<appid>.bin`
//!
//! Updating both backup and Steam cache intentionally keeps counts in sync so
//! AetherDLL's monotone guard (`SteamStatsCache.cpp`) never reverts explicit relocks.

pub use super::accounts::AchievementAccountOption;
use super::accounts::{registry_active_account, resolve_accounts};
use super::kv1_patch::{
    build_mirror_json, compute_progress_stat_updates, patch_user_stats_kv1, raw_stat_bits,
};
use crate::achievements::kv1::parse_binary;
use crate::achievements::schema::{
    load_schema_for_app, resolve_icon_urls, ParsedSchema, SchemaSource,
};
use crate::achievements::state::{
    backup_user_bin_path, backup_user_json_path, load_reconciled_user_state, parse_backup_json,
    parse_user_stats_bin, steam_user_bin_path, StateSources,
};
use crate::core::state_io::write_atomic;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const STEAM_RUNNING_ACHIEVEMENTS_ERROR: &str =
    "STEAM_RUNNING: Steam is currently running. Close Steam completely before saving achievement changes.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AchievementChange {
    pub id: u32,
    pub unlocked: bool,
    pub unlock_time: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AchievementProgressView {
    pub current: f32,
    pub min: f32,
    pub max: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AchievementItemView {
    pub id: u32,
    pub bucket: u32,
    pub bit: u32,
    pub api_name: String,
    pub name: String,
    pub description: String,
    pub hidden: bool,
    pub unlocked: bool,
    pub unlock_time: u32,
    pub icon_urls: Vec<String>,
    pub icon_gray_urls: Vec<String>,
    pub progress: Option<AchievementProgressView>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameAchievementsSnapshot {
    pub app_id: u32,
    pub game_name: String,
    pub schema_version: i32,
    pub schema_source: SchemaSource,
    pub lua_managed: bool,
    pub save_warning_dismissed: bool,
    pub account_id: u32,
    pub accounts: Vec<AchievementAccountOption>,
    pub unlocked_count: usize,
    pub total_count: usize,
    pub sources: StateSources,
    pub achievements: Vec<AchievementItemView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveAchievementsReport {
    pub app_id: u32,
    pub account_id: u32,
    pub unlocked_after: usize,
    pub total_count: usize,
    pub applied_unlocks: usize,
    pub applied_relocks: usize,
    pub lua_managed: bool,
}

pub fn is_app_lua_managed(steam_root: &Path, app_id: u32) -> bool {
    steam_root
        .join("config")
        .join("stplug-in")
        .join(format!("{app_id}.lua"))
        .is_file()
}

pub fn now_unix_seconds() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u32::try_from(d.as_secs().min(u64::from(u32::MAX))).ok())
        .unwrap_or(0)
}

pub fn inspect_game_achievements(
    steam_root: &Path,
    data_root: &Path,
    app_id: u32,
    requested_account_id: Option<u32>,
) -> Result<GameAchievementsSnapshot, String> {
    if app_id == 0 {
        return Err("A valid AppID is required to inspect achievements.".to_string());
    }
    let reg_active = registry_active_account(steam_root);
    let schema = load_schema_for_app(steam_root, data_root, app_id)?;
    let (account_id, accounts) = resolve_accounts(
        steam_root,
        data_root,
        app_id,
        requested_account_id,
        reg_active,
    )?;
    let state = load_reconciled_user_state(
        steam_root,
        data_root,
        app_id,
        account_id,
        &schema.achievement_buckets,
        &schema.stat_types,
    );
    let lua_managed = is_app_lua_managed(steam_root, app_id);

    let mut unlocked_count = 0usize;
    let mut achievements = Vec::with_capacity(schema.achievements.len());
    for item in &schema.achievements {
        let unlock_time = state.unlocked.get(&item.id).copied();
        let unlocked = unlock_time.is_some();
        if unlocked {
            unlocked_count += 1;
        }
        let progress = item
            .progress_stat
            .as_ref()
            .map(|ps| AchievementProgressView {
                current: state.stat_values.get(&ps.stat_id).copied().unwrap_or(0.0),
                min: ps.min_val,
                max: ps.max_val,
            });
        achievements.push(AchievementItemView {
            id: item.id,
            bucket: item.bucket,
            bit: item.bit,
            api_name: item.api_name.clone(),
            name: item.name.clone(),
            description: item.description.clone(),
            hidden: item.hidden,
            unlocked,
            unlock_time: unlock_time.unwrap_or(0),
            icon_urls: resolve_icon_urls(app_id, &item.icon),
            icon_gray_urls: resolve_icon_urls(app_id, &item.icon_gray),
            progress,
        });
    }

    let game_name = schema.game_name.unwrap_or_else(|| format!("App {app_id}"));

    crate::desk_log_info!(
        "achievements",
        "Inspect complete app_id={} account_id={} lua_managed={} unlocked={}/{} source={:?}",
        app_id,
        account_id,
        lua_managed,
        unlocked_count,
        achievements.len(),
        schema.source
    );

    Ok(GameAchievementsSnapshot {
        app_id,
        game_name,
        schema_version: schema.version,
        schema_source: schema.source,
        lua_managed,
        save_warning_dismissed: false,
        account_id,
        accounts,
        unlocked_count,
        total_count: achievements.len(),
        sources: state.sources,
        achievements,
    })
}

struct FileRollback {
    path: PathBuf,
    previous: Option<Vec<u8>>,
}

impl FileRollback {
    fn capture(path: PathBuf) -> Result<Self, String> {
        let previous = match fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("Cannot snapshot {}: {e}", path.display())),
        };
        Ok(Self { path, previous })
    }

    fn restore(&self) {
        match &self.previous {
            Some(bytes) => {
                if let Err(err) = write_atomic(&self.path, bytes) {
                    crate::desk_log_warn!(
                        "achievements",
                        "Rollback failed for {}: {}",
                        self.path.display(),
                        err
                    );
                }
            }
            None => {
                if self.path.exists() {
                    if let Err(err) = fs::remove_file(&self.path) {
                        crate::desk_log_warn!(
                            "achievements",
                            "Rollback remove failed for {}: {}",
                            self.path.display(),
                            err
                        );
                    }
                }
            }
        }
    }
}

struct CommitContext<'a> {
    steam_root: &'a Path,
    data_root: &'a Path,
    app_id: u32,
    account_id: u32,
    changes: &'a [AchievementChange],
    allow_steam_kill: bool,
    now_unix: u32,
    steam_gate_fn: fn(&Path, bool) -> Result<(), String>,
}

fn collect_preserved_stats(
    steam_bytes: Option<&[u8]>,
    backup_bytes: Option<&[u8]>,
    backup_json_path: &Path,
    schema: &ParsedSchema,
) -> BTreeMap<u32, u32> {
    let mut preserved_stats = BTreeMap::new();
    if let Some(bytes) = steam_bytes.or(backup_bytes) {
        if let Ok(parsed) = parse_user_stats_bin(bytes, &schema.achievement_buckets) {
            preserved_stats = parsed.raw_stats;
        }
    }
    if let Ok(text) = fs::read_to_string(backup_json_path) {
        if let Ok(parsed_json) = parse_backup_json(&text) {
            for (sid, val) in parsed_json.stats {
                if !schema.achievement_buckets.contains(&sid) {
                    preserved_stats.entry(sid).or_insert(val);
                }
            }
        }
    }
    preserved_stats
}

fn commit_three_targets<F>(
    backup_json_path: &Path,
    backup_bin_path: &Path,
    steam_bin_path: &Path,
    mirror_json: &[u8],
    patched_bin: &[u8],
    mut write_fn: F,
) -> Result<(), String>
where
    F: FnMut(&Path, &[u8]) -> Result<(), String>,
{
    if let Some(parent) = backup_json_path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            format!(
                "Failed to create achievement backup folder {}: {e}",
                parent.display()
            )
        })?;
    }
    if let Some(parent) = steam_bin_path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            format!(
                "Failed to create Steam stats cache folder {}: {e}",
                parent.display()
            )
        })?;
    }

    let rb_json = FileRollback::capture(backup_json_path.to_path_buf())?;
    let rb_bbin = FileRollback::capture(backup_bin_path.to_path_buf())?;
    let rb_sbin = FileRollback::capture(steam_bin_path.to_path_buf())?;

    if let Err(err) = write_fn(backup_json_path, mirror_json) {
        crate::desk_log_warn!("achievements", "Commit aborted on backup JSON write: {err}");
        return Err(err);
    }
    if let Err(err) = write_fn(backup_bin_path, patched_bin) {
        crate::desk_log_warn!("achievements", "Commit aborted on backup BIN write: {err}");
        rb_json.restore();
        return Err(err);
    }
    if let Err(err) = write_fn(steam_bin_path, patched_bin) {
        crate::desk_log_warn!(
            "achievements",
            "Commit aborted on Steam BIN write (rolling back backups): {err}"
        );
        rb_bbin.restore();
        rb_json.restore();
        rb_sbin.restore();
        return Err(err);
    }
    Ok(())
}

pub fn commit_achievement_changes_blocking(
    steam_root: &Path,
    data_root: &Path,
    app_id: u32,
    account_id: u32,
    changes: &[AchievementChange],
    allow_steam_kill: bool,
    now_unix: u32,
    steam_gate_fn: fn(&Path, bool) -> Result<(), String>,
) -> Result<SaveAchievementsReport, String> {
    let ctx = CommitContext {
        steam_root,
        data_root,
        app_id,
        account_id,
        changes,
        allow_steam_kill,
        now_unix,
        steam_gate_fn,
    };
    commit_achievement_changes_with_writer(&ctx, write_atomic)
}

fn commit_achievement_changes_with_writer<F>(
    ctx: &CommitContext<'_>,
    write_fn: F,
) -> Result<SaveAchievementsReport, String>
where
    F: FnMut(&Path, &[u8]) -> Result<(), String>,
{
    let CommitContext {
        steam_root,
        data_root,
        app_id,
        account_id,
        changes,
        allow_steam_kill,
        now_unix,
        steam_gate_fn,
    } = *ctx;

    if app_id == 0 || account_id == 0 {
        return Err("Valid AppID and Steam account ID are required.".to_string());
    }
    if changes.is_empty() {
        return Err("No achievement changes were requested.".to_string());
    }

    let schema = load_schema_for_app(steam_root, data_root, app_id)?;
    let valid_ids: BTreeSet<u32> = schema.achievements.iter().map(|a| a.id).collect();
    for ch in changes {
        if !valid_ids.contains(&ch.id) {
            return Err(format!(
                "Achievement id {} is not defined in schema for AppID {app_id}.",
                ch.id
            ));
        }
    }

    // 1. Refuse or close Steam BEFORE reading final live disk state / patching.
    steam_gate_fn(steam_root, allow_steam_kill)?;

    // 2. Post-close fresh read: catches any flush Steam wrote just before exiting.
    let steam_bin_path = steam_user_bin_path(steam_root, account_id, app_id);
    let backup_bin_path = backup_user_bin_path(data_root, account_id, app_id);
    let backup_json_path = backup_user_json_path(data_root, account_id, app_id);

    let steam_bytes = fs::read(&steam_bin_path).ok().filter(|b| !b.is_empty());
    let backup_bytes = fs::read(&backup_bin_path).ok().filter(|b| !b.is_empty());
    let reconciled = load_reconciled_user_state(
        steam_root,
        data_root,
        app_id,
        account_id,
        &schema.achievement_buckets,
        &schema.stat_types,
    );

    let mut desired_unlocks = reconciled.unlocked;
    let current_stats = reconciled.stat_values;
    let mut changed_buckets = BTreeSet::new();
    let mut applied_unlocks = 0usize;
    let mut applied_relocks = 0usize;

    for ch in changes {
        changed_buckets.insert(ch.id / 32);
        let was_unlocked = desired_unlocks.contains_key(&ch.id);
        if ch.unlocked {
            let ts = ch
                .unlock_time
                .filter(|&t| t > 0)
                .or_else(|| desired_unlocks.get(&ch.id).copied().filter(|&t| t > 0))
                .unwrap_or(now_unix);
            desired_unlocks.insert(ch.id, ts);
            if !was_unlocked {
                applied_unlocks += 1;
            }
        } else if desired_unlocks.remove(&ch.id).is_some() {
            applied_relocks += 1;
        }
    }

    let desired_stats =
        compute_progress_stat_updates(&schema, changes, &desired_unlocks, &current_stats);
    let mut preserved_stats = collect_preserved_stats(
        steam_bytes.as_deref(),
        backup_bytes.as_deref(),
        &backup_json_path,
        &schema,
    );

    // Patch from steam_bytes if present & valid, else fallback to backup_bytes, else fresh KV1 cache.
    let base_bytes = match steam_bytes.as_deref() {
        Some(b) if parse_binary(b).is_ok() => Some(b),
        _ => match backup_bytes.as_deref() {
            Some(b) if parse_binary(b).is_ok() => Some(b),
            _ => None,
        },
    };

    if !desired_stats.is_empty() {
        let base_doc = base_bytes.and_then(|b| parse_binary(b).ok());
        let base_cache = base_doc.as_ref().and_then(|d| d.root.get_dict("cache"));
        let mut summary = Vec::with_capacity(desired_stats.len());
        for (&stat_id, &(val, schema_kind)) in &desired_stats {
            let existing_kv = base_cache
                .and_then(|c| c.get_dict(&stat_id.to_string()))
                .and_then(|d| d.get("data"));
            preserved_stats.insert(stat_id, raw_stat_bits(val, existing_kv, schema_kind));
            let prev_display = current_stats
                .get(&stat_id)
                .map(|v| format!("{v}"))
                .unwrap_or_else(|| "none".to_string());
            summary.push(format!("{stat_id}:{prev_display}->{val}({schema_kind:?})"));
        }
        crate::desk_log_info!(
            "achievements",
            "Syncing {} progress stat bucket(s) for app_id={}: [{}]",
            desired_stats.len(),
            app_id,
            summary.join(", ")
        );
    }

    let patched_bin = patch_user_stats_kv1(
        base_bytes,
        &schema.achievement_buckets,
        &desired_unlocks,
        &changed_buckets,
        &desired_stats,
    )?;
    let mirror_json = build_mirror_json(
        app_id,
        account_id,
        &desired_unlocks,
        &preserved_stats,
        now_unix,
    );

    // 3. Capture rollback state and commit atomically across all 3 targets.
    commit_three_targets(
        &backup_json_path,
        &backup_bin_path,
        &steam_bin_path,
        mirror_json.as_bytes(),
        &patched_bin,
        write_fn,
    )?;

    let lua_managed = is_app_lua_managed(steam_root, app_id);
    crate::desk_log_info!(
        "achievements",
        "Committed achievement changes app_id={} account_id={} unlocked={}/{} +unlocks={} -relocks={} lua_managed={} bin_bytes={}",
        app_id,
        account_id,
        desired_unlocks.len(),
        schema.achievements.len(),
        applied_unlocks,
        applied_relocks,
        lua_managed,
        patched_bin.len()
    );

    Ok(SaveAchievementsReport {
        app_id,
        account_id,
        unlocked_after: desired_unlocks.len(),
        total_count: schema.achievements.len(),
        applied_unlocks,
        applied_relocks,
        lua_managed,
    })
}

pub fn default_steam_gate(steam_root: &Path, allow_steam_kill: bool) -> Result<(), String> {
    crate::core::steam_process::ensure_steam_closed_with_message(
        steam_root,
        allow_steam_kill,
        STEAM_RUNNING_ACHIEVEMENTS_ERROR,
        "saving achievement changes",
    )
}

#[cfg(test)]
#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
