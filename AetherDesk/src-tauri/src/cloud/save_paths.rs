//! 3-tier game save path resolver for Cloud Saves.
//!
//! Resolution order for any Steam AppID:
//! 1. **Custom** — user-configured override folders (`custom_save_paths`), which
//!    always take precedence as an explicit override.
//! 2. **SteamUfs** — Steam's AppInfo cache (`appcache/appinfo/*.vdf` v30 or
//!    `appcache/appinfo.vdf` v29: `ufs.savefiles` + `ufs.rootoverrides`) and
//!    `<Steam>/userdata/<acc>/<id>/remote/`.
//! 3. **Ludusavi** — PCGamingWiki manifest fallback via `ludusavi find --steam-id`.
//! 4. **None** — no save paths discovered; only Aether artifacts are synced.
//!
//! Tiers 1 and 2 are injected into `ludusavi/config.yaml` as `customGames`
//! (`AetherApp_<app_id>`) so they inherit zip archiving, conflict hashing, and
//! multi-PC redirect translation.

use crate::cloud::ludusavi::LudusaviCustomGame;
use crate::cloud::redirects::normalize_path;
use crate::cloud::types::{CloudError, SavePathSource};
use crate::steam::appinfo::{AppUfsConfig, UfsRootOverride, UfsSaveFileRule};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Synthetic Ludusavi custom-game name prefix used for Custom and SteamUfs entries.
pub const CUSTOM_GAME_PREFIX: &str = "AetherApp_";

/// Returns the deterministic Ludusavi custom-game name for `app_id`.
pub fn synthetic_custom_game_name(app_id: u32) -> String {
    format!("{CUSTOM_GAME_PREFIX}{app_id}")
}

/// Returns `true` when `name` is a synthetic `AetherApp_<id>` name rather than
/// a PCGamingWiki canonical title.
pub fn is_synthetic_custom_game_name(name: &str) -> bool {
    name.starts_with(CUSTOM_GAME_PREFIX)
}

/// Result of resolving where a game's save files live on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSaveTarget {
    pub source: SavePathSource,
    /// Ludusavi game name (`<canonical>` for `Ludusavi`, `AetherApp_<id>` for
    /// `Custom`/`SteamUfs`, or `None` when no save paths exist).
    pub game_name: Option<String>,
    /// Normalized file/folder/glob entries injected into `ludusavi/config.yaml`
    /// under `customGames` for `Custom` and `SteamUfs`. Empty for `Ludusavi` and `None`.
    pub custom_files: Vec<String>,
}

impl ResolvedSaveTarget {
    /// Builds a `LudusaviCustomGame` entry when this target requires one
    /// (`Custom` or `SteamUfs` with at least one path).
    pub fn to_custom_game(&self) -> Option<LudusaviCustomGame> {
        if self.custom_files.is_empty() {
            return None;
        }
        let name = self.game_name.clone()?;
        Some(LudusaviCustomGame {
            name,
            files: self.custom_files.clone(),
        })
    }
}

/// Windows environment paths used to expand Steam Cloud UFS root tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsPathEnv {
    pub user_profile: String,
    pub local_app_data: String,
    pub local_low_app_data: String,
    pub roaming_app_data: String,
    pub documents: String,
    pub saved_games: String,
    pub all_users_profile: String,
    pub steam_root: String,
    pub account_id: Option<String>,
    pub game_install_dir: Option<String>,
}

impl WindowsPathEnv {
    /// Constructs a `WindowsPathEnv` from the current Windows environment variables.
    pub fn from_system(
        steam_root: &Path,
        account_id: Option<String>,
        game_install_dir: Option<PathBuf>,
    ) -> Self {
        let user_profile = normalize_path(&std::env::var("USERPROFILE").unwrap_or_default());
        let local_app_data = std::env::var("LOCALAPPDATA")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(|v| normalize_path(&v))
            .unwrap_or_else(|| join_norm(&user_profile, "AppData/Local"));
        let local_low_app_data = join_norm(&user_profile, "AppData/LocalLow");
        let roaming_app_data = std::env::var("APPDATA")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(|v| normalize_path(&v))
            .unwrap_or_else(|| join_norm(&user_profile, "AppData/Roaming"));
        let documents = join_norm(&user_profile, "Documents");
        let saved_games = join_norm(&user_profile, "Saved Games");
        let all_users_profile = std::env::var("ALLUSERSPROFILE")
            .or_else(|_| std::env::var("ProgramData"))
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(|v| normalize_path(&v))
            .unwrap_or_else(|| "C:/ProgramData".to_string());

        Self {
            user_profile,
            local_app_data,
            local_low_app_data,
            roaming_app_data,
            documents,
            saved_games,
            all_users_profile,
            steam_root: normalize_path(&steam_root.to_string_lossy()),
            account_id: account_id
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            game_install_dir: game_install_dir
                .map(|p| normalize_path(&p.to_string_lossy()))
                .filter(|s| !s.is_empty()),
        }
    }
}

/// Normalizes and deduplicates user-provided custom save paths (preserving order).
pub fn normalize_custom_paths(raw_paths: &[String]) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for raw in raw_paths {
        let norm = normalize_path(raw);
        if norm.is_empty() {
            continue;
        }
        let key = norm.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(norm);
        }
    }
    out
}

fn join_norm(base: &str, rel: &str) -> String {
    let base_clean = normalize_path(base);
    let rel_clean = rel.trim().replace('\\', "/").trim_matches('/').to_string();
    if base_clean.is_empty() {
        return String::new();
    }
    if rel_clean.is_empty() {
        base_clean
    } else {
        format!("{base_clean}/{rel_clean}")
    }
}

fn override_matches_windows(ov: &UfsRootOverride, rule_root: &str) -> bool {
    if !ov.root.eq_ignore_ascii_case(rule_root.trim()) {
        return false;
    }
    if !ov.os.eq_ignore_ascii_case("windows") {
        return false;
    }
    let cmp = ov.os_compare.trim();
    cmp.is_empty() || cmp == "="
}

fn apply_root_overrides(rule: &UfsSaveFileRule, overrides: &[UfsRootOverride]) -> (String, String) {
    let mut root = rule.root.trim().to_string();
    let mut rel_path = rule.path.trim().replace('\\', "/");

    for ov in overrides {
        if !override_matches_windows(ov, &root) {
            continue;
        }
        if !ov.use_instead.trim().is_empty() {
            root = ov.use_instead.trim().to_string();
        }
        for tf in &ov.path_transforms {
            let find = tf.find.replace('\\', "/");
            let replace = tf.replace.replace('\\', "/");
            if !find.is_empty() {
                rel_path = rel_path.replace(&find, &replace);
            }
        }
        let add = ov.add_path.trim().replace('\\', "/");
        let add_trimmed = add.trim_matches('/');
        if !add_trimmed.is_empty() {
            let rel_trimmed = rel_path.trim_matches('/');
            rel_path = if rel_trimmed.is_empty() {
                add_trimmed.to_string()
            } else {
                format!("{add_trimmed}/{rel_trimmed}")
            };
        }
        // Only apply the first matching Windows override for this rule.
        break;
    }

    (root, rel_path)
}

fn expand_root_token(root: &str, app_id: u32, env: &WindowsPathEnv) -> Option<String> {
    let token = root.trim().to_ascii_lowercase();
    let expanded = match token.as_str() {
        "winappdatalocal" => env.local_app_data.clone(),
        "winappdatalocallow" => env.local_low_app_data.clone(),
        "winappdataroaming" => env.roaming_app_data.clone(),
        "winmydocuments" | "steamclouddocuments" => env.documents.clone(),
        "winsavedgames" => env.saved_games.clone(),
        "windowshome" | "winhome" => env.user_profile.clone(),
        "allusersprofile" | "winprogramdata" => env.all_users_profile.clone(),
        "gameinstall" => env.game_install_dir.clone()?,
        "steamuserbasestorage" => {
            let acc = env.account_id.as_deref()?;
            if env.steam_root.is_empty() {
                return None;
            }
            format!("{}/userdata/{acc}/{app_id}", env.steam_root)
        }
        _ => return None,
    };
    if expanded.is_empty() {
        None
    } else {
        Some(expanded)
    }
}

fn expand_path_placeholders(rel_path: &str, env: &WindowsPathEnv) -> Option<String> {
    let mut out = rel_path.to_string();
    if out.contains("{Steam3AccountID}") {
        let acc = env.account_id.as_deref()?;
        out = out.replace("{Steam3AccountID}", acc);
    }
    if out.contains("{64BitSteamID}") {
        // Unresolved 64-bit SteamID placeholder cannot be matched literally.
        return None;
    }
    Some(out)
}

fn dir_has_any_entry(dir: &Path) -> bool {
    let Ok(mut read_dir) = fs::read_dir(dir) else {
        return false;
    };
    read_dir.next().is_some()
}

/// Resolves Windows save paths/globs from Steam's `appinfo.vdf` UFS section plus
/// `<steam_root>/userdata/<account_id>/<app_id>/remote/` when populated on disk.
pub fn resolve_ufs_windows_paths(
    app_id: u32,
    ufs: Option<&AppUfsConfig>,
    env: &WindowsPathEnv,
) -> Vec<String> {
    let mut raw_paths: Vec<String> = Vec::new();

    if let Some(cfg) = ufs {
        for rule in &cfg.savefiles {
            if !rule.applies_to_windows() {
                continue;
            }
            let (root, rel_raw) = apply_root_overrides(rule, &cfg.root_overrides);
            let Some(base) = expand_root_token(&root, app_id, env) else {
                continue;
            };
            let Some(rel_expanded) = expand_path_placeholders(&rel_raw, env) else {
                continue;
            };
            let dir = join_norm(&base, &rel_expanded);
            if dir.is_empty() {
                continue;
            }
            let pattern = rule.pattern.trim();
            let entry = if pattern.is_empty() || pattern == "*" || pattern == "*.*" {
                dir
            } else if rule.recursive {
                format!("{dir}/**/{pattern}")
            } else {
                format!("{dir}/{pattern}")
            };
            raw_paths.push(entry);
        }
    }

    // Many indie titles use ISteamRemoteStorage (`userdata/<acc>/<id>/remote`)
    // without declaring `ufs.savefiles` in appinfo.vdf.
    if let Some(acc) = env.account_id.as_deref() {
        if !env.steam_root.is_empty() {
            let remote_dir_str = format!("{}/userdata/{acc}/{app_id}/remote", env.steam_root);
            if dir_has_any_entry(Path::new(&remote_dir_str)) {
                raw_paths.push(remote_dir_str);
            }
        }
    }

    normalize_custom_paths(&raw_paths)
}

/// Resolves the save target for `app_id` using the full 3-tier strategy:
/// `Custom` > `SteamUfs` > `Ludusavi` (invoking `ludusavi_finder`) > `None`.
pub fn resolve_save_target_with_finder<F>(
    app_id: u32,
    custom_save_paths: &[String],
    ufs: Option<&AppUfsConfig>,
    env: &WindowsPathEnv,
    ludusavi_finder: F,
) -> Result<ResolvedSaveTarget, CloudError>
where
    F: FnOnce(u32) -> Result<Option<String>, CloudError>,
{
    let custom = normalize_custom_paths(custom_save_paths);
    if !custom.is_empty() {
        return Ok(ResolvedSaveTarget {
            source: SavePathSource::Custom,
            game_name: Some(synthetic_custom_game_name(app_id)),
            custom_files: custom,
        });
    }

    let ufs_paths = resolve_ufs_windows_paths(app_id, ufs, env);
    if !ufs_paths.is_empty() {
        return Ok(ResolvedSaveTarget {
            source: SavePathSource::SteamUfs,
            game_name: Some(synthetic_custom_game_name(app_id)),
            custom_files: ufs_paths,
        });
    }

    if let Some(game_name) = ludusavi_finder(app_id)? {
        let trimmed = game_name.trim();
        if !trimmed.is_empty() {
            return Ok(ResolvedSaveTarget {
                source: SavePathSource::Ludusavi,
                game_name: Some(trimmed.to_string()),
                custom_files: Vec::new(),
            });
        }
    }

    Ok(ResolvedSaveTarget {
        source: SavePathSource::None,
        game_name: None,
        custom_files: Vec::new(),
    })
}

/// Fast, non-blocking 3-tier preview used when rendering the Backup games list
/// without spawning `ludusavi.exe` per game:
/// `Custom` > `SteamUfs` > `Ludusavi` (cached) > `None`.
pub fn resolve_save_target_fast(
    app_id: u32,
    custom_save_paths: &[String],
    cached_ludusavi_name: Option<&str>,
    ufs: Option<&AppUfsConfig>,
    env: &WindowsPathEnv,
) -> ResolvedSaveTarget {
    let custom = normalize_custom_paths(custom_save_paths);
    if !custom.is_empty() {
        return ResolvedSaveTarget {
            source: SavePathSource::Custom,
            game_name: Some(synthetic_custom_game_name(app_id)),
            custom_files: custom,
        };
    }

    let ufs_paths = resolve_ufs_windows_paths(app_id, ufs, env);
    if !ufs_paths.is_empty() {
        return ResolvedSaveTarget {
            source: SavePathSource::SteamUfs,
            game_name: Some(synthetic_custom_game_name(app_id)),
            custom_files: ufs_paths,
        };
    }

    if let Some(name) = cached_ludusavi_name
        .map(str::trim)
        .filter(|s| !s.is_empty() && !is_synthetic_custom_game_name(s))
    {
        return ResolvedSaveTarget {
            source: SavePathSource::Ludusavi,
            game_name: Some(name.to_string()),
            custom_files: Vec::new(),
        };
    }

    ResolvedSaveTarget {
        source: SavePathSource::None,
        game_name: None,
        custom_files: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::steam::appinfo::UfsPathTransform;
    use tempfile::TempDir;

    fn test_env(steam_root: &str, game_install: Option<&str>) -> WindowsPathEnv {
        WindowsPathEnv {
            user_profile: "C:/Users/Alice".to_string(),
            local_app_data: "C:/Users/Alice/AppData/Local".to_string(),
            local_low_app_data: "C:/Users/Alice/AppData/LocalLow".to_string(),
            roaming_app_data: "C:/Users/Alice/AppData/Roaming".to_string(),
            documents: "C:/Users/Alice/Documents".to_string(),
            saved_games: "C:/Users/Alice/Saved Games".to_string(),
            all_users_profile: "C:/ProgramData".to_string(),
            steam_root: steam_root.to_string(),
            account_id: Some("123456".to_string()),
            game_install_dir: game_install.map(str::to_string),
        }
    }

    #[test]
    fn expands_all_windows_ufs_root_tokens_and_patterns() {
        let env = test_env("C:/Steam", Some("D:/SteamLibrary/steamapps/common/MyGame"));
        let ufs = AppUfsConfig {
            name: Some("MyGame".to_string()),
            install_dir: Some("MyGame".to_string()),
            savefiles: vec![
                UfsSaveFileRule {
                    root: "WinAppDataLocal".to_string(),
                    path: "Studio/Game".to_string(),
                    pattern: "*".to_string(),
                    recursive: false,
                    platforms: vec!["Windows".to_string()],
                },
                UfsSaveFileRule {
                    root: "WinAppDataLocalLow".to_string(),
                    path: "Studio/Gamblers Table".to_string(),
                    pattern: "*.sav".to_string(),
                    recursive: true,
                    platforms: vec![],
                },
                UfsSaveFileRule {
                    root: "WinAppDataRoaming".to_string(),
                    path: "RoamingGame".to_string(),
                    pattern: "save.dat".to_string(),
                    recursive: false,
                    platforms: vec!["all".to_string()],
                },
                UfsSaveFileRule {
                    root: "WinMyDocuments".to_string(),
                    path: "My Games/Foo".to_string(),
                    pattern: "*.*".to_string(),
                    recursive: false,
                    platforms: vec![],
                },
                UfsSaveFileRule {
                    root: "WinSavedGames".to_string(),
                    path: "Bar".to_string(),
                    pattern: "".to_string(),
                    recursive: false,
                    platforms: vec![],
                },
                UfsSaveFileRule {
                    root: "gameinstall".to_string(),
                    path: "Saves".to_string(),
                    pattern: "*".to_string(),
                    recursive: false,
                    platforms: vec![],
                },
                UfsSaveFileRule {
                    root: "SteamUserBaseStorage".to_string(),
                    path: "slots".to_string(),
                    pattern: "*".to_string(),
                    recursive: false,
                    platforms: vec![],
                },
                UfsSaveFileRule {
                    root: "SteamCloudDocuments".to_string(),
                    path: "CloudDocs".to_string(),
                    pattern: "*".to_string(),
                    recursive: false,
                    platforms: vec![],
                },
                UfsSaveFileRule {
                    root: "WindowsHome".to_string(),
                    path: ".mygame".to_string(),
                    pattern: "*".to_string(),
                    recursive: false,
                    platforms: vec![],
                },
                UfsSaveFileRule {
                    root: "allusersprofile".to_string(),
                    path: "SharedGame".to_string(),
                    pattern: "*".to_string(),
                    recursive: false,
                    platforms: vec![],
                },
                UfsSaveFileRule {
                    root: "LinuxHome".to_string(),
                    path: ".config/ignored".to_string(),
                    pattern: "*".to_string(),
                    recursive: false,
                    platforms: vec!["Linux".to_string()],
                },
            ],
            root_overrides: vec![],
        };

        let paths = resolve_ufs_windows_paths(3618390, Some(&ufs), &env);
        assert_eq!(
            paths,
            vec![
                "C:/Users/Alice/AppData/Local/Studio/Game",
                "C:/Users/Alice/AppData/LocalLow/Studio/Gamblers Table/**/*.sav",
                "C:/Users/Alice/AppData/Roaming/RoamingGame/save.dat",
                "C:/Users/Alice/Documents/My Games/Foo",
                "C:/Users/Alice/Saved Games/Bar",
                "D:/SteamLibrary/steamapps/common/MyGame/Saves",
                "C:/Steam/userdata/123456/3618390/slots",
                "C:/Users/Alice/Documents/CloudDocs",
                "C:/Users/Alice/.mygame",
                "C:/ProgramData/SharedGame",
            ]
        );
    }

    #[test]
    fn applies_windows_root_overrides_and_path_transforms() {
        let env = test_env("C:/Steam", None);
        let ufs = AppUfsConfig {
            name: Some("OverrideGame".to_string()),
            install_dir: None,
            savefiles: vec![UfsSaveFileRule {
                root: "gameinstall".to_string(),
                path: "saves/profile".to_string(),
                pattern: "*.bin".to_string(),
                recursive: false,
                platforms: vec![],
            }],
            root_overrides: vec![
                UfsRootOverride {
                    root: "gameinstall".to_string(),
                    os: "Linux".to_string(),
                    os_compare: "=".to_string(),
                    use_instead: "LinuxHome".to_string(),
                    add_path: ".local".to_string(),
                    path_transforms: vec![],
                },
                UfsRootOverride {
                    root: "gameinstall".to_string(),
                    os: "Windows".to_string(),
                    os_compare: "=".to_string(),
                    use_instead: "WinMyDocuments".to_string(),
                    add_path: "My Games/OverrideGame".to_string(),
                    path_transforms: vec![UfsPathTransform {
                        find: "saves".to_string(),
                        replace: "Saves".to_string(),
                    }],
                },
            ],
        };

        let paths = resolve_ufs_windows_paths(999, Some(&ufs), &env);
        assert_eq!(
            paths,
            vec!["C:/Users/Alice/Documents/My Games/OverrideGame/Saves/profile/*.bin"]
        );
    }

    #[test]
    fn includes_populated_userdata_remote_directory() {
        let tmp = TempDir::new().unwrap();
        let remote_dir = tmp
            .path()
            .join("userdata")
            .join("123456")
            .join("3618390")
            .join("remote");
        fs::create_dir_all(&remote_dir).unwrap();
        let env = test_env(&normalize_path(&tmp.path().to_string_lossy()), None);

        // Empty remote directory is skipped.
        assert!(resolve_ufs_windows_paths(3618390, None, &env).is_empty());

        // Populated remote directory is included.
        fs::write(remote_dir.join("slot0.sav"), b"data").unwrap();
        let paths = resolve_ufs_windows_paths(3618390, None, &env);
        assert_eq!(paths, vec![normalize_path(&remote_dir.to_string_lossy())]);
    }

    #[test]
    fn resolver_enforces_priority_custom_over_ufs_over_ludusavi_over_none() {
        let env = test_env("C:/Steam", None);
        let ufs = AppUfsConfig {
            savefiles: vec![UfsSaveFileRule {
                root: "WinAppDataLocalLow".to_string(),
                path: "Studio/Game".to_string(),
                pattern: "*".to_string(),
                recursive: false,
                platforms: vec![],
            }],
            ..Default::default()
        };

        // Tier 1: Custom wins even if SteamUfs and Ludusavi would match.
        let mut finder_called = false;
        let t1 = resolve_save_target_with_finder(
            3618390,
            &[r"C:\Custom\Saves\".to_string()],
            Some(&ufs),
            &env,
            |_| {
                finder_called = true;
                Ok(Some("Canonical".to_string()))
            },
        )
        .unwrap();
        assert!(!finder_called);
        assert_eq!(t1.source, SavePathSource::Custom);
        assert_eq!(t1.game_name.as_deref(), Some("AetherApp_3618390"));
        assert_eq!(t1.custom_files, vec!["C:/Custom/Saves"]);

        // Tier 2: SteamUfs wins over Ludusavi when no custom path (finder not invoked).
        let mut finder_called_ufs = false;
        let t2 = resolve_save_target_with_finder(3618390, &[], Some(&ufs), &env, |_| {
            finder_called_ufs = true;
            Ok(Some("Gamblers Table".to_string()))
        })
        .unwrap();
        assert!(!finder_called_ufs);
        assert_eq!(t2.source, SavePathSource::SteamUfs);
        assert_eq!(t2.game_name.as_deref(), Some("AetherApp_3618390"));
        assert_eq!(
            t2.custom_files,
            vec!["C:/Users/Alice/AppData/LocalLow/Studio/Game"]
        );

        // Tier 3: Ludusavi is used as fallback when no SteamUfs paths exist.
        let t3 = resolve_save_target_with_finder(3618390, &[], None, &env, |_| {
            Ok(Some("Gamblers Table".to_string()))
        })
        .unwrap();
        assert_eq!(t3.source, SavePathSource::Ludusavi);
        assert_eq!(t3.game_name.as_deref(), Some("Gamblers Table"));
        assert!(t3.custom_files.is_empty());

        // Tier 4: None when nothing matches.
        let t4 = resolve_save_target_with_finder(3618390, &[], None, &env, |_| Ok(None)).unwrap();
        assert_eq!(t4.source, SavePathSource::None);
        assert_eq!(t4.game_name, None);
        assert!(t4.custom_files.is_empty());

        // Fast preview also enforces Custom > SteamUfs > Ludusavi > None.
        let f1 = resolve_save_target_fast(
            3618390,
            &[r"C:\Custom\Saves\".to_string()],
            Some("Gamblers Table"),
            Some(&ufs),
            &env,
        );
        assert_eq!(f1.source, SavePathSource::Custom);

        let f2 = resolve_save_target_fast(3618390, &[], Some("Gamblers Table"), Some(&ufs), &env);
        assert_eq!(f2.source, SavePathSource::SteamUfs);

        let f3 = resolve_save_target_fast(3618390, &[], Some("Gamblers Table"), None, &env);
        assert_eq!(f3.source, SavePathSource::Ludusavi);
        assert_eq!(f3.game_name.as_deref(), Some("Gamblers Table"));

        let f4 = resolve_save_target_fast(3618390, &[], None, None, &env);
        assert_eq!(f4.source, SavePathSource::None);
    }
}
