import { memo, type FormEvent } from 'react';
import { HubcapUpdateWarningModal } from '../modals/HubcapUpdateWarningModal';
import { ResetSettingsConfirmModal } from '../modals/ResetSettingsConfirmModal';
import { SettingsAetherSection } from './settings/SettingsAetherSection';
import { SettingsSteamSection } from './settings/SettingsSteamSection';
import { SettingsProvidersSection } from './settings/SettingsProvidersSection';
import { SettingsStoreSection } from './settings/SettingsStoreSection';
import { SettingsCloudSection } from './settings/SettingsCloudSection';
import { SettingsAppearanceSection } from './settings/SettingsAppearanceSection';
import { LuaToolsLoginModal } from './settings/LuaToolsLoginModal';
import type { SettingsGuard } from './settings/types';
import { useSettingsController } from './settings/useSettingsController';
export type { SettingsGuard } from './settings/types';

interface SettingsViewProps {
  /** Hidden views stay mounted; the editor hydrates on first activation. */
  active: boolean;
  hubcapUsage: { usage: number; limit: number; hasKey: boolean; active: boolean | null; reason?: string };
  onRefreshUsage: (forcedKey?: string) => Promise<void>;
  onRefreshCustomCss: () => Promise<void>;
  onCustomCssChange: (enabled: boolean) => void;
  onPreviewPersonalWallpaper: (enabled: boolean, opacity: number) => void;
  onPreviewAlternativeCards: (opacity: number, fade: number) => void;
  onMissingSteamPath: () => void;
  /** Re-read both update channels after the test-updates switch was saved. */
  onTestUpdatesSaved: () => Promise<void>;
  guardRef: { current: SettingsGuard | null };
}

export const SettingsView = memo(function SettingsView(props: SettingsViewProps) {
  const c = useSettingsController(props);
  const { form, appearance: a, luaTools: lua } = c;
  const pickButton = (label: string, onClick: () => void, disabled: boolean, busy: boolean) => (
    <button type="button" className="appearance-pick-btn" onClick={onClick} disabled={disabled || busy}>
      {busy ? '...' : label}
    </button>
  );

  return (
    <div className="settings-view">
      <div className="settings-header">
        <h1 className="settings-title">Settings</h1>
        <p className="settings-subtitle">
          Manage system configurations, API keys, Steam injection paths, and other settings.
        </p>
      </div>
      <div className="settings-separator"></div>
      {c.settingsConflict && (
        <div className="settings-alert error">
          Settings changed elsewhere. Your unsaved edits have not been overwritten.
          <button type="button" className="action-btn" onClick={() => void c.reloadSaved()}>
            Reload saved settings (discard edits)
          </button>
        </div>
      )}
      {c.settingsCorrupt && (
        <div className="settings-alert error">
          Saved settings were unreadable, so safe defaults are in use. Nothing was deleted — saving will write a fresh
          copy.
        </div>
      )}

      <form
        className="settings-form"
        onSubmit={(event: FormEvent) => {
          event.preventDefault();
          void c.save();
        }}
      >
        <SettingsAetherSection
          enableWebviewDevtools={form.enableWebviewDevtools}
          setEnableWebviewDevtools={(value) => c.setField('enableWebviewDevtools', value)}
          enableTestUpdates={form.enableTestUpdates}
          setEnableTestUpdates={(value) => c.setField('enableTestUpdates', value)}
          manifestRestoreOnStartup={c.manifestRestoreOnStartup}
          setManifestRestoreOnStartup={c.setManifestRestoreOnStartup}
          downloadGamesWithUpdatesOn={form.downloadGamesWithUpdatesOn}
          onDownloadGamesWithUpdatesChange={c.changeDownloadUpdates}
          showStatus={c.showStatus}
        />
        <div className="settings-separator"></div>

        <SettingsSteamSection
          steamPath={form.steamPath}
          setSteamPath={(value) => c.setField('steamPath', value)}
          steamCheck={c.steamCheck}
          onBrowseSteamFolder={c.browseSteam}
          onDetectSteamPath={c.detectSteam}
          presenceDefaultShowOnline={c.presenceDefaultShowOnline}
          setPresenceDefaultShowOnline={c.setPresenceDefaultShowOnline}
          customGameName={form.customGameName}
          setCustomGameName={(value) => c.setField('customGameName', value)}
          libraryEnabled={form.libraryBannerEnabled}
          setLibraryEnabled={(value) => c.setField('libraryBannerEnabled', value)}
          libraryAppIds={form.libraryBannerAppIds}
          setLibraryAppIds={(value) => c.setField('libraryBannerAppIds', value)}
          librarySteamId={form.libraryBannerSteamId}
          setLibrarySteamId={(value) => c.setField('libraryBannerSteamId', value)}
          steamAccounts={c.steamAccounts}
          steamAccountsLoaded={c.steamAccountsLoaded}
          steamAccountsError={c.steamAccountsError}
          showStatus={c.showStatus}
        />
        <div className="settings-separator"></div>

        <SettingsProvidersSection
          hubcapUsage={props.hubcapUsage}
          apiKey={form.apiKey}
          setApiKey={(value) => c.setField('apiKey', value)}
          showApiKey={c.showApiKey}
          setShowApiKey={c.setShowApiKey}
          ryuuKey={form.ryuuKey}
          setRyuuKey={(value) => c.setField('ryuuKey', value)}
          showRyuuKey={c.showRyuuKey}
          setShowRyuuKey={c.setShowRyuuKey}
          depotboxKey={form.depotboxKey}
          setDepotboxKey={(value) => c.setField('depotboxKey', value)}
          showDepotBoxSource={form.showDepotBoxSource}
          setShowDepotBoxSource={(value) => c.setField('showDepotBoxSource', value)}
          showDepotBoxKey={c.showDepotBoxKey}
          setShowDepotBoxKey={c.setShowDepotBoxKey}
          luaToolsAuth={lua.auth}
          luaToolsUsage={lua.usage}
          isLuaToolsAuthBusy={lua.busy}
          isLuaToolsOAuthBusy={lua.oauthBusy}
          onLuaToolsSignOut={lua.signOut}
          onOpenLuaToolsLogin={lua.open}
          onCancelLuaToolsOAuth={lua.cancelOAuth}
        />
        <div className="settings-separator"></div>

        <SettingsStoreSection
          showStoreDlcs={form.showStoreDlcs}
          setShowStoreDlcs={(value) => c.setField('showStoreDlcs', value)}
          showStoreDelisted={form.showStoreDelisted}
          setShowStoreDelisted={(value) => c.setField('showStoreDelisted', value)}
          showStoreNsfw={form.showStoreNsfw}
          setShowStoreNsfw={(value) => c.setField('showStoreNsfw', value)}
          showStoreFrontGames={form.showStoreFrontGames}
          setShowStoreFrontGames={(value) => c.setField('showStoreFrontGames', value)}
          storeFrontFilter={form.storeFrontFilter}
          setStoreFrontFilter={(value) => c.setField('storeFrontFilter', value)}
          storeCurrency={form.storeCurrency}
          setStoreCurrency={(value) => c.setField('storeCurrency', value)}
        />
        <div className="settings-separator"></div>

        <SettingsCloudSection
          cloudSavesEnabled={form.cloudSavesEnabled}
          setCloudSavesEnabled={(value) => c.setField('cloudSavesEnabled', value)}
          cloudProvider={form.cloudProvider}
          setCloudProvider={(value) => c.setField('cloudProvider', value)}
          cloudRemoteName={form.cloudRemoteName}
          cloudRemotePath={form.cloudRemotePath}
          setCloudRemotePath={(value) => c.setField('cloudRemotePath', value)}
          cloudAutoSyncOnExit={form.cloudAutoSyncOnExit}
          setCloudAutoSyncOnExit={(value) => c.setField('cloudAutoSyncOnExit', value)}
          cloudIncludeSaves={form.cloudIncludeSaves}
          setCloudIncludeSaves={(value) => c.setField('cloudIncludeSaves', value)}
          cloudIncludeAchievements={form.cloudIncludeAchievements}
          setCloudIncludeAchievements={(value) => c.setField('cloudIncludeAchievements', value)}
          cloudIncludePlaytime={form.cloudIncludePlaytime}
          setCloudIncludePlaytime={(value) => c.setField('cloudIncludePlaytime', value)}
          cloudIncludeLuaManifests={form.cloudIncludeLuaManifests}
          setCloudIncludeLuaManifests={(value) => c.setField('cloudIncludeLuaManifests', value)}
          showStatus={c.showStatus}
        />
        <div className="settings-separator"></div>

        <SettingsAppearanceSection
          appearanceAssets={a.assets}
          customCssEnabled={form.customCssEnabled}
          setCustomCssEnabled={(value) => c.setField('customCssEnabled', value)}
          onCustomCssChange={props.onCustomCssChange}
          handlePickTheme={() => void a.pickTheme()}
          isPicking={a.picking}
          personalWallpaperEnabled={form.personalWallpaperEnabled}
          setPersonalWallpaperEnabled={(value) => c.setField('personalWallpaperEnabled', value)}
          onPreviewPersonalWallpaper={props.onPreviewPersonalWallpaper}
          handlePickWallpaper={() => void a.pickWallpaper()}
          personalWallpaperOpacity={form.personalWallpaperOpacity}
          setPersonalWallpaperOpacity={(value) => c.setField('personalWallpaperOpacity', value)}
          customIconEnabled={form.customIconEnabled}
          setCustomIconEnabled={(value) => c.setField('customIconEnabled', value)}
          handlePickIcon={() => void a.pickIcon()}
          useAlternativeGameCards={form.useAlternativeGameCards}
          setUseAlternativeGameCards={(value) => c.setField('useAlternativeGameCards', value)}
          alternativeCardsOpacity={form.alternativeCardsOpacity}
          setAlternativeCardsOpacity={(value) => c.setField('alternativeCardsOpacity', value)}
          alternativeCardsFade={form.alternativeCardsFade}
          setAlternativeCardsFade={(value) => c.setField('alternativeCardsFade', value)}
          onPreviewAlternativeCards={props.onPreviewAlternativeCards}
          setIconSelectedFile={(value) => c.setField('iconSelectedFile', value)}
          showStatus={c.showStatus}
          appearancePickBtn={pickButton}
        />
        <div className="settings-separator"></div>

        <div className="form-actions settings-actions">
          <button type="submit" className="save-settings-btn" disabled={c.isSaving}>
            {c.isSaving ? 'Saving...' : 'Save Settings'}
          </button>
          <button type="button" className="settings-secondary-btn" onClick={() => c.requestReset()}>
            Reset Settings
          </button>
        </div>
      </form>

      {c.showHubcapWarning && <HubcapUpdateWarningModal onClose={() => c.setShowHubcapWarning(false)} />}
      {c.resetConfirmOpen && (
        <ResetSettingsConfirmModal
          busy={c.resetBusy}
          onConfirm={() => void c.confirmReset()}
          onCancel={c.cancelReset}
        />
      )}
      <LuaToolsLoginModal
        open={lua.modalOpen}
        busy={lua.busy}
        mode={lua.mode}
        code={lua.code}
        error={lua.error}
        onClose={lua.close}
        onSetMode={lua.changeMode}
        onCodeChange={lua.changeCode}
        onOAuthSignIn={() => void lua.signIn()}
        onCodeSignIn={() => void lua.codeSignIn()}
      />
    </div>
  );
});
