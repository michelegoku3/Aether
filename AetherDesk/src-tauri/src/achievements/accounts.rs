//! Steam account resolution for achievement inspection and editing.

use crate::achievements::state::backup_dir_for_app;
use crate::steam::loginusers::{
    account_id_from_steam_id64, detect_active_steam_id, parse_accounts,
    select_active_steam_id_from_vdf, steam_id64_from_account_id,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AchievementAccountOption {
    pub account_id: u32,
    pub steam_id64: String,
    pub persona_name: String,
    pub is_active: bool,
    pub has_stats_cache: bool,
}

fn scan_cached_accounts_in_dir(dir: &Path, app_id: u32, into: &mut BTreeSet<u32>) {
    let suffix_bin = format!("_{app_id}.bin");
    let suffix_json = format!("_{app_id}.json");
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let text = name.to_string_lossy();
        let Some(rest) = text.strip_prefix("UserGameStats_") else {
            continue;
        };
        let account_str = rest
            .strip_suffix(&suffix_bin)
            .or_else(|| rest.strip_suffix(&suffix_json));
        if let Some(id_text) = account_str {
            if let Ok(account_id) = id_text.parse::<u32>() {
                if account_id != 0 {
                    into.insert(account_id);
                }
            }
        }
    }
}

pub(super) fn resolve_accounts(
    steam_root: &Path,
    data_root: &Path,
    app_id: u32,
    requested_account_id: Option<u32>,
    registry_active_account_id: Option<u32>,
) -> Result<(u32, Vec<AchievementAccountOption>), String> {
    let loginusers_text = fs::read_to_string(steam_root.join("config").join("loginusers.vdf")).ok();
    let login_accounts = loginusers_text
        .as_deref()
        .map(parse_accounts)
        .unwrap_or_default();
    let mut cached_ids = BTreeSet::new();
    scan_cached_accounts_in_dir(
        &steam_root.join("appcache").join("stats"),
        app_id,
        &mut cached_ids,
    );
    scan_cached_accounts_in_dir(
        &backup_dir_for_app(data_root, app_id),
        app_id,
        &mut cached_ids,
    );

    // Build ordered map of known accounts from loginusers.vdf first, then any cached-only ids.
    let mut options: Vec<AchievementAccountOption> = Vec::new();
    let mut seen = BTreeSet::new();

    for acc in &login_accounts {
        let Ok(steam64) = acc.steam_id.parse::<u64>() else {
            continue;
        };
        let Some(acct_id) = account_id_from_steam_id64(steam64) else {
            continue;
        };
        if acct_id == 0 || !seen.insert(acct_id) {
            continue;
        }
        let label = if !acc.persona_name.trim().is_empty() {
            acc.persona_name.clone()
        } else if !acc.account_name.trim().is_empty() {
            acc.account_name.clone()
        } else {
            acct_id.to_string()
        };
        options.push(AchievementAccountOption {
            account_id: acct_id,
            steam_id64: acc.steam_id.clone(),
            persona_name: label,
            is_active: false,
            has_stats_cache: cached_ids.contains(&acct_id),
        });
    }

    for acct_id in cached_ids {
        if seen.insert(acct_id) {
            options.push(AchievementAccountOption {
                account_id: acct_id,
                steam_id64: steam_id64_from_account_id(acct_id),
                persona_name: format!("Account {acct_id}"),
                is_active: false,
                has_stats_cache: true,
            });
        }
    }

    // Active preference: if the VDF defines accounts, pick MostRecent/active within the Steam tree first;
    // only use registry active user when it belongs to this Steam tree or loginusers.vdf is absent.
    let vdf_most_recent = loginusers_text
        .as_deref()
        .and_then(select_active_steam_id_from_vdf)
        .and_then(|s| s.parse::<u64>().ok())
        .and_then(account_id_from_steam_id64);

    let active_id = if let Some(reg_id) = registry_active_account_id {
        if login_accounts.is_empty() || seen.contains(&reg_id) {
            Some(reg_id)
        } else {
            vdf_most_recent.or_else(|| options.first().map(|o| o.account_id))
        }
    } else {
        vdf_most_recent.or_else(|| options.first().map(|o| o.account_id))
    };

    if let Some(aid) = active_id {
        if !seen.contains(&aid) {
            options.insert(
                0,
                AchievementAccountOption {
                    account_id: aid,
                    steam_id64: steam_id64_from_account_id(aid),
                    persona_name: format!("Account {aid}"),
                    is_active: true,
                    has_stats_cache: false,
                },
            );
        }
        for opt in &mut options {
            opt.is_active = opt.account_id == aid;
        }
    }

    let selected = match requested_account_id {
        Some(id) if id != 0 => {
            if !options.iter().any(|o| o.account_id == id) {
                options.push(AchievementAccountOption {
                    account_id: id,
                    steam_id64: steam_id64_from_account_id(id),
                    persona_name: format!("Account {id}"),
                    is_active: false,
                    has_stats_cache: false,
                });
            }
            id
        }
        _ => active_id
            .or_else(|| {
                options
                    .iter()
                    .find(|o| o.has_stats_cache)
                    .map(|o| o.account_id)
            })
            .or_else(|| options.first().map(|o| o.account_id))
            .ok_or_else(|| {
                format!(
                    "NO_ACCOUNT: Could not determine any local Steam account for AppID {app_id}."
                )
            })?,
    };

    Ok((selected, options))
}

pub(super) fn registry_active_account(steam_root: &Path) -> Option<u32> {
    detect_active_steam_id(steam_root).and_then(|(steam64, source)| {
        if source == "registry" {
            steam64
                .parse::<u64>()
                .ok()
                .and_then(account_id_from_steam_id64)
        } else {
            None
        }
    })
}
