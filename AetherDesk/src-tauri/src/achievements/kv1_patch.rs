//! Binary KV1 user-stats patching, progress-stat sync, and JSON mirror formatting.

use super::store::AchievementChange;
use crate::achievements::kv1::{parse_binary, serialize_binary, KvDict, KvDocument, KvValue};
use crate::achievements::schema::{ParsedSchema, SchemaAchievement, StatValueKind};
use crate::steam::loginusers::steam_id64_from_account_id;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn compute_progress_stat_updates(
    schema: &ParsedSchema,
    changes: &[AchievementChange],
    desired_unlocks: &BTreeMap<u32, u32>,
    current_stats: &BTreeMap<u32, f32>,
) -> BTreeMap<u32, (f32, StatValueKind)> {
    let by_id: BTreeMap<u32, &SchemaAchievement> =
        schema.achievements.iter().map(|a| (a.id, a)).collect();

    let mut touched_stats: BTreeMap<u32, (bool, Option<f32>, Option<f32>)> = BTreeMap::new();
    for ch in changes {
        let Some(ach) = by_id.get(&ch.id) else {
            continue;
        };
        let Some(ps) = &ach.progress_stat else {
            continue;
        };
        if ps.max_val <= ps.min_val || schema.achievement_buckets.contains(&ps.stat_id) {
            continue;
        }
        let entry = touched_stats
            .entry(ps.stat_id)
            .or_insert((false, None, None));
        if ch.unlocked {
            entry.0 = true;
        } else {
            entry.1 = Some(entry.1.map_or(ps.max_val, |m| m.min(ps.max_val)));
            entry.2 = Some(entry.2.map_or(ps.min_val, |m| m.min(ps.min_val)));
        }
    }

    let mut updates = BTreeMap::new();
    for (stat_id, (any_unlock_edit, min_relocked_max, relocked_min_val)) in touched_stats {
        let mut highest_unlocked_max: Option<f32> = None;
        let mut min_possible: Option<f32> = None;
        for ach in &schema.achievements {
            let Some(ps) = &ach.progress_stat else {
                continue;
            };
            if ps.stat_id != stat_id || ps.max_val <= ps.min_val {
                continue;
            }
            min_possible = Some(min_possible.map_or(ps.min_val, |m| m.min(ps.min_val)));
            if desired_unlocks.contains_key(&ach.id) {
                highest_unlocked_max =
                    Some(highest_unlocked_max.map_or(ps.max_val, |m| m.max(ps.max_val)));
            }
        }

        let fallback_min = min_possible.unwrap_or(0.0);
        let existing = current_stats.get(&stat_id).copied();
        let current = existing.unwrap_or(fallback_min);

        let next_val = if any_unlock_edit {
            highest_unlocked_max.map(|floor| current.max(floor))
        } else if let Some(relock_threshold) = min_relocked_max {
            match highest_unlocked_max {
                Some(floor) if current >= relock_threshold || current < floor => Some(floor),
                None if current >= relock_threshold => {
                    Some(relocked_min_val.unwrap_or(fallback_min))
                }
                _ => None,
            }
        } else {
            None
        };

        if let Some(val) = next_val {
            if existing != Some(val) {
                let kind = schema.stat_types.get(&stat_id).copied().unwrap_or_else(|| {
                    if val.fract() != 0.0 {
                        StatValueKind::Float
                    } else {
                        StatValueKind::Int
                    }
                });
                updates.insert(stat_id, (val, kind));
            }
        }
    }

    updates
}

fn clamp_f32_to_i32(val: f32) -> i32 {
    if !val.is_finite() {
        return 0;
    }
    let clamped = f64::from(val)
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX));
    #[allow(clippy::cast_possible_truncation)] // clamped to exact i32 bounds above
    {
        clamped as i32
    }
}

fn encode_stat_kv_value(val: f32, existing: Option<&KvValue>, fallback: StatValueKind) -> KvValue {
    match existing {
        Some(KvValue::Float32(_)) => KvValue::Float32(val),
        Some(KvValue::Int32(_)) => KvValue::Int32(clamp_f32_to_i32(val)),
        _ => match fallback {
            StatValueKind::Float => KvValue::Float32(val),
            StatValueKind::Int => KvValue::Int32(clamp_f32_to_i32(val)),
        },
    }
}

pub(super) fn raw_stat_bits(val: f32, existing: Option<&KvValue>, fallback: StatValueKind) -> u32 {
    match encode_stat_kv_value(val, existing, fallback) {
        KvValue::Float32(f) => f.to_bits(),
        KvValue::Int32(n) => n as u32,
        _ => unreachable!("encode_stat_kv_value only yields Float32 or Int32"),
    }
}

pub fn patch_user_stats_kv1(
    existing_bytes: Option<&[u8]>,
    achievement_buckets: &BTreeSet<u32>,
    desired_unlocks: &BTreeMap<u32, u32>,
    changed_buckets: &BTreeSet<u32>,
    desired_stats: &BTreeMap<u32, (f32, StatValueKind)>,
) -> Result<Vec<u8>, String> {
    let mut doc = match existing_bytes {
        Some(bytes) if !bytes.is_empty() => parse_binary(bytes)?,
        _ => KvDocument {
            root: KvDict {
                entries: vec![(
                    "cache".to_string(),
                    KvValue::Dict(KvDict {
                        entries: vec![
                            ("crc".to_string(), KvValue::Int32(0)),
                            ("PendingChanges".to_string(), KvValue::Int32(1)),
                        ],
                    }),
                )],
            },
            has_outer_end: true,
        },
    };

    // Determine all achievement buckets that must be synchronized:
    // anything edited plus any existing achievement bucket in cache.
    let mut target_buckets = changed_buckets.clone();
    if let Some(cache) = doc.root.get_dict("cache") {
        for (k, _) in &cache.entries {
            if let Ok(bucket_id) = k.parse::<u32>() {
                if achievement_buckets.contains(&bucket_id) {
                    target_buckets.insert(bucket_id);
                }
            }
        }
    }

    let cache = doc.root.get_or_insert_dict_mut("cache");
    cache.set("crc", KvValue::Int32(0));
    cache.set("PendingChanges", KvValue::Int32(1));

    for bucket_id in target_buckets {
        let mut mask: u32 = 0;
        let mut bucket_times: BTreeMap<u32, u32> = BTreeMap::new();
        for bit in 0..32u32 {
            let aid = bucket_id * 32 + bit;
            if let Some(&ts) = desired_unlocks.get(&aid) {
                mask |= 1u32 << bit;
                if ts > 0 {
                    bucket_times.insert(bit, ts);
                }
            }
        }

        let bucket_key = bucket_id.to_string();
        let bucket_dict = cache.get_or_insert_dict_mut(&bucket_key);
        let prev_data = match bucket_dict.get("data") {
            Some(KvValue::Int32(n)) => *n as u32,
            _ => 0,
        };
        let had_pending = bucket_dict.get("pendingbits").is_some();
        let prev_pending = match bucket_dict.get("pendingbits") {
            Some(KvValue::Int32(n)) => *n as u32,
            _ => 0,
        };

        // Keep previously pending bits that remain unlocked, add newly unlocked bits,
        // and strictly clear any relocked bits from both `data` and `pendingbits`.
        let newly_added = mask & !prev_data;
        let next_pending = (prev_pending & mask) | newly_added;

        bucket_dict.set("data", KvValue::Int32(mask as i32));
        if had_pending || next_pending != 0 {
            bucket_dict.set("pendingbits", KvValue::Int32(next_pending as i32));
        }
        if bucket_dict.get("state").is_none() {
            bucket_dict.set("state", KvValue::Int32(2));
        }

        let times_dict = bucket_dict.get_or_insert_dict_mut("AchievementTimes");
        // Drop any timestamps for bits that are no longer unlocked, then write/keep unlocked timestamps.
        times_dict.entries.retain(|(bit_key, _)| {
            bit_key
                .parse::<u32>()
                .ok()
                .map(|b| b < 32 && (mask & (1u32 << b)) != 0)
                .unwrap_or(true)
        });
        for (bit, ts) in bucket_times {
            let bit_key = bit.to_string();
            let clamped = ts.min(i32::MAX as u32) as i32;
            times_dict.set(bit_key, KvValue::Int32(clamped));
        }
    }

    for (&stat_id, &(val, schema_kind)) in desired_stats {
        if achievement_buckets.contains(&stat_id) {
            continue;
        }
        let stat_key = stat_id.to_string();
        let stat_dict = cache.get_or_insert_dict_mut(&stat_key);
        let next_kv = encode_stat_kv_value(val, stat_dict.get("data"), schema_kind);
        stat_dict.set("data", next_kv);
        if stat_dict.get("state").is_none() {
            stat_dict.set("state", KvValue::Int32(2));
        }
    }

    Ok(serialize_binary(&doc))
}

pub(super) fn build_mirror_json(
    app_id: u32,
    account_id: u32,
    unlocked: &BTreeMap<u32, u32>,
    preserved_stats: &BTreeMap<u32, u32>,
    now_unix: u32,
) -> String {
    let steam64 = steam_id64_from_account_id(account_id);
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str("  \"_format\": \"aether-achievement-mirror-v1\",\n");
    out.push_str("  \"_note\": \"snapshot synced by AetherDesk; rebuild the .bin with Tools/achievement_decoder.py rebuild\",\n");
    out.push_str(&format!("  \"appid\": {app_id},\n"));
    out.push_str(&format!("  \"account_id\": {account_id},\n"));
    out.push_str(&format!("  \"steamid64\": {steam64},\n"));
    out.push_str(&format!("  \"updated\": \"unix:{now_unix}\",\n"));
    out.push_str(&format!("  \"updated_unix\": {now_unix},\n"));
    out.push_str("  \"achievements\": [\n");
    let total = unlocked.len();
    for (idx, (&id, &unlock_time)) in unlocked.iter().enumerate() {
        let bucket = id / 32;
        let bit = id % 32;
        let comma = if idx + 1 < total { "," } else { "" };
        out.push_str(&format!(
            "    {{\"id\": {id}, \"unlock_time\": {unlock_time}, \"unlocked_at\": \"{}\", \"bucket\": {bucket}, \"bit\": {bit}}}{comma}\n",
            if unlock_time != 0 {
                format!("unix:{unlock_time}")
            } else {
                "unknown".to_string()
            }
        ));
    }
    out.push_str("  ],\n");
    out.push_str("  \"stats\": [\n");
    let st_total = preserved_stats.len();
    for (idx, (&sid, &val)) in preserved_stats.iter().enumerate() {
        let comma = if idx + 1 < st_total { "," } else { "" };
        out.push_str(&format!(
            "    {{\"sid\": {sid}, \"value\": {val}}}{comma}\n"
        ));
    }
    out.push_str("  ]\n}\n");
    out
}
