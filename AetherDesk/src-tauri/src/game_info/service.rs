use crate::core::paths::LocalAppPaths;
use crate::core::settings::{
    cache_version_with_currency, load_settings, steam_country_code_for_currency,
};
use crate::game_info::cache::{GameInfoCache, GAME_INFO_TTL_SECONDS};
use crate::game_info::model::{
    GameInfo, GameInfoAppDetails, GameInfoLocal, GameInfoPlatforms, GameInfoPrice,
    GameInfoScreenshot, GameInfoStoreCategories,
};
use crate::manifest::pins::LuaManifestPins;
use crate::providers::{http, hubcap::HubcapClient};
use crate::steam::{api, library::SteamLibraryScanner, store_items};

const APPDETAILS_TIMEOUT_SECONDS: u64 = 6;
const HUBCAP_INFO_TTL_SECONDS: u64 = 24 * 60 * 60;

pub struct GameInfoService {
    app: tauri::AppHandle,
    cache: GameInfoCache,
}

impl GameInfoService {
    pub fn new(app: tauri::AppHandle) -> Self {
        let settings = load_settings(&app);
        let app_version = app.package_info().version.to_string();
        let cache = GameInfoCache::new(
            &LocalAppPaths::data_root().join("cache"),
            cache_version_with_currency(&app_version, &settings.store_currency),
        );
        Self { app, cache }
    }

    pub async fn get_game_info(&self, app_id: u32) -> Result<GameInfo, String> {
        if app_id == 0 {
            return Err("A valid Steam App ID is required.".to_string());
        }

        let mut info = self
            .cache
            .get(app_id)
            .unwrap_or_else(|| GameInfo::new(app_id));

        let settings = load_settings(&self.app);

        // Local filesystem data is cheap and deterministic; merge it first so
        // network-derived metadata can use the best available name for heuristics.
        self.merge_local_info(&mut info, &settings);

        let needs_store_items =
            !GameInfoCache::is_fresh(info.store_items_updated_at_unix, GAME_INFO_TTL_SECONDS);
        let needs_appdetails =
            !GameInfoCache::is_fresh(info.appdetails_updated_at_unix, GAME_INFO_TTL_SECONDS);
        let needs_hubcap =
            !GameInfoCache::is_fresh(info.hubcap_updated_at_unix, HUBCAP_INFO_TTL_SECONDS);

        let store_items_lookup = async {
            if needs_store_items {
                self.fetch_store_items_meta(app_id, &settings).await
            } else {
                None
            }
        };
        let appdetails_lookup = async {
            if needs_appdetails {
                self.fetch_appdetails_data(app_id, &settings).await
            } else {
                None
            }
        };
        let hubcap_lookup = async {
            if needs_hubcap {
                self.fetch_hubcap_manifest(app_id, &settings).await
            } else {
                None
            }
        };

        // StoreItems, appdetails and Hubcap status are independent remote
        // sources. Fetch them concurrently and merge deterministically after
        // all completed; this keeps the Info modal responsive without mixing
        // side effects across async branches.
        let (store_meta, appdetails_data, hubcap_manifest) =
            tokio::join!(store_items_lookup, appdetails_lookup, hubcap_lookup,);

        if let Some(meta) = store_meta {
            apply_store_items_meta(&mut info, &meta);
        }

        if let Some(data) = appdetails_data {
            merge_appdetails_value(&mut info, &data);
            let now = GameInfoCache::now_unix();
            info.updated_at_unix = now;
            info.appdetails_updated_at_unix = Some(now);
        }

        if let Some(has_manifest) = hubcap_manifest {
            info.has_manifest = Some(has_manifest);
            let now = GameInfoCache::now_unix();
            info.updated_at_unix = now;
            info.hubcap_updated_at_unix = Some(now);
        }

        let _ = self.cache.put(info.clone());
        Ok(info)
    }

    fn merge_local_info(&self, info: &mut GameInfo, settings: &crate::core::settings::AppSettings) {
        // Best-effort enrichment: a missing/misconfigured Steam path simply
        // skips the local merge instead of failing the whole GameInfo call.
        let Ok(steam_root) = crate::steam::resolve::resolve_steam_path(&settings.steam_path) else {
            return;
        };

        let scanner = SteamLibraryScanner::new(steam_root.clone());
        let Some(game) = scanner
            .scan_installed_games()
            .into_iter()
            .find(|game| game.id == info.app_id)
        else {
            return;
        };

        if info
            .name
            .as_ref()
            .map(|name| name.trim().is_empty())
            .unwrap_or(true)
        {
            info.name = Some(game.name.clone());
        }
        if info
            .image_url
            .as_ref()
            .map(|url| url.trim().is_empty())
            .unwrap_or(true)
        {
            info.image_url = Some(game.image_url.clone());
        }
        info.store_url = Some(format!(
            "https://store.steampowered.com/app/{}/",
            info.app_id
        ));

        let lua_path = steam_root
            .join("config")
            .join("stplug-in")
            .join(format!("{}.lua", info.app_id));
        let (lua_installed, manifest_pin_count, updates_enabled) =
            match std::fs::read_to_string(&lua_path) {
                Ok(content) => {
                    let pin_count = if LuaManifestPins::validate_content(&content).is_ok() {
                        LuaManifestPins::rows_from_content(&content).len()
                    } else {
                        0
                    };
                    let enabled = LuaManifestPins::updates_are_enabled_in_content(&content);
                    (true, pin_count, Some(enabled))
                }
                Err(_) => (lua_path.is_file(), 0, None),
            };

        info.local = Some(GameInfoLocal {
            installed: game.installed,
            install_dir: non_empty_string(&game.install_dir),
            library_path: non_empty_string(&game.library_path),
            game_path: non_empty_string(&game.game_path),
            lua_installed,
            manifest_pin_count,
            updates_enabled,
        });
        let now = GameInfoCache::now_unix();
        info.updated_at_unix = now;
        info.local_updated_at_unix = Some(now);
    }

    async fn fetch_store_items_meta(
        &self,
        app_id: u32,
        settings: &crate::core::settings::AppSettings,
    ) -> Option<store_items::StoreItemMeta> {
        let country_code = steam_country_code_for_currency(&settings.store_currency);
        store_items::fetch_store_items_for_country(vec![app_id], country_code)
            .await
            .get(&app_id)
            .cloned()
    }

    async fn fetch_hubcap_manifest(
        &self,
        app_id: u32,
        settings: &crate::core::settings::AppSettings,
    ) -> Option<bool> {
        if settings.hubcap_api_key.trim().is_empty() {
            return None;
        }

        Some(
            HubcapClient::new(&settings.hubcap_api_key)
                .has_manifest(app_id)
                .await,
        )
    }

    async fn fetch_appdetails_data(
        &self,
        app_id: u32,
        settings: &crate::core::settings::AppSettings,
    ) -> Option<serde_json::Value> {
        let country_code = steam_country_code_for_currency(&settings.store_currency);
        let client = http::shared_client(APPDETAILS_TIMEOUT_SECONDS);
        api::fetch_app_details_for_country(&client, app_id, Some(country_code))
            .await
            .ok()
            .and_then(|envelope| envelope.data)
    }
}

fn apply_store_items_meta(info: &mut GameInfo, meta: &store_items::StoreItemMeta) {
    if !meta.kind.is_empty() {
        info.kind = Some(meta.kind.clone());
    }
    info.has_nsfw = Some(store_items::is_nsfw(
        meta,
        info.name.as_deref().unwrap_or_default(),
    ));
    info.has_delisted = Some(meta.is_delisted);
    info.release_date_unix = meta.release_date_unix.or(info.release_date_unix);
    info.original_release_date_unix = meta
        .original_release_date_unix
        .or(info.original_release_date_unix);
    info.store_url_path = meta
        .store_url_path
        .clone()
        .or_else(|| info.store_url_path.clone());
    info.platforms = Some(platforms_from_store_meta(meta, info.platforms.clone()));
    info.store_categories = Some(GameInfoStoreCategories {
        supported_player_category_ids: meta.categories.supported_player_category_ids.clone(),
        feature_category_ids: meta.categories.feature_category_ids.clone(),
        controller_category_ids: meta.categories.controller_category_ids.clone(),
    });
    info.content_descriptor_ids = meta.content_descriptor_ids.clone();
    if info.price.is_none() {
        info.price = meta
            .best_purchase_option
            .as_ref()
            .map(|price| GameInfoPrice {
                currency: None,
                initial_cents: None,
                final_cents: price
                    .final_price_in_cents
                    .as_ref()
                    .and_then(|value| value.parse::<i64>().ok()),
                formatted_final: price.formatted_final_price.clone(),
                discount_percent: None,
            });
    }

    let now = GameInfoCache::now_unix();
    info.updated_at_unix = now;
    info.store_items_updated_at_unix = Some(now);
}

fn merge_appdetails_value(info: &mut GameInfo, data: &serde_json::Value) {
    if info
        .name
        .as_ref()
        .map(|name| name.trim().is_empty())
        .unwrap_or(true)
    {
        info.name = string_field(data, "name");
    }
    info.store_url = Some(format!(
        "https://store.steampowered.com/app/{}/",
        info.app_id
    ));

    if info
        .image_url
        .as_ref()
        .map(|url| url.trim().is_empty())
        .unwrap_or(true)
    {
        info.image_url = string_field(data, "capsule_imagev5")
            .or_else(|| string_field(data, "capsule_image"))
            .or_else(|| string_field(data, "header_image"));
    }

    if let Some(platforms) = data.get("platforms") {
        let mut current = info.platforms.clone().unwrap_or_default();
        current.windows = bool_field(platforms, "windows").or(current.windows);
        current.mac = bool_field(platforms, "mac").or(current.mac);
        current.linux = bool_field(platforms, "linux").or(current.linux);
        info.platforms = Some(current);
    }

    if let Some(price) = data.get("price_overview") {
        info.price = Some(GameInfoPrice {
            currency: string_field(price, "currency"),
            initial_cents: i64_field(price, "initial"),
            final_cents: i64_field(price, "final"),
            formatted_final: string_field(price, "final_formatted"),
            discount_percent: i64_field(price, "discount_percent"),
        });
    }

    if let Some(metacritic) = data.get("metacritic") {
        info.metascore = u64_field(metacritic, "score")
            .map(|score| score.to_string())
            .or_else(|| info.metascore.clone());
    }

    let drm_notice = string_field(data, "drm_notice");
    info.has_denuvo = Some(
        drm_notice
            .as_ref()
            .map(|notice| notice.to_lowercase().contains("denuvo"))
            .unwrap_or(false),
    );

    let screenshots = screenshots_field(data);
    info.screenshots = screenshots.clone();

    let app_details = GameInfoAppDetails {
        required_age: value_to_string(data.get("required_age")),
        is_free: bool_field(data, "is_free"),
        short_description: string_field(data, "short_description"),
        supported_languages: string_field(data, "supported_languages"),
        website: string_field(data, "website"),
        header_image: string_field(data, "header_image"),
        capsule_image: string_field(data, "capsule_image"),
        background: string_field(data, "background"),
        developers: string_array_field(data, "developers"),
        publishers: string_array_field(data, "publishers"),
        genres: description_array_field(data, "genres"),
        categories: description_array_field(data, "categories"),
        recommendations_total: data
            .get("recommendations")
            .and_then(|v| u64_field(v, "total")),
        achievements_total: data.get("achievements").and_then(|v| u64_field(v, "total")),
        metacritic_score: data.get("metacritic").and_then(|v| u64_field(v, "score")),
        release_date_text: data
            .get("release_date")
            .and_then(|v| string_field(v, "date")),
        coming_soon: data
            .get("release_date")
            .and_then(|v| bool_field(v, "coming_soon")),
        drm_notice,
        screenshots,
    };
    info.app_details = Some(app_details);
}

fn platforms_from_store_meta(
    meta: &store_items::StoreItemMeta,
    existing: Option<GameInfoPlatforms>,
) -> GameInfoPlatforms {
    let mut platforms = existing.unwrap_or_default();
    platforms.windows = meta.platforms.windows.or(platforms.windows);
    platforms.mac = meta.platforms.mac.or(platforms.mac);
    platforms.linux = meta.platforms.linux.or(platforms.linux);
    platforms.steam_deck_compat_category = meta
        .platforms
        .steam_deck_compat_category
        .or(platforms.steam_deck_compat_category);
    platforms.steam_os_compat_category = meta
        .platforms
        .steam_os_compat_category
        .or(platforms.steam_os_compat_category);
    platforms.steam_machine_compat_category = meta
        .platforms
        .steam_machine_compat_category
        .or(platforms.steam_machine_compat_category);
    platforms.has_vr_support = meta.platforms.has_vr_support.or(platforms.has_vr_support);
    platforms
}

fn string_field(value: &serde_json::Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

fn string_array_field(value: &serde_json::Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str())
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn description_array_field(value: &serde_json::Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| string_field(item, "description"))
                .collect()
        })
        .unwrap_or_default()
}

fn screenshots_field(value: &serde_json::Value) -> Vec<GameInfoScreenshot> {
    value
        .get("screenshots")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let thumbnail = string_field(item, "path_thumbnail");
                    let full = string_field(item, "path_full");
                    if thumbnail.is_none() && full.is_none() {
                        return None;
                    }
                    Some(GameInfoScreenshot {
                        id: item
                            .get("id")
                            .and_then(|value| value.as_u64())
                            .and_then(|id| u32::try_from(id).ok()),
                        thumbnail,
                        full,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn bool_field(value: &serde_json::Value, key: &str) -> Option<bool> {
    value.get(key).and_then(|v| v.as_bool())
}

fn i64_field(value: &serde_json::Value, key: &str) -> Option<i64> {
    value.get(key).and_then(|v| v.as_i64())
}

fn u64_field(value: &serde_json::Value, key: &str) -> Option<u64> {
    value.get(key).and_then(|v| v.as_u64())
}

fn value_to_string(value: Option<&serde_json::Value>) -> Option<String> {
    match value? {
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn non_empty_string(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}
