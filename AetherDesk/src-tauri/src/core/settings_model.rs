//! Settings model: `AppSettings`, load-health flags, serde defaults,
//! normalization and currency helpers. Pure data + string logic, no I/O and
//! no Tauri types, so it stays unit-testable in isolation. Persistence lives
//! in the sibling `settings_repository` module.
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct AppSettings {
    // ---- Aether -----------------------------------------------------------
    /// Enables WebView developer tools when supported by the build/runtime.
    #[serde(default)]
    pub enable_webview_devtools: bool,
    /// When true, testing releases (`tdesk-*` / `tdll-*`) are also considered
    /// for updates and take priority over stable ones. Off by default so normal
    /// users never see testing builds. The UI shows these as red update dots.
    #[serde(default)]
    pub enable_test_updates: bool,
    /// When true, latest-version downloads comment setManifestid pins after
    /// installing the Lua so Steam can keep the game updated. Specific-version
    /// downloads intentionally ignore this setting. It is disabled by default
    /// because unauthenticated Steam request-code access no longer provides
    /// reliable automatic updates or Workshop behavior.
    #[serde(default = "default_false")]
    pub download_games_with_updates_on: bool,

    // ---- Steam ------------------------------------------------------------
    #[serde(default = "default_steam_path")]
    pub steam_path: String,
    // NOTE: no `active_library` field. Library discovery already resolves
    // every folder transitively from `libraryfolders.vdf`, so a separate
    // "active library" setting was dead configuration (never exposed in the
    // UI, always empty). Old settings.json files carrying the key still parse:
    // serde ignores unknown fields by default.
    /// Custom game name displayed to friends on Steam (game_extra_info).
    #[serde(default)]
    pub custom_game_name: String,
    /// Cosmetic Steam library banner: write `AppState.LastOwner` for the
    /// appids in `library_banner_appids`, so the app details page shows
    /// "From the library of <library_banner_steamid>". Purely visual; the DLL
    /// applies it on the next Steam start. All other managed apps keep the
    /// owner entry removed.
    #[serde(default)]
    pub library_banner_enabled: bool,
    /// Appids that opt into the banner (unique, ascending).
    #[serde(default)]
    pub library_banner_appids: Vec<u32>,
    /// Decimal SteamID64 shown as the library owner. Empty = disabled.
    #[serde(default)]
    pub library_banner_steamid: String,
    /// When true, AetherCore injects an "Add" / "Added" button into Steam Store
    /// game pages via CEF CDP and invokes AetherDesk headless to install the
    /// game using the top priority provider.
    #[serde(default)]
    pub steam_store_add_button: bool,

    // ---- Providers --------------------------------------------------------
    #[serde(default)]
    pub hubcap_api_key: String,
    /// Ryuu API key for `generator.ryuu.lol`. No validation endpoint,
    /// so an empty string means "not configured" and any non-empty is saved verbatim.
    /// Limit is 50 uses per day (enforced server-side).
    #[serde(default)]
    pub ryuu_api_key: String,
    /// When false (default), DepotBox is hidden from Store download sources and
    /// its API key input is collapsed in Settings.
    #[serde(default)]
    pub show_depotbox_source: bool,
    /// DepotBox download API key for `depotbox.lol`. No validation endpoint,
    /// so any non-empty value is saved verbatim. Unrelated to
    /// `build_details_token`, which belongs to the `depotbox.org` build details
    /// source used by version switching.
    #[serde(default)]
    pub depotbox_api_key: String,

    // ---- Store ------------------------------------------------------------
    /// When false (default), DLC-like rows are filtered out of store search
    /// results (SFF structural rule set via batched Steam GetItems). When true,
    /// the Hubcap-only tail is shown unfiltered. `#[serde(default)]` keeps old
    /// settings.json files parseable and preserves the "hidden" default.
    #[serde(default)]
    pub show_store_dlcs: bool,
    /// When false, rows Steam flags as `unlisted` (delisted games) are
    /// filtered out of store search results. Default TRUE (visible, white
    /// border): unlisted classics like GTA SA or Dark Souls PTDE are exactly
    /// what people search a manifest tool for.
    #[serde(default = "default_true")]
    pub show_store_delisted: bool,
    /// When false, rows tagged NSFW (Steam sexual content descriptors or name
    /// heuristic) are filtered out of store search results. Default TRUE
    /// (visible, pink border): the custom serde default is required because
    /// `#[serde(default)]` alone would read missing fields as `false` when
    /// parsing older settings.json files.
    #[serde(default = "default_true")]
    pub show_store_nsfw: bool,
    /// Show a Steam Store front page in Store when no search query is active.
    #[serde(default = "default_true")]
    pub show_store_front_games: bool,
    /// Criterion used by the Store front page (`trending`, `latest`, ...).
    #[serde(default = "default_store_front_filter")]
    pub store_front_filter: String,
    /// Preferred Steam store currency for prices shown in Store/Info.
    /// Values are intentionally small and map to Steam country codes:
    /// `eur` -> IT, `usd` -> US, `jpy` -> JP.
    #[serde(default = "default_store_currency")]
    pub store_currency: String,

    // ---- Appearance -------------------------------------------------------
    /// When true, the frontend injects `AetherData/config/custom.css` as a
    /// `<style id="aether-custom-css">` after the default theme.
    /// Default `false` — no file I/O unless the user opts in.
    #[serde(default)]
    pub custom_css_enabled: bool,
    /// Explicitly chosen theme file name inside `config/themes/`.
    /// Empty means "use the first detected theme" (sorted by name).
    #[serde(default)]
    pub theme_selected_file: String,
    /// Personal wallpaper displayed behind AetherDesk content.
    #[serde(default)]
    pub personal_wallpaper_enabled: bool,
    /// Wallpaper image opacity percentage (0..=100).
    #[serde(default = "default_wallpaper_opacity")]
    pub personal_wallpaper_opacity: u8,
    /// Explicitly chosen wallpaper file name inside `config/wallpapers/`.
    /// Empty means "use the first detected wallpaper" (sorted by name).
    #[serde(default)]
    pub wallpaper_selected_file: String,
    /// Use a custom window icon from `config/icons/`.
    #[serde(default)]
    pub custom_icon_enabled: bool,
    /// Explicitly chosen icon file name inside `config/icons/`.
    #[serde(default)]
    pub icon_selected_file: String,
    /// Enables the alternate backdrop-focused game card layout.
    #[serde(default)]
    pub use_alternative_game_cards: bool,
    /// Backdrop image opacity (0..=100) of the alternative game cards.
    #[serde(default = "default_alt_cards_opacity")]
    pub alternative_cards_opacity: u8,
    /// Backdrop fade-out toward the bottom (0..=100) of the alternative game cards.
    #[serde(default = "default_alt_cards_fade")]
    pub alternative_cards_fade: u8,

    // ---- Cloud Saves ------------------------------------------------------
    /// Enables Cloud Saves orchestration and per-game sync controls.
    #[serde(default)]
    pub cloud_saves_enabled: bool,
    /// Selected cloud storage provider identifier (e.g. `drive`, `onedrive`, `dropbox`, `s3`, `webdav`, `local`).
    #[serde(default)]
    pub cloud_provider: String,
    /// Remote name configured inside AetherDesk's isolated `rclone.conf`.
    #[serde(default = "default_cloud_remote_name")]
    pub cloud_remote_name: String,
    /// Base directory path on the configured remote.
    #[serde(default = "default_cloud_remote_path")]
    pub cloud_remote_path: String,
    /// Automatically backs up and uploads a managed game when it exits.
    #[serde(default = "default_true")]
    pub cloud_auto_sync_on_exit: bool,
    /// Opt-out toggle for game save files managed by Ludusavi.
    #[serde(default = "default_true")]
    pub cloud_include_saves: bool,
    /// Opt-out toggle for Aether achievement mirrors and Steam stats caches.
    #[serde(default = "default_true")]
    pub cloud_include_achievements: bool,
    /// Opt-out toggle for Aether playtime mirrors and `localconfig.vdf` playtime sync.
    #[serde(default = "default_true")]
    pub cloud_include_playtime: bool,
    /// Opt-out toggle for backed-up `.lua` and `.manifest` files.
    #[serde(default = "default_true")]
    pub cloud_include_lua_manifests: bool,
    /// Number of pre-restore local safety snapshots retained per game.
    #[serde(default = "default_cloud_safety_retention")]
    pub cloud_safety_retention: u32,

    // ---- Internal state (not shown in Settings) ---------------------------
    /// Set to true once the user has been asked (and handled) the Windows
    /// Defender exclusion prompt, so it never shows again (install or update).
    /// `#[serde(default)]` keeps old settings.json files parseable.
    #[serde(default)]
    pub antivirus_exclusion_done: bool,
    /// Set to true once the user checks "Don't show up again" on the
    /// achievements save confirmation warning modal.
    #[serde(default)]
    pub achievements_save_warning_dismissed: bool,
    /// Records that the one-time safe-default migration for the update policy
    /// has been applied. This lives in settings.json so the migration does not
    /// depend on a standalone filesystem sentinel.
    #[serde(default)]
    pub download_updates_default_off_migrated: bool,
    /// Records that the Store front default moved from `upcoming` to `latest`.
    /// Without it, a settings file written under the old default would keep
    /// opening the Store on the previous criterion forever.
    #[serde(default)]
    pub store_front_latest_migrated: bool,
}

/// Health of a settings load, for UI banners. Serialized camelCase for IPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsLoadFlags {
    /// Nothing on disk yet (first run): defaults are expected, not alarming.
    pub fresh: bool,
    /// A stored state existed but could not be read: safe defaults are in
    /// use and the UI should say so instead of silently masking it.
    pub corrupt_fallback: bool,
}

/// Single source of truth for plain defaults: serde providers below and
/// `impl Default` both read these, so fresh installs and old settings.json
/// files can never disagree.
const DEFAULT_ALT_CARDS_OPACITY: u8 = 100;
const DEFAULT_ALT_CARDS_FADE: u8 = 20;
const DEFAULT_STORE_CURRENCY: &str = "eur";
const DEFAULT_STORE_FRONT_FILTER: &str = "latest";
const DEFAULT_WALLPAPER_OPACITY: u8 = 20;
const DEFAULT_CLOUD_REMOTE_NAME: &str = "aether-cloud";
const DEFAULT_CLOUD_REMOTE_PATH: &str = "AetherCloud";

/// Serde default provider for the alt-cards backdrop opacity.
fn default_alt_cards_opacity() -> u8 {
    DEFAULT_ALT_CARDS_OPACITY
}

/// Serde default provider for the alt-cards bottom fade.
fn default_alt_cards_fade() -> u8 {
    DEFAULT_ALT_CARDS_FADE
}

/// Serde default provider for boolean settings that ship enabled.
fn default_true() -> bool {
    true
}

fn default_false() -> bool {
    false
}

fn default_steam_path() -> String {
    // Fresh installs get the auto-detected installation when one exists,
    // else the historical location (see `steam::resolve`).
    crate::steam::resolve::default_steam_path()
}

fn default_store_currency() -> String {
    DEFAULT_STORE_CURRENCY.to_string()
}

fn default_store_front_filter() -> String {
    DEFAULT_STORE_FRONT_FILTER.to_string()
}

fn default_wallpaper_opacity() -> u8 {
    DEFAULT_WALLPAPER_OPACITY
}

fn default_cloud_remote_name() -> String {
    DEFAULT_CLOUD_REMOTE_NAME.to_string()
}

fn default_cloud_remote_path() -> String {
    DEFAULT_CLOUD_REMOTE_PATH.to_string()
}

fn default_cloud_safety_retention() -> u32 {
    5
}

/// Major Steam store currencies (ISO 4217, lowercase) offered by the UI.
/// Unknown values fall back to EUR everywhere (normalize + country map +
/// cache key), so the frontend can never poison the store queries.
pub fn normalize_store_currency(value: &str) -> String {
    let code = value.trim().to_lowercase();
    match code.as_str() {
        "eur" | "usd" | "gbp" | "jpy" | "ars" | "brl" | "cad" | "aud" | "chf" | "cny" | "krw"
        | "inr" | "mxn" | "rub" | "try" | "pln" | "sek" | "nok" | "dkk" | "nzd" | "sgd" | "hkd"
        | "twd" | "thb" | "myr" | "idr" | "php" | "ils" | "aed" | "sar" | "clp" | "cop" | "pen"
        | "uah" | "kzt" | "vnd" | "zar" => code,
        _ => "eur".to_string(),
    }
}

pub fn steam_country_code_for_currency(value: &str) -> &'static str {
    match normalize_store_currency(value).as_str() {
        "usd" => "US",
        "gbp" => "GB",
        "jpy" => "JP",
        "ars" => "AR",
        "brl" => "BR",
        "cad" => "CA",
        "aud" => "AU",
        "chf" => "CH",
        "cny" => "CN",
        "krw" => "KR",
        "inr" => "IN",
        "mxn" => "MX",
        "rub" => "RU",
        "try" => "TR",
        "pln" => "PL",
        "sek" => "SE",
        "nok" => "NO",
        "dkk" => "DK",
        "nzd" => "NZ",
        "sgd" => "SG",
        "hkd" => "HK",
        "twd" => "TW",
        "thb" => "TH",
        "myr" => "MY",
        "idr" => "ID",
        "php" => "PH",
        "ils" => "IL",
        "aed" => "AE",
        "sar" => "SA",
        "clp" => "CL",
        "cop" => "CO",
        "pen" => "PE",
        "uah" => "UA",
        "kzt" => "KZ",
        "vnd" => "VN",
        "zar" => "ZA",
        _ => "IT", // "eur" + anything unknown
    }
}

pub fn cache_version_with_currency(app_version: &str, currency: &str) -> String {
    format!(
        "{}|currency={}",
        app_version,
        normalize_store_currency(currency)
    )
}

pub fn normalize_store_front_filter(value: &str) -> String {
    match value.trim().to_lowercase().as_str() {
        "latest" => "latest".to_string(),
        "top_sellers" | "topsellers" => "top_sellers".to_string(),
        "upcoming" => "upcoming".to_string(),
        "popular_upcoming" | "popularcomingsoon" => "popular_upcoming".to_string(),
        "discounts" | "specials" => "discounts".to_string(),
        _ => "trending".to_string(),
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            enable_webview_devtools: false,
            enable_test_updates: false,
            download_games_with_updates_on: false,
            steam_path: default_steam_path(),
            custom_game_name: String::new(),
            library_banner_enabled: false,
            library_banner_appids: Vec::new(),
            library_banner_steamid: String::new(),
            steam_store_add_button: false,
            hubcap_api_key: String::new(),
            ryuu_api_key: String::new(),
            show_depotbox_source: false,
            depotbox_api_key: String::new(),
            show_store_dlcs: false,
            show_store_delisted: true,
            show_store_nsfw: true,
            show_store_front_games: true,
            store_front_filter: default_store_front_filter(),
            store_currency: default_store_currency(),
            custom_css_enabled: false,
            theme_selected_file: String::new(),
            personal_wallpaper_enabled: false,
            personal_wallpaper_opacity: default_wallpaper_opacity(),
            wallpaper_selected_file: String::new(),
            custom_icon_enabled: false,
            icon_selected_file: String::new(),
            use_alternative_game_cards: false,
            alternative_cards_opacity: default_alt_cards_opacity(),
            alternative_cards_fade: default_alt_cards_fade(),
            cloud_saves_enabled: false,
            cloud_provider: String::new(),
            cloud_remote_name: default_cloud_remote_name(),
            cloud_remote_path: default_cloud_remote_path(),
            cloud_auto_sync_on_exit: true,
            cloud_include_saves: true,
            cloud_include_achievements: true,
            cloud_include_playtime: true,
            cloud_include_lua_manifests: true,
            cloud_safety_retention: default_cloud_safety_retention(),
            antivirus_exclusion_done: false,
            achievements_save_warning_dismissed: false,
            download_updates_default_off_migrated: false,
            store_front_latest_migrated: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `settings.json` reads top-to-bottom like the Settings screen: the field
    /// declaration order is the on-disk key order, so pin it here to keep a
    /// future field move from silently breaking the UI/JSON alignment.
    #[test]
    fn serialized_keys_follow_the_settings_screen() {
        const EXPECTED: &[&str] = &[
            "enable_webview_devtools",
            "enable_test_updates",
            "download_games_with_updates_on",
            "steam_path",
            "custom_game_name",
            "library_banner_enabled",
            "library_banner_appids",
            "library_banner_steamid",
            "steam_store_add_button",
            "hubcap_api_key",
            "ryuu_api_key",
            "show_depotbox_source",
            "depotbox_api_key",
            "show_store_dlcs",
            "show_store_delisted",
            "show_store_nsfw",
            "show_store_front_games",
            "store_front_filter",
            "store_currency",
            "custom_css_enabled",
            "theme_selected_file",
            "personal_wallpaper_enabled",
            "personal_wallpaper_opacity",
            "wallpaper_selected_file",
            "custom_icon_enabled",
            "icon_selected_file",
            "use_alternative_game_cards",
            "alternative_cards_opacity",
            "alternative_cards_fade",
            "cloud_saves_enabled",
            "cloud_provider",
            "cloud_remote_name",
            "cloud_remote_path",
            "cloud_auto_sync_on_exit",
            "cloud_include_saves",
            "cloud_include_achievements",
            "cloud_include_playtime",
            "cloud_include_lua_manifests",
            "cloud_safety_retention",
            "antivirus_exclusion_done",
            "achievements_save_warning_dismissed",
            "download_updates_default_off_migrated",
            "store_front_latest_migrated",
        ];

        let json =
            serde_json::to_string_pretty(&AppSettings::default()).expect("settings serialize");
        let keys: Vec<&str> = json
            .lines()
            .filter_map(|line| {
                let rest = line.strip_prefix("  \"")?;
                rest.find('"').map(|end| &rest[..end])
            })
            .collect();

        assert_eq!(keys, EXPECTED);
    }

    #[test]
    fn legacy_build_details_token_is_ignored_on_load() {
        let raw = r#"{"steam_path":"C:/Steam","build_details_token":"legacy-tok"}"#;
        let parsed: AppSettings = serde_json::from_str(raw).expect("legacy settings deserialize");
        assert_eq!(parsed.steam_path, "C:/Steam");
    }

    #[test]
    fn default_store_front_filter_is_latest() {
        assert_eq!(AppSettings::default().store_front_filter, "latest");
    }

    #[test]
    fn legacy_settings_without_cloud_fields_use_opt_out_defaults() {
        let raw = r#"{"steam_path":"C:/Steam"}"#;
        let parsed: AppSettings = serde_json::from_str(raw).expect("legacy settings deserialize");
        assert!(!parsed.cloud_saves_enabled);
        assert_eq!(parsed.cloud_provider, "");
        assert_eq!(parsed.cloud_remote_name, "aether-cloud");
        assert_eq!(parsed.cloud_remote_path, "AetherCloud");
        assert!(parsed.cloud_auto_sync_on_exit);
        assert!(parsed.cloud_include_saves);
        assert!(parsed.cloud_include_achievements);
        assert!(parsed.cloud_include_playtime);
        assert!(parsed.cloud_include_lua_manifests);
    }
}
