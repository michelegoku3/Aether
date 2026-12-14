import { isStoreCurrency, type AppSettings, type StoreCurrency } from '../../hooks/useSettings';
import { formatAppIdList, parseAppIdList } from './libraryBanner';

export type SettingsPatch = Partial<AppSettings>;

export interface SettingsFormState {
  apiKey: string;
  steamPath: string;
  showStoreDlcs: boolean;
  showStoreNsfw: boolean;
  showStoreDelisted: boolean;
  downloadGamesWithUpdatesOn: boolean;
  showStoreFrontGames: boolean;
  useAlternativeGameCards: boolean;
  enableWebviewDevtools: boolean;
  enableTestUpdates: boolean;
  customGameName: string;
  storeFrontFilter: string;
  storeCurrency: StoreCurrency;
  customCssEnabled: boolean;
  personalWallpaperEnabled: boolean;
  personalWallpaperOpacity: number;
  alternativeCardsOpacity: number;
  alternativeCardsFade: number;
  themeSelectedFile: string;
  wallpaperSelectedFile: string;
  customIconEnabled: boolean;
  iconSelectedFile: string;
  ryuuKey: string;
  showDepotBoxSource: boolean;
  depotboxKey: string;
  libraryBannerEnabled: boolean;
  libraryBannerAppIds: string;
  libraryBannerSteamId: string;
  cloudSavesEnabled: boolean;
  cloudProvider: string;
  cloudRemoteName: string;
  cloudRemotePath: string;
  cloudAutoSyncOnExit: boolean;
  cloudIncludeSaves: boolean;
  cloudIncludeAchievements: boolean;
  cloudIncludePlaytime: boolean;
  cloudIncludeLuaManifests: boolean;
}

const clamp0to100 = (value: number) => Math.max(0, Math.min(100, Number.isFinite(value) ? value : 0));

export const settingsToForm = (settings: AppSettings): SettingsFormState => ({
  apiKey: settings.hubcap_api_key || '',
  steamPath: settings.steam_path || '',
  showStoreDlcs: Boolean(settings.show_store_dlcs),
  showStoreNsfw: settings.show_store_nsfw !== false,
  showStoreDelisted: settings.show_store_delisted !== false,
  downloadGamesWithUpdatesOn: Boolean(settings.download_games_with_updates_on),
  showStoreFrontGames: settings.show_store_front_games !== false,
  useAlternativeGameCards: Boolean(settings.use_alternative_game_cards),
  enableWebviewDevtools: Boolean(settings.enable_webview_devtools),
  enableTestUpdates: Boolean(settings.enable_test_updates),
  customGameName: String(settings.custom_game_name || '').trim(),
  storeFrontFilter: String(settings.store_front_filter || 'latest'),
  storeCurrency: isStoreCurrency(settings.store_currency) ? settings.store_currency : 'eur',
  customCssEnabled: Boolean(settings.custom_css_enabled),
  personalWallpaperEnabled: Boolean(settings.personal_wallpaper_enabled),
  personalWallpaperOpacity: clamp0to100(Number(settings.personal_wallpaper_opacity ?? 20)),
  alternativeCardsOpacity: clamp0to100(Number(settings.alternative_cards_opacity ?? 100)),
  alternativeCardsFade: clamp0to100(Number(settings.alternative_cards_fade ?? 50)),
  themeSelectedFile: String(settings.theme_selected_file || ''),
  wallpaperSelectedFile: String(settings.wallpaper_selected_file || ''),
  customIconEnabled: Boolean(settings.custom_icon_enabled),
  iconSelectedFile: String(settings.icon_selected_file || ''),
  ryuuKey: String(settings.ryuu_api_key || ''),
  showDepotBoxSource: Boolean(settings.show_depotbox_source),
  depotboxKey: String(settings.depotbox_api_key || ''),
  libraryBannerEnabled: Boolean(settings.library_banner_enabled),
  libraryBannerAppIds: formatAppIdList(settings.library_banner_appids),
  libraryBannerSteamId: String(settings.library_banner_steamid || ''),
  cloudSavesEnabled: Boolean(settings.cloud_saves_enabled),
  cloudProvider: String(settings.cloud_provider || ''),
  cloudRemoteName: String(settings.cloud_remote_name || 'aether-cloud'),
  cloudRemotePath: String(settings.cloud_remote_path || 'AetherCloud'),
  cloudAutoSyncOnExit: settings.cloud_auto_sync_on_exit !== false,
  cloudIncludeSaves: settings.cloud_include_saves !== false,
  cloudIncludeAchievements: settings.cloud_include_achievements !== false,
  cloudIncludePlaytime: settings.cloud_include_playtime !== false,
  cloudIncludeLuaManifests: settings.cloud_include_lua_manifests !== false,
});

export const buildSettings = (
  form: SettingsFormState,
  base: AppSettings,
  overrides: SettingsPatch = {}
): AppSettings => ({
  ...base,
  hubcap_api_key: form.apiKey,
  steam_path: form.steamPath,
  show_store_dlcs: form.showStoreDlcs,
  show_store_nsfw: form.showStoreNsfw,
  show_store_delisted: form.showStoreDelisted,
  custom_css_enabled: form.customCssEnabled,
  personal_wallpaper_enabled: form.personalWallpaperEnabled,
  personal_wallpaper_opacity: form.personalWallpaperOpacity,
  wallpaper_selected_file: form.wallpaperSelectedFile,
  theme_selected_file: form.themeSelectedFile,
  custom_icon_enabled: form.customIconEnabled,
  icon_selected_file: form.iconSelectedFile,
  alternative_cards_opacity: form.alternativeCardsOpacity,
  alternative_cards_fade: form.alternativeCardsFade,
  ryuu_api_key: form.ryuuKey,
  show_depotbox_source: form.showDepotBoxSource,
  depotbox_api_key: form.depotboxKey,
  download_games_with_updates_on: form.downloadGamesWithUpdatesOn,
  show_store_front_games: form.showStoreFrontGames,
  use_alternative_game_cards: form.useAlternativeGameCards,
  enable_webview_devtools: form.enableWebviewDevtools,
  enable_test_updates: form.enableTestUpdates,
  custom_game_name: form.customGameName.trim(),
  store_front_filter: form.storeFrontFilter,
  store_currency: form.storeCurrency,
  library_banner_enabled: form.libraryBannerEnabled,
  library_banner_appids: parseAppIdList(form.libraryBannerAppIds).ids,
  library_banner_steamid: form.libraryBannerSteamId.trim(),
  cloud_saves_enabled: form.cloudSavesEnabled,
  cloud_provider: form.cloudProvider.trim(),
  cloud_remote_name: form.cloudRemoteName.trim() || 'aether-cloud',
  cloud_remote_path: form.cloudRemotePath.trim() || 'AetherCloud',
  cloud_auto_sync_on_exit: form.cloudAutoSyncOnExit,
  cloud_include_saves: form.cloudIncludeSaves,
  cloud_include_achievements: form.cloudIncludeAchievements,
  cloud_include_playtime: form.cloudIncludePlaytime,
  cloud_include_lua_manifests: form.cloudIncludeLuaManifests,
  ...overrides,
});

export const isFormDirty = (form: SettingsFormState, base: AppSettings): boolean => {
  const normalized = settingsToForm(base);
  return (Object.keys(form) as Array<keyof SettingsFormState>).some((key) => form[key] !== normalized[key]);
};
