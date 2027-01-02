import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Sidebar, type TabType } from './layout/Sidebar';
import { MainContent } from './layout/MainContent';
import type {
  MainContentAppearance,
  MainContentDll,
  MainContentSettings,
  MainContentUpdates,
} from './layout/MainContent';
import { LibraryGamesProvider } from './hooks/useLibraryGames';
import { CloudSavesProvider } from './hooks/useCloudSaves';
import { toast } from './ui/toastStore';
import { HubcapKeyExpiredModal } from './modals/HubcapKeyExpiredModal';
import { InstallLocationWarningModal } from './modals/InstallLocationWarningModal';
import { SteamPathWarningModal } from './modals/SteamPathWarningModal';
import { UnsavedChangesModal } from './modals/UnsavedChangesModal';
import { useAppBootstrap } from './app/useAppBootstrap';
import { useAppearanceRuntime } from './app/useAppearanceRuntime';
import { useDllRuntime } from './app/useDllRuntime';
import { useHubcapKeyStatus } from './app/useHubcapKeyStatus';
import { useHubcapUsage } from './app/useHubcapUsage';
import { useInstallLocationGuard } from './app/useInstallLocationGuard';
import { useSteamRuntime } from './app/useSteamRuntime';
import { useUnsavedNavigationGuard, useWindowCloseGuard } from './app/useUnsavedNavigationGuard';
import { useUpdateCoordinator } from './app/useUpdateCoordinator';
import { ToastViewport } from './ui/ToastViewport';
import type { ActiveUpdateKind } from './types/ui';

/** Application composition root. Domain workflows live in focused app hooks. */
export default function App() {
  const dll = useDllRuntime();
  const appearance = useAppearanceRuntime({ onSettingsApplied: dll.checkStatus });
  const updates = useUpdateCoordinator();
  const hubcap = useHubcapUsage();
  const hubcapKey = useHubcapKeyStatus(hubcap.usage);
  const installLocation = useInstallLocationGuard();
  const navigation = useUnsavedNavigationGuard();
  const [uiLocked, setUiLocked] = useState(false);
  const uiLockedRef = useRef(false);
  const activeUpdateRef = useRef<ActiveUpdateKind | null>(null);

  const handleUiLockChange = useCallback((locked: boolean) => {
    uiLockedRef.current = locked;
    setUiLocked(locked);
  }, []);

  const handleActiveUpdateChange = useCallback((kind: ActiveUpdateKind | null) => {
    activeUpdateRef.current = kind;
  }, []);

  const handleTabChange = useCallback(
    (tab: TabType) => {
      if (uiLockedRef.current) return;
      navigation.changeTab(tab);
    },
    [navigation.changeTab]
  );

  useAppBootstrap({
    loadDeskVersion: updates.loadDeskVersion,
    refreshAppearance: appearance.refresh,
    refreshHubcapUsage: hubcap.refresh,
    checkDeskUpdates: updates.checkDeskUpdates,
    checkDllUpdates: updates.checkDllUpdates,
    checkExternalToolUpdates: updates.checkExternalToolUpdates,
    checkSteamClientUpdate: updates.checkSteamClientUpdate,
    warnIfSteamPathMissing: navigation.warnIfSteamPathMissing,
    checkInstallLocation: installLocation.checkInstallLocation,
  });
  useWindowCloseGuard(navigation.settingsGuardRef, navigation.beginPendingClose, activeUpdateRef);
  const steam = useSteamRuntime();

  const handleSteamAction = useCallback(() => {
    if (uiLockedRef.current) return;
    void steam.runAction();
  }, [steam.runAction]);

  // Re-evaluate the local Steam build/block state when Steam starts or exits
  // (Steam rewrites its client manifest on restart after updating).
  const prevSteamRunningRef = useRef<boolean | null>(null);
  useEffect(() => {
    if (prevSteamRunningRef.current !== null && prevSteamRunningRef.current !== steam.running) {
      void updates.checkSteamClientUpdate(false);
    }
    prevSteamRunningRef.current = steam.running;
  }, [steam.running, updates.checkSteamClientUpdate]);

  // Refresh local Steam advisory when the user returns to the window after
  // updating or restarting Steam externally.
  useEffect(() => {
    const handleFocus = () => {
      void updates.checkSteamClientUpdate(false);
    };
    window.addEventListener('focus', handleFocus);
    return () => window.removeEventListener('focus', handleFocus);
  }, [updates.checkSteamClientUpdate]);

  // MainContent is memoized: these projections preserve object identity when
  // unrelated App state (for example Steam runtime state) changes.
  const updatesGroup = useMemo<MainContentUpdates>(
    () => ({
      dllAvailable: updates.dllUpdateAvailable,
      deskAvailable: updates.deskUpdateAvailable,
      deskVersion: updates.deskVersion,
      dllIsTest: updates.dllUpdateIsTest,
      deskIsTest: updates.deskUpdateIsTest,
      steamAdvisory: updates.steamUpdateAdvisory,
      onRefreshSteamAdvisory: updates.checkSteamClientUpdate,
      onComplete: () => void updates.checkAllUpdates(),
      onUiLockChange: handleUiLockChange,
      onActiveUpdateChange: handleActiveUpdateChange,
    }),
    [
      updates.dllUpdateAvailable,
      updates.deskUpdateAvailable,
      updates.deskVersion,
      updates.dllUpdateIsTest,
      updates.deskUpdateIsTest,
      updates.steamUpdateAdvisory,
      updates.checkSteamClientUpdate,
      updates.checkAllUpdates,
      handleUiLockChange,
      handleActiveUpdateChange,
    ]
  );

  const appearanceGroup = useMemo<MainContentAppearance>(
    () => ({
      useAlternativeGameCards: appearance.useAlternativeGameCards,
      alternativeCardsOpacity: appearance.alternativeCardsOpacity,
      alternativeCardsFade: appearance.alternativeCardsFade,
      onRefreshCustomCss: appearance.refresh,
      onCustomCssChange: appearance.changeCustomCss,
      onPreviewPersonalWallpaper: appearance.previewPersonalWallpaper,
      onPreviewAlternativeCards: appearance.previewAlternativeCards,
    }),
    [
      appearance.useAlternativeGameCards,
      appearance.alternativeCardsOpacity,
      appearance.alternativeCardsFade,
      appearance.refresh,
      appearance.changeCustomCss,
      appearance.previewPersonalWallpaper,
      appearance.previewAlternativeCards,
    ]
  );

  const settingsGroup = useMemo<MainContentSettings>(
    () => ({
      ready: appearance.settingsReady,
      revision: appearance.settingsRevision,
      guardRef: navigation.settingsGuardRef,
      onMissingSteamPath: navigation.openSteamPathWarning,
      hubcapUsage: hubcap.usage,
      onRefreshUsage: hubcap.refresh,
      onTestUpdatesSaved: updates.checkAllUpdates,
    }),
    [
      appearance.settingsReady,
      appearance.settingsRevision,
      navigation.settingsGuardRef,
      navigation.openSteamPathWarning,
      hubcap.usage,
      hubcap.refresh,
      updates.checkAllUpdates,
    ]
  );

  const dllGroup = useMemo<MainContentDll>(
    () => ({
      status: dll.status,
      onChange: dll.checkStatus,
    }),
    [dll.status, dll.checkStatus]
  );

  const handleCloudStatus = useCallback((message: string, type: 'success' | 'error' | 'info') => {
    toast.show(message, type, { replaceKey: 'backup-status' });
  }, []);

  return (
    <LibraryGamesProvider>
      <CloudSavesProvider onStatus={handleCloudStatus}>
        <div className="app-container">
          <Sidebar
            activeTab={navigation.activeTab}
            onTabChange={handleTabChange}
            onSteamAction={handleSteamAction}
            steamRunning={steam.running}
            steamBusy={steam.busy}
            locked={uiLocked}
            dllUpdateAvailable={
              updates.dllUpdateAvailable || updates.deskUpdateAvailable || updates.externalToolUpdateAvailable
            }
            updateIsTest={updates.dllUpdateIsTest || updates.deskUpdateIsTest}
            steamSafeUpdateAvailable={Boolean(updates.steamUpdateAdvisory?.updateAvailable)}
            steamDowngradeAvailable={Boolean(updates.steamUpdateAdvisory?.downgradeAvailable)}
          />

          <MainContent
            activeTab={navigation.activeTab}
            updates={updatesGroup}
            appearance={appearanceGroup}
            settings={settingsGroup}
            dll={dllGroup}
          />

          {installLocation.blocked && installLocation.status && (
            <InstallLocationWarningModal
              installRoot={installLocation.status.installRoot}
              protectedFolder={installLocation.status.protectedFolder ?? 'a protected folder'}
              onOpenFolder={() => void installLocation.openFolder()}
              onCloseApp={() => void installLocation.closeApp()}
            />
          )}

          {!installLocation.blocked && navigation.showUnsavedModal && (
            <UnsavedChangesModal
              busy={navigation.unsavedBusy}
              onSave={() => void navigation.saveUnsaved()}
              onDiscard={navigation.discardUnsaved}
              onCancel={navigation.cancelUnsaved}
            />
          )}

          {!installLocation.blocked && navigation.showSteamPathWarning && (
            <SteamPathWarningModal onGoToSettings={navigation.goToSettings} />
          )}

          {!installLocation.blocked &&
            !navigation.showSteamPathWarning &&
            hubcap.usage.hasKey &&
            hubcapKey.inactive &&
            !hubcapKey.dismissed && (
              <HubcapKeyExpiredModal
                reason={hubcapKey.reason}
                onGoToSettings={() => {
                  hubcapKey.dismiss();
                  navigation.goToSettings();
                }}
                onClose={hubcapKey.dismiss}
              />
            )}

          <ToastViewport />
        </div>
      </CloudSavesProvider>
    </LibraryGamesProvider>
  );
}
