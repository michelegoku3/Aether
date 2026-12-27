use crate::manifest::pins::LuaManifestRowIssue;
use regex::Regex;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledSteamGame {
    pub id: u32,
    pub name: String,
    pub app_id: String,
    pub install_dir: String,
    pub library_path: String,
    pub game_path: String,
    pub installed: bool,
    /// Steam is still writing this app's content (`StateFlags` says so).
    /// Mutually exclusive with `installed`: a game is either complete,
    /// in flight, or absent/incomplete from Steam.
    pub installing: bool,
    /// Steam holds an `appmanifest` for this App ID, regardless of whether the
    /// content is complete, being written, or neither (a cancelled or paused
    /// first download). Local imports reuse Steam's own folder from it.
    #[serde(skip)]
    pub manifest_present: bool,
    pub image_url: String,
    pub hero_image_url: String,
    /// Malformed `setManifestid` lines found in this game's Lua while scanning.
    ///
    /// A single bad line makes AetherDLL reject the **whole file**, so the game
    /// silently loses every depot override. The scanner reads each Lua anyway,
    /// so the diagnosis travels with the card (red marker + editable popup)
    /// instead of requiring a second per-game command.
    pub lua_issues: Vec<LuaManifestRowIssue>,
}

impl InstalledSteamGame {
    /// True when Steam holds an `appmanifest` for this App ID: the content is
    /// complete, still being written, or neither (a cancelled first download).
    ///
    /// This is "Steam knows this app and its real install folder" — the
    /// meaning the Library's install scan derives from the ACF — and it is what
    /// callers that only need the folder need, never `installed` alone.
    pub fn has_appmanifest(&self) -> bool {
        self.manifest_present
    }
}

#[derive(Debug, Clone)]
pub struct SteamLibraryScanner {
    steam_path: PathBuf,
}

/// Install-state projection of one Steam `appmanifest_*.acf`, without the
/// Library scan's Lua reads.
///
/// It carries exactly what `scan_installed_games` derives from an ACF, so the
/// filesystem watcher can invalidate the Library when — and only when — the
/// install state a user can see actually changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamInstallEntry {
    pub install_dir: String,
    pub library_path: String,
    pub installed: bool,
    /// Steam is actively writing the content. Kept beside `installed` because
    /// "installing" and "neither" both have `installed == false`: the watcher
    /// must still see the transition so the badge disappears without Refresh.
    pub installing: bool,
}

#[derive(Debug, Clone)]
struct AppManifest {
    app_id: u32,
    name: String,
    install_dir: String,
    library_path: PathBuf,
    game_path: PathBuf,
    /// Steam's `AppState.StateFlags`, when the key is present and numeric.
    state_flags: Option<u64>,
}

/// Steam's own AppState flags that decide whether the content is complete or
/// Steam is actively writing/removing it.
///
/// `Fully Installed` (0x4) is set only once Steam has written the content.
/// `Update Required` (0x2) marks a queued/in-flight install or update.
/// `Update Paused` (0x200) means Steam is **not** writing right now: a
/// cancelled first download and a deliberately paused one both leave it set,
/// while a paused update keeps `Fully Installed`, so the game stays playable.
/// `Uninstalling`/`Uninstalled` mean the content is going away, whatever the
/// other bits say.
const STATE_FLAG_UNINSTALLED: u64 = 0x1;
const STATE_FLAG_UPDATE_REQUIRED: u64 = 0x2;
const STATE_FLAG_FULLY_INSTALLED: u64 = 0x4;
const STATE_FLAG_UPDATE_PAUSED: u64 = 0x200;
const STATE_FLAG_UNINSTALLING: u64 = 0x800;
const STATE_FLAG_UPDATE_STOPPING: u64 = 0x80_0000;

/// Mutually exclusive install state derived from Steam's `appmanifest_*.acf`
/// `StateFlags`.
///
/// Keeping this as an enum makes the impossible `(installed=true,
/// installing=true)` combination unrepresentable while preserving the wire
/// fields `installed` and `installing` for existing IPC consumers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteamInstallState {
    NotInstalled,
    Installing,
    Installed,
}

impl SteamInstallState {
    /// Derives the install state from Steam's `StateFlags`.
    ///
    /// A missing or zero value keeps the game as `Installed` so pinned games
    /// with minimal manifests are never hidden.
    pub fn from_state_flags(state_flags: Option<u64>) -> Self {
        match state_flags {
            None | Some(0) => Self::Installed,
            Some(flags) => {
                if flags & (STATE_FLAG_UNINSTALLED | STATE_FLAG_UNINSTALLING) != 0 {
                    Self::NotInstalled
                } else if flags & STATE_FLAG_FULLY_INSTALLED != 0 {
                    Self::Installed
                } else if flags & STATE_FLAG_UPDATE_REQUIRED != 0 {
                    let writing =
                        flags & (STATE_FLAG_UPDATE_PAUSED | STATE_FLAG_UPDATE_STOPPING) == 0;
                    if writing {
                        Self::Installing
                    } else {
                        Self::NotInstalled
                    }
                } else {
                    Self::Installed
                }
            }
        }
    }

    pub const fn as_flags(self) -> (bool, bool) {
        match self {
            Self::NotInstalled => (false, false),
            Self::Installing => (false, true),
            Self::Installed => (true, false),
        }
    }
}

fn steam_install_state(state_flags: Option<u64>) -> (bool, bool) {
    SteamInstallState::from_state_flags(state_flags).as_flags()
}

#[derive(Debug, Clone)]
struct LuaEntry {
    app_id: u32,
    name: Option<String>,
    /// Malformed pins of this Lua (empty for a healthy file).
    lua_issues: Vec<LuaManifestRowIssue>,
}

/// Target game row for Home search and DLC management: covers both
/// Lua-managed games and legitimately owned Steam-installed games.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SteamDlcTargetGame {
    pub id: u32,
    pub name: String,
    pub app_id: String,
    pub install_dir: String,
    pub library_path: String,
    pub game_path: String,
    pub installed: bool,
    pub installing: bool,
    pub has_lua: bool,
    pub is_dlc_only_lua: bool,
}

/// Steamworks Common Redistributables (not a playable game).
const STEAMWORKS_REDIST_APP_ID: u32 = 228_980;

impl SteamLibraryScanner {
    pub fn new(steam_path: impl Into<PathBuf>) -> Self {
        // Normalize at the boundary: every consumer stores/uses the same
        // canonical root, so a quoted/padded-but-valid path works everywhere.
        // Callers are still expected to strict-validate at command entry for
        // actionable errors; the scanner itself stays infallible by design.
        let normalized =
            crate::steam::resolve::normalize_steam_path(&steam_path.into().to_string_lossy());
        Self {
            steam_path: PathBuf::from(normalized),
        }
    }

    /// Returns every game represented by a Lua file in Steam/config/stplug-in.
    ///
    /// ACF files are used only as installation metadata. This means a game appears in
    /// Library as soon as Aether/LumaCore has a Lua for it, and the install state is
    /// driven independently by Steam's `appmanifest_*.acf` files: `installed` when
    /// Steam reports the content complete, `installing` while it is still writing it.
    /// The game folder is never inspected: Steam leaves it behind (empty, or holding
    /// leftover crack files) after an uninstall.
    pub fn scan_installed_games(&self) -> Vec<InstalledSteamGame> {
        let libraries = self.discover_libraries();
        let installed_manifests = self.scan_appmanifests(&libraries);
        let lua_entries = self.scan_lua_entries();
        let mut seen = HashSet::new();
        let mut games = Vec::new();

        for lua in lua_entries {
            if !seen.insert(lua.app_id) {
                continue;
            }

            let manifest = installed_manifests.get(&lua.app_id);
            // Steam's StateFlags is the only reliable "content complete" signal:
            // the install folder survives an uninstall and a fresh install
            // populates it only at the end.
            let (installed, installing) = manifest
                .map(|manifest| steam_install_state(manifest.state_flags))
                .unwrap_or((false, false));
            let name = manifest
                .and_then(|manifest| Self::safe_display_name(&manifest.name))
                .or(lua.name)
                .unwrap_or_else(|| Self::fallback_app_name(lua.app_id));

            games.push(InstalledSteamGame {
                id: lua.app_id,
                name,
                app_id: lua.app_id.to_string(),
                install_dir: manifest.map(|m| m.install_dir.clone()).unwrap_or_default(),
                library_path: manifest
                    .map(|m| m.library_path.display().to_string())
                    .unwrap_or_default(),
                game_path: manifest
                    .map(|m| m.game_path.display().to_string())
                    .unwrap_or_default(),
                installed,
                installing,
                manifest_present: manifest.is_some(),
                // Never guess a CDN filename. Modern Steam assets are hashed;
                // unhashed library_600x900 / header.jpg either 404 or the UI
                // treats a landscape fallback as a "hero" in the capsule slot.
                // Real URLs come from IStoreBrowseService/GetItems.
                image_url: String::new(),
                hero_image_url: String::new(),
                lua_issues: lua.lua_issues,
            });
        }

        games.sort_by_key(|a| a.name.to_lowercase());
        games
    }

    /// App ID -> install projection for every ACF the scanner accepts.
    ///
    /// Reads only appmanifests (one small file each): the caller is the
    /// filesystem watcher, which compares successive projections on every
    /// event and must not pay for Lua parsing. Download progress never changes
    /// the result — the fields kept here are exactly the ones the Library
    /// exposes, and `installed` is Steam's own "content complete" flag.
    pub fn install_projection(&self) -> BTreeMap<u32, SteamInstallEntry> {
        let libraries = self.discover_libraries();
        self.scan_appmanifests(&libraries)
            .into_iter()
            .map(|(app_id, manifest)| {
                let (installed, installing) = steam_install_state(manifest.state_flags);
                (
                    app_id,
                    SteamInstallEntry {
                        install_dir: manifest.install_dir,
                        library_path: manifest.library_path.display().to_string(),
                        installed,
                        installing,
                    },
                )
            })
            .collect()
    }

    /// Returns every Steam-installed game across all discovered library folders
    /// merged with `stplug-in/*.lua` metadata so Home can target owned Steam
    /// games as well as Lua-managed games.
    pub fn scan_all_dlc_targets(&self) -> Vec<SteamDlcTargetGame> {
        let libraries = self.discover_libraries();
        let installed_manifests = self.scan_appmanifests(&libraries);
        let lua_entries = self.scan_lua_entries();
        let mut lua_map: HashMap<u32, Option<String>> = HashMap::new();
        for lua in lua_entries {
            lua_map.entry(lua.app_id).or_insert(lua.name);
        }

        let plugin_dir = self.steam_path.join("config").join("stplug-in");
        let mut seen = HashSet::new();
        let mut targets = Vec::new();

        // 1. Every app with a Steam ACF manifest (owned or Lua-installed).
        for (app_id, manifest) in &installed_manifests {
            if *app_id == 0 || *app_id == STEAMWORKS_REDIST_APP_ID || !seen.insert(*app_id) {
                continue;
            }
            let (installed, installing) = steam_install_state(manifest.state_flags);
            let has_lua = lua_map.contains_key(app_id);
            let is_dlc_only_lua = if has_lua {
                fs::read_to_string(plugin_dir.join(format!("{app_id}.lua")))
                    .map(|c| crate::dlc::lua_doc::inspect_dlc_lua(&c, *app_id).is_dlc_only)
                    .unwrap_or(false)
            } else {
                false
            };
            let name = Self::safe_display_name(&manifest.name)
                .or_else(|| lua_map.get(app_id).cloned().flatten())
                .unwrap_or_else(|| Self::fallback_app_name(*app_id));

            targets.push(SteamDlcTargetGame {
                id: *app_id,
                name,
                app_id: app_id.to_string(),
                install_dir: manifest.install_dir.clone(),
                library_path: manifest.library_path.display().to_string(),
                game_path: manifest.game_path.display().to_string(),
                installed,
                installing,
                has_lua,
                is_dlc_only_lua,
            });
        }

        // 2. Remaining Lua-only games without an ACF yet.
        for (app_id, lua_name) in lua_map {
            if app_id == 0 || !seen.insert(app_id) {
                continue;
            }
            let is_dlc_only_lua = fs::read_to_string(plugin_dir.join(format!("{app_id}.lua")))
                .map(|c| crate::dlc::lua_doc::inspect_dlc_lua(&c, app_id).is_dlc_only)
                .unwrap_or(false);
            let name = lua_name.unwrap_or_else(|| Self::fallback_app_name(app_id));
            targets.push(SteamDlcTargetGame {
                id: app_id,
                name,
                app_id: app_id.to_string(),
                install_dir: String::new(),
                library_path: String::new(),
                game_path: String::new(),
                installed: false,
                installing: false,
                has_lua: true,
                is_dlc_only_lua,
            });
        }

        targets.sort_by_key(|a| a.name.to_lowercase());
        targets
    }

    /// Returns every Steam library folder discovered from the configured Steam
    /// path and `libraryfolders.vdf`. Used by the antivirus exclusion command to
    /// ensure crack files written into any library are not quarantined.
    pub fn discover_library_paths(&self) -> Vec<PathBuf> {
        self.discover_libraries()
    }

    fn scan_appmanifests(&self, libraries: &[PathBuf]) -> HashMap<u32, AppManifest> {
        let mut manifests = HashMap::new();

        for library in libraries {
            let steamapps = library.join("steamapps");
            let Ok(entries) = fs::read_dir(&steamapps) else {
                continue;
            };

            for entry in entries.flatten() {
                let path = entry.path();
                if !Self::is_appmanifest(&path) {
                    continue;
                }

                if let Some(manifest) = Self::parse_appmanifest(&path, library) {
                    manifests.entry(manifest.app_id).or_insert(manifest);
                }
            }
        }

        manifests
    }

    fn scan_lua_entries(&self) -> Vec<LuaEntry> {
        let plugin_dir = self.steam_path.join("config").join("stplug-in");
        let Ok(entries) = fs::read_dir(plugin_dir) else {
            return Vec::new();
        };

        entries
            .flatten()
            .filter_map(|entry| Self::parse_lua_entry(&entry.path()))
            .collect()
    }

    fn parse_lua_entry(path: &Path) -> Option<LuaEntry> {
        if path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| !ext.eq_ignore_ascii_case("lua"))
            .unwrap_or(true)
        {
            return None;
        }

        let app_id = path.file_stem()?.to_str()?.parse::<u32>().ok()?;
        let content = fs::read_to_string(path).ok()?;
        let name = Self::extract_game_name_from_lua(&content);
        // Diagnosis for the whole file: AetherDLL's setmanifestid binding
        // raises on the first malformed call and the script engine rolls the
        // file back, so one bad line disables every depot of this game.
        let lua_issues = crate::manifest::pins::invalid_manifest_rows(&content);

        Some(LuaEntry {
            app_id,
            name,
            lua_issues,
        })
    }

    fn extract_game_name_from_lua(content: &str) -> Option<String> {
        for line in content.lines() {
            let trimmed = line.trim();
            let Some(comment) = trimmed.strip_prefix("--") else {
                continue;
            };

            let candidate = comment.trim();
            if let Some(name) = Self::safe_display_name(candidate) {
                return Some(name);
            }
        }

        None
    }

    fn safe_display_name(candidate: &str) -> Option<String> {
        let name = candidate
            .trim()
            .trim_matches(['-', '=', '*', '#', '/', '\\', ' ']);

        if name.is_empty() || name.len() > 120 || name.chars().count() < 2 {
            return None;
        }

        if name
            .chars()
            .all(|ch| ch.is_ascii_digit() || ch.is_whitespace())
        {
            return None;
        }

        let lower = name.to_lowercase();
        if Self::is_lua_metadata_comment(&lower) || Self::looks_like_url(&lower) {
            return None;
        }

        let symbol_count = name
            .chars()
            .filter(|ch| !ch.is_alphanumeric() && !ch.is_whitespace())
            .count();
        if symbol_count > name.chars().count().saturating_div(3).max(6) {
            return None;
        }

        Some(name.to_string())
    }

    fn fallback_app_name(app_id: u32) -> String {
        format!("App ID {}", app_id)
    }

    fn looks_like_url(lower: &str) -> bool {
        lower.contains("://")
            || lower.contains("www.")
            || lower.contains(".com")
            || lower.contains(".net")
            || lower.contains(".org")
    }

    fn is_lua_metadata_comment(lower_comment: &str) -> bool {
        const METADATA_PREFIXES: &[&str] = &[
            "created:",
            "website:",
            "url:",
            "source:",
            "total depots:",
            "total dlcs:",
            "shared depots:",
            "blacklisted depots:",
            "depot ",
            "main application",
            "main app depots",
            "dlcs with dedicated depots",
            "generated",
            "manifest",
            "setmanifestid",
            "addappid",
            "addappid",
        ];

        const METADATA_FRAGMENTS: &[&str] = &[
            " lua ",
            " lua and manifest",
            "'s lua",
            "manifest created",
            "depotcache",
            "steam config",
            "stplug-in",
            "luma",
            "sff",
            "creamapi",
            "decryption key",
            "unlock",
            "depot id",
            "manifest id",
            "branch:",
            "buildid",
            "password",
            "token",
        ];

        lower_comment.starts_with("--")
            || METADATA_PREFIXES
                .iter()
                .any(|prefix| lower_comment.starts_with(prefix))
            || METADATA_FRAGMENTS
                .iter()
                .any(|fragment| lower_comment.contains(fragment))
    }

    fn discover_libraries(&self) -> Vec<PathBuf> {
        let mut libraries = Vec::new();
        Self::push_unique_existing_dir(&mut libraries, self.steam_path.clone());

        // Every extra library is resolved transitively from each discovered
        // `steamapps/libraryfolders.vdf` — no separate "active library"
        // configuration is needed (nor kept).
        let mut index = 0;
        while index < libraries.len() {
            let library = libraries[index].clone();
            for extra in Self::parse_libraryfolders(&library) {
                Self::push_unique_existing_dir(&mut libraries, extra);
            }
            index += 1;
        }

        libraries
    }

    fn push_unique_existing_dir(libraries: &mut Vec<PathBuf>, path: PathBuf) {
        if !path.is_dir() {
            return;
        }

        let normalized = Self::normalize_path(&path);
        let already_present = libraries
            .iter()
            .any(|existing| Self::normalize_path(existing) == normalized);

        if !already_present {
            libraries.push(path);
        }
    }

    fn normalize_path(path: &Path) -> String {
        path.to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_lowercase()
    }

    fn parse_libraryfolders(steam_root: &Path) -> Vec<PathBuf> {
        let path = steam_root.join("steamapps").join("libraryfolders.vdf");
        let Ok(content) = fs::read_to_string(path) else {
            return Vec::new();
        };

        let Ok(re) = Regex::new(r#"(?i)"path"\s+"([^"]+)""#) else {
            return Vec::new();
        };

        re.captures_iter(&content)
            .filter_map(|captures| captures.get(1))
            .map(|value| PathBuf::from(value.as_str().replace("\\\\", "\\")))
            .collect()
    }

    fn is_appmanifest(path: &Path) -> bool {
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            return false;
        };

        file_name.starts_with("appmanifest_") && file_name.ends_with(".acf")
    }

    fn parse_appmanifest(path: &Path, library_path: &Path) -> Option<AppManifest> {
        let content = fs::read_to_string(path).ok()?;
        let app_id = Self::capture_vdf_value(&content, "appid")?
            .parse::<u32>()
            .ok()?;
        let name = Self::capture_vdf_value(&content, "name").unwrap_or_default();
        let install_dir = Self::capture_vdf_value(&content, "installdir")?;
        // Optional by design: an ACF without a parseable StateFlags keeps the
        // game as installed instead of inventing an "installing" state.
        let state_flags = Self::capture_vdf_value(&content, "StateFlags")
            .and_then(|raw| raw.trim().parse::<u64>().ok());

        if install_dir.trim().is_empty() {
            return None;
        }

        let game_path = library_path
            .join("steamapps")
            .join("common")
            .join(&install_dir);

        Some(AppManifest {
            app_id,
            name,
            install_dir,
            library_path: library_path.to_path_buf(),
            game_path,
            state_flags,
        })
    }

    pub(crate) fn capture_vdf_value(content: &str, key: &str) -> Option<String> {
        let escaped_key = regex::escape(key);
        let pattern = format!(r#"(?i)"{}"\s+"([^"]*)""#, escaped_key);
        let re = Regex::new(&pattern).ok()?;
        re.captures(content)
            .and_then(|captures| captures.get(1))
            .map(|value| value.as_str().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steam_install_state_never_emits_both_installed_and_installing() {
        let cases = [
            (None, SteamInstallState::Installed, (true, false)),
            (Some(0), SteamInstallState::Installed, (true, false)),
            (
                Some(STATE_FLAG_FULLY_INSTALLED),
                SteamInstallState::Installed,
                (true, false),
            ),
            (
                Some(STATE_FLAG_UPDATE_REQUIRED),
                SteamInstallState::Installing,
                (false, true),
            ),
            (
                Some(STATE_FLAG_UPDATE_REQUIRED | STATE_FLAG_UPDATE_PAUSED),
                SteamInstallState::NotInstalled,
                (false, false),
            ),
            (
                Some(STATE_FLAG_UPDATE_REQUIRED | STATE_FLAG_UPDATE_STOPPING),
                SteamInstallState::NotInstalled,
                (false, false),
            ),
            (
                Some(STATE_FLAG_UNINSTALLED | STATE_FLAG_FULLY_INSTALLED),
                SteamInstallState::NotInstalled,
                (false, false),
            ),
            (
                Some(STATE_FLAG_UNINSTALLING | STATE_FLAG_UPDATE_REQUIRED),
                SteamInstallState::NotInstalled,
                (false, false),
            ),
        ];

        for (flags, expected_state, expected_pair) in cases {
            let state = SteamInstallState::from_state_flags(flags);
            assert_eq!(state, expected_state, "flags={flags:?}");
            let (installed, installing) = state.as_flags();
            assert!(!(installed && installing));
            assert_eq!((installed, installing), expected_pair);
        }
    }
}
