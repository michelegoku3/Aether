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
  steamStoreAddButton: boolean;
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
  steamStoreAddButton: Boolean(settings.steam_store_add_button),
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
  steam_store_add_button: form.steamStoreAddButton,
  ...overrides,
});

export const isFormDirty = (form: SettingsFormState, base: AppSettings): boolean => {
  const normalized = settingsToForm(base);
  return (Object.keys(form) as Array<keyof SettingsFormState>).some((key) => form[key] !== normalized[key]);
};
