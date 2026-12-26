//! `union-crax.ini` generation (UCOnline2 configuration).
//!
//! Typed builder mirroring the sections read by UCOnline2 v1.20.x.
//! Project rules:
//!   * the ini is ALWAYS written next to the running exe (`ini_dir`
//!     computed by detection) — an ini in Unreal game roots would be
//!     silently ignored;
//!   * `[VersionProxy]` auto-enables `LoadDLLsEarly=true` whenever a plugin is
//!     deployed so plugin hooks land before the engine initializes its backend;
//!   * `UnlockAll=true` by default + DLC harvest from `configs.app.ini`
//!     (Goldberg) or numbered folders, with manual `[DLC]` entries merged on top.

use crate::external_tools::fs::walk_files;
use crate::online::deploy::required_plugins;
use crate::online::types::{
    CoherenceOptions, DetectionReport, OnlineEnableRequest, PhotonFlavor, PlayfabOptions,
};
use std::collections::BTreeMap;
use std::path::Path;

/// Runtime key of the shared community coherence project (patch.bat):
/// client-side identifier, publishable; availability not guaranteed.
pub const COHERENCE_SHARED_KEY: &str = "fce1ea692a854b50b9f945ef6aa17758";

/// Shared community PlayFab TitleId (patch.bat `SHARED`, NMS and others).
pub const PLAYFAB_SHARED_TITLE: &str = "1D861F";

/// Harvested DLC entry: (appid, name).
pub type DlcEntry = (String, String);

/// Build the `union-crax.ini` content for a detected game.
pub fn build_ini(
    detection: &DetectionReport,
    request: &OnlineEnableRequest,
    dlc_entries: &[DlcEntry],
) -> String {
    let mut out = String::new();
    push_line(&mut out, "[Settings]");
    push_line(&mut out, &format!("AppId={}", request.spoof_app_id));
    push_line(&mut out, &format!("ogAppId={}", request.og_app_id));
    push_line(&mut out, "PluginsFolder=plugins");
    push_line(
        &mut out,
        &format!("VerboseLog={}", bool_str(request.verbose_log)),
    );
    push_line(
        &mut out,
        &format!("ForceOwnership={}", bool_str(request.force_ownership)),
    );
    push_line(
        &mut out,
        &format!("PassthroughTicket={}", bool_str(request.passthrough_ticket)),
    );
    push_line(
        &mut out,
        &format!("EmulateTicket={}", bool_str(request.emulate_ticket)),
    );
    push_line(
        &mut out,
        &format!(
            "WarnOverlayDisabled={}",
            bool_str(request.warn_overlay_disabled)
        ),
    );
    push_line(&mut out, &format!("SDR={}", bool_str(request.sdr)));
    push_line(
        &mut out,
        &format!("LoadOverlay={}", bool_str(request.load_overlay)),
    );
    push_line(
        &mut out,
        &format!("LogOverlay={}", bool_str(request.log_overlay)),
    );
    push_line(
        &mut out,
        &format!("GetStubbedLol={}", bool_str(request.get_stubbed_lol)),
    );
    push_line(
        &mut out,
        &format!(
            "InventoryAutoGrant={}",
            bool_str(request.inventory_auto_grant)
        ),
    );
    push_line(
        &mut out,
        &format!("RealAppIdEnv={}", bool_str(request.real_app_id_env)),
    );
    push_line(
        &mut out,
        &format!("LocalSaves={}", bool_str(request.local_saves)),
    );
    let client = normalize_client(&request.client);
    if !client.is_empty() {
        push_line(&mut out, &format!("Client={}", single_line(&client)));
    }

    // [DLC] — UnlockAll (UI toggle) + harvested entries + manual overrides.
    push_line(&mut out, "");
    push_line(&mut out, "[DLC]");
    push_line(
        &mut out,
        "; UnlockAll answers any \"do I own this DLC?\" check, for any id, so DLC",
    );
    push_line(&mut out, "; works without knowing what the ids are.");
    push_line(
        &mut out,
        "; The \"appid=name\" lines below are what a game reads when it ENUMERATES",
    );
    push_line(
        &mut out,
        "; its DLC to build a menu. Both work together - UnlockAll is the fallback.",
    );
    push_line(
        &mut out,
        &format!("UnlockAll={}", bool_str(request.unlock_all_dlc)),
    );
    for (id, name) in merge_dlc_entries(dlc_entries, &request.manual_dlc) {
        push_line(&mut out, &format!("{id}={}", single_line(&name)));
    }

    // [VersionProxy] — early-load proxy config (version.dll / winmm.dll).
    let any_plugin = !required_plugins(detection, request).is_empty();
    let load_early = request.load_dlls_early.unwrap_or(any_plugin);
    let sdr_safe = request.sdr;
    if load_early || sdr_safe || !request.require_steam {
        push_line(&mut out, "");
        push_line(&mut out, "[VersionProxy]");
        if load_early {
            push_line(&mut out, "LoadDLLsEarly=true");
        }
        if sdr_safe {
            push_line(&mut out, "SdrSafe=true");
        }
        if !request.require_steam {
            push_line(&mut out, "RequireSteam=false");
        }
    }

    // Photon — only when the plugin was requested (deploy_photon).
    if request.deploy_photon {
        match detection.backends.photon {
            PhotonFlavor::None => {}
            PhotonFlavor::Bolt => {
                push_line(&mut out, "");
                push_line(&mut out, "[Bolt]");
                if request.photon.keep_game_app {
                    push_line(&mut out, "KeepGameApp=1");
                } else {
                    push_line(&mut out, "ForcedAuthType=0");
                }
                if request.photon.verbose_log {
                    push_line(&mut out, "VerboseLog=1");
                }
            }
            PhotonFlavor::Fusion => {
                push_line(&mut out, "");
                push_line(&mut out, "[Fusion]");
                if request.photon.keep_game_app {
                    push_line(&mut out, "KeepGameApp=1");
                } else {
                    push_line(
                        &mut out,
                        &format!(
                            "PhotonAppIdFusion={}",
                            single_line(&request.photon.fusion_guid)
                        ),
                    );
                    if !request.photon.nickname.trim().is_empty() {
                        push_line(
                            &mut out,
                            &format!("Nickname={}", single_line(&request.photon.nickname)),
                        );
                    }
                    push_line(&mut out, "ForcedAuthType=0");
                }
                if request.photon.verbose_log {
                    push_line(&mut out, "VerboseLog=1");
                }
            }
            PhotonFlavor::Realtime => {
                push_line(&mut out, "");
                push_line(&mut out, "[Realtime]");
                if request.photon.keep_game_app {
                    push_line(&mut out, "KeepGameApp=1");
                } else {
                    push_line(
                        &mut out,
                        &format!(
                            "PhotonAppIdRealtime={}",
                            single_line(&request.photon.realtime_guid)
                        ),
                    );
                    if detection.backends.photon_voice {
                        push_line(
                            &mut out,
                            &format!(
                                "PhotonAppIdVoice={}",
                                single_line(&request.photon.voice_guid)
                            ),
                        );
                    }
                    if !request.photon.nickname.trim().is_empty() {
                        push_line(
                            &mut out,
                            &format!("Nickname={}", single_line(&request.photon.nickname)),
                        );
                    }
                    push_line(&mut out, "ForcedAuthType=0");
                }
                if request.photon.verbose_log {
                    push_line(&mut out, "VerboseLog=1");
                }
            }
        }
    }

    // EOS — only when the plugin was requested (deploy_eos_custom).
    if detection.backends.eos && request.deploy_eos_custom {
        push_line(&mut out, "");
        push_line(&mut out, "[EOS]");
        if request.eos.keep_game_app {
            push_line(&mut out, "KeepGameApp=1");
        } else {
            push_line(
                &mut out,
                &format!("ProductId={}", single_line(&request.eos.product_id)),
            );
            push_line(
                &mut out,
                &format!("SandboxId={}", single_line(&request.eos.sandbox_id)),
            );
            push_line(
                &mut out,
                &format!("DeploymentId={}", single_line(&request.eos.deployment_id)),
            );
            push_line(
                &mut out,
                &format!("ClientId={}", single_line(&request.eos.client_id)),
            );
            push_line(
                &mut out,
                &format!("ClientSecret={}", single_line(&request.eos.client_secret)),
            );
        }
        if request.eos.no_presence {
            push_line(&mut out, "NoPresence=1");
        }
        if request.eos.anon_auth {
            push_line(&mut out, "AnonAuth=1");
        }
        if request.eos.steam_accounts {
            push_line(&mut out, "SteamAccounts=1");
        }
        if request.eos.verbose_log {
            push_line(&mut out, "VerboseLog=1");
        }
        if !request.eos.display_name.trim().is_empty() {
            push_line(
                &mut out,
                &format!("DisplayName={}", single_line(&request.eos.display_name)),
            );
        }
    }

    // coherence — ForceGuestLogin + runtime key (own or SHARED).
    if detection.backends.coherence {
        push_line(&mut out, "");
        push_line(&mut out, "[Coherence]");
        push_line(&mut out, "ForceGuestLogin=true");
        let key = coherence_key(&request.coherence);
        push_line(&mut out, &format!("RuntimeKey={}", single_line(&key)));
        if !request.coherence.project_id.trim().is_empty() {
            push_line(
                &mut out,
                &format!("ProjectId={}", single_line(&request.coherence.project_id)),
            );
        }
        push_line(&mut out, "LocalMode=false");
        if request.coherence.launch_replication_server {
            push_line(&mut out, "LaunchReplicationServer=true");
        }
    }

    // PlayFab.
    if detection.backends.playfab {
        push_line(&mut out, "");
        push_line(&mut out, "[PlayFab]");
        if request.playfab.keep_game_title {
            push_line(&mut out, "KeepGameTitle=1");
        }
        let title = playfab_title(&request.playfab);
        if !title.trim().is_empty() || !request.playfab.keep_game_title {
            push_line(&mut out, &format!("TitleId={}", single_line(&title)));
        }
        if request.playfab.verbose_log {
            push_line(&mut out, "VerboseLog=1");
        }
    }

    out
}

/// Parses manual `[DLC]` text (`appid=name` per line; name optional -> `DLC <id>`)
/// and merges it on top of harvested entries so manual values win on conflict.
pub fn merge_dlc_entries(harvested: &[DlcEntry], manual_dlc: &str) -> Vec<DlcEntry> {
    let mut merged: BTreeMap<u32, String> = BTreeMap::new();
    for (id, name) in harvested {
        if let Ok(parsed) = id.trim().parse::<u32>() {
            if parsed > 0 {
                merged.insert(parsed, name.clone());
            }
        }
    }
    for raw in manual_dlc.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        let (id_part, name_part) = match line.split_once('=') {
            Some((id, name)) => (id.trim(), name.trim()),
            None => (line, ""),
        };
        if let Ok(parsed) = id_part.parse::<u32>() {
            if parsed > 0 {
                let name = if name_part.is_empty() {
                    format!("DLC {parsed}")
                } else {
                    name_part.to_string()
                };
                merged.insert(parsed, name);
            }
        }
    }
    merged
        .into_iter()
        .map(|(id, name)| (id.to_string(), name))
        .collect()
}

fn single_line(value: &str) -> String {
    value.replace(['\r', '\n'], "").trim().to_string()
}

/// Final coherence runtime key: the user's own key, or the shared community
/// project's key when `use_shared` is on.
pub fn coherence_key(options: &CoherenceOptions) -> String {
    if options.use_shared {
        COHERENCE_SHARED_KEY.to_string()
    } else {
        options.runtime_key.clone()
    }
}

/// Final PlayFab TitleId: the user's own, a typed `SHARED`, or the community title.
pub fn playfab_title(options: &PlayfabOptions) -> String {
    if options.use_shared || options.title_id.trim().eq_ignore_ascii_case("SHARED") {
        PLAYFAB_SHARED_TITLE.to_string()
    } else {
        options.title_id.clone()
    }
}

/// Accept "017" or "SteamClient017"; return the short form to write
/// in the ini (UCO2 accepts both). Empty when the user pinned nothing.
pub fn normalize_client(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let stripped = trimmed
        .strip_prefix("SteamClient")
        .or_else(|| trimmed.strip_prefix("steamclient"))
        .unwrap_or(trimmed)
        .trim();
    stripped.to_string()
}

/// Harvest DLC from the game, from the same two patch.bat sources:
///   1. first `configs.app.ini` found (Goldberg) — `appid=name` lines;
///   2. otherwise the numerically-named folders in `ini_dir` — `id=DLC id`.
pub fn harvest_dlc(game_root: &Path, ini_dir: &Path) -> Vec<DlcEntry> {
    if let Some(entries) = harvest_from_configs_app_ini(game_root) {
        return entries;
    }
    harvest_from_numeric_dirs(ini_dir)
}

fn harvest_from_configs_app_ini(game_root: &Path) -> Option<Vec<DlcEntry>> {
    let configs = walk_files(game_root).into_iter().find(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .map(|name| name.eq_ignore_ascii_case("configs.app.ini"))
            .unwrap_or(false)
    })?;

    let content = std::fs::read_to_string(&configs).ok()?;
    let entries: Vec<DlcEntry> = content
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let (id, name) = line.split_once('=')?;
            if id.chars().all(|c| c.is_ascii_digit()) && !id.is_empty() {
                Some((id.to_string(), name.trim().to_string()))
            } else {
                None
            }
        })
        .collect();

    if entries.is_empty() {
        None
    } else {
        Some(entries)
    }
}

fn harvest_from_numeric_dirs(ini_dir: &Path) -> Vec<DlcEntry> {
    let Ok(entries) = std::fs::read_dir(ini_dir) else {
        return Vec::new();
    };
    let mut dlc: Vec<DlcEntry> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false)
                && !name.is_empty()
                && name.chars().all(|c| c.is_ascii_digit())
            {
                Some((name.clone(), format!("DLC {name}")))
            } else {
                None
            }
        })
        .collect();
    dlc.sort();
    dlc
}

fn push_line(out: &mut String, line: &str) {
    out.push_str(line);
    out.push_str("\r\n");
}

fn bool_str(value: bool) -> &'static str {
    if value {
        "true"
    } else {
        "false"
    }
}
