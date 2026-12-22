import { memo } from 'react';
import { TabType } from './Sidebar';
import { StoreView } from '../views/StoreView';
import { SettingsView, type SettingsGuard } from '../views/SettingsView';
import { AetherView } from '../views/AetherView';
import { LibraryView } from '../views/LibraryView';
import { HomeView } from '../views/HomeView';
import { BackupView } from '../views/BackupView';
import { LogView } from '../views/LogView';
import { ActiveUpdateKind, DllStatusInfo } from '../types/ui';
import type { SteamUpdateAdvisory } from '../types/steam';

export interface MainContentUpdates {
  dllAvailable: boolean;
  deskAvailable: boolean;
  deskVersion: string;
  dllIsTest: boolean;
  deskIsTest: boolean;
  steamAdvisory: SteamUpdateAdvisory | null;
  onRefreshSteamAdvisory: (forceRefresh?: boolean) => Promise<void>;
  onComplete: () => void;
  onUiLockChange?: (locked: boolean) => void;
  onActiveUpdateChange?: (kind: ActiveUpdateKind | null) => void;
}

export interface MainContentAppearance {
  useAlternativeGameCards: boolean;
  alternativeCardsOpacity: number;
  alternativeCardsFade: number;
  onRefreshCustomCss: () => Promise<void>;
  onCustomCssChange: (enabled: boolean) => void;
  onPreviewPersonalWallpaper: (enabled: boolean, opacity: number) => void;
  onPreviewAlternativeCards: (opacity: number, fade: number) => void;
}

export interface MainContentSettings {
  ready: boolean;
  revision: number;
  guardRef: { current: SettingsGuard | null };
  onMissingSteamPath: () => void;
  hubcapUsage: { usage: number; limit: number; hasKey: boolean; active: boolean | null; reason?: string };
  onRefreshUsage: (forcedKey?: string) => Promise<void>;
  /** Re-read both update channels after the test-updates switch was saved. */
  onTestUpdatesSaved: () => Promise<void>;
}

export interface MainContentDll {
  status: DllStatusInfo;
  onChange: () => Promise<void>;
}

export interface MainContentProps {
  activeTab: TabType;
  updates: MainContentUpdates;
  appearance: MainContentAppearance;
  settings: MainContentSettings;
  dll: MainContentDll;
}

/**
 * Central area: keeps Store/Library/Log/Settings mounted (hidden with
 * `display:none`, so state and scroll survive tab switches) and mounts the
 * active transient view.
 *
 * `memo` is what makes the prop grouping worthwhile: App passes four
 * `useMemo`-built objects and `useCallback`-built callbacks, so when App
 * re-renders for state unrelated to these views (e.g. `steamRunning`, which
 * only concerns the Sidebar) the shallow prop comparison skips the update and
 * the whole subtree — Store included, cards and all — does not re-render.
 * Without stable group identity, `memo` would never kick in.
 */
export const MainContent = memo(function MainContent({
  activeTab,
  updates,
  appearance,
  settings,
  dll,
}: MainContentProps) {
  const renderActiveTransientView = () => {
    if (activeTab === 'home') {
      return (
        <main className="main-content">
          <HomeView />
        </main>
      );
    }

    if (activeTab === 'backup') {
      return (
        <main className="main-content">
          <BackupView />
        </main>
      );
    }

    return null;
  };

  return (
    <>
      {/* Store stays mounted so trending results, pagination state and resolved
          cover cache survive sidebar tab switches. */}
      <main
        className="main-content"
        style={{ display: activeTab === 'store' ? 'flex' : 'none' }}
        aria-hidden={activeTab !== 'store'}
      >
        <StoreView
          active={activeTab === 'store'}
          onRefreshUsage={settings.onRefreshUsage}
          settingsRevision={settings.revision}
          settingsReady={settings.ready}
          useAlternativeGameCards={appearance.useAlternativeGameCards}
          alternativeCardsOpacity={appearance.alternativeCardsOpacity}
          alternativeCardsFade={appearance.alternativeCardsFade}
        />
      </main>

      {/* Library stays mounted so search query, filter state, scroll position
          and loaded games survive tab switches. */}
      <main
        className="main-content"
        style={{ display: activeTab === 'library' ? 'flex' : 'none' }}
        aria-hidden={activeTab !== 'library'}
      >
        <LibraryView
          active={activeTab === 'library'}
          useAlternativeGameCards={appearance.useAlternativeGameCards}
          alternativeCardsOpacity={appearance.alternativeCardsOpacity}
          alternativeCardsFade={appearance.alternativeCardsFade}
        />
      </main>

      {/* Logs stay mounted so active source selection (Desk/DLL/UCO2/All),
          log level filter, search keyword and terminal scroll position persist.
          `active` pauses polling while another tab is in front. */}
      <main
        className="main-content"
        style={{ display: activeTab === 'log' ? 'flex' : 'none' }}
        aria-hidden={activeTab !== 'log'}
      >
        <LogView active={activeTab === 'log'} />
      </main>

      {/* Settings stay mounted so unsaved edits (e.g. the Steam path field)
          survive tab switches. The backend applies a three-way patch against the form baseline,
          preserving unrelated updates and rejecting conflicting saves. */}
      <main
        className="main-content"
        style={{ display: activeTab === 'settings' ? 'flex' : 'none' }}
        aria-hidden={activeTab !== 'settings'}
      >
        <SettingsView
          active={activeTab === 'settings'}
          hubcapUsage={settings.hubcapUsage}
          onRefreshUsage={settings.onRefreshUsage}
          onRefreshCustomCss={appearance.onRefreshCustomCss}
          onCustomCssChange={appearance.onCustomCssChange}
          onPreviewPersonalWallpaper={appearance.onPreviewPersonalWallpaper}
          onPreviewAlternativeCards={appearance.onPreviewAlternativeCards}
          onMissingSteamPath={settings.onMissingSteamPath}
          onTestUpdatesSaved={settings.onTestUpdatesSaved}
          guardRef={settings.guardRef}
        />
      </main>

      {/* Aether stays mounted so an active update lock, busy ref and progress
          bar can never be dropped if anything switches tabs mid-operation. */}
      <main
        className="main-content"
        style={{ display: activeTab === 'aether' ? 'flex' : 'none' }}
        aria-hidden={activeTab !== 'aether'}
      >
        <AetherView
          isUpdateAvailable={updates.dllAvailable}
          isDeskUpdateAvailable={updates.deskAvailable}
          deskVersion={updates.deskVersion}
          isDllUpdateTest={updates.dllIsTest}
          isDeskUpdateTest={updates.deskIsTest}
          steamUpdateAdvisory={updates.steamAdvisory}
          onRefreshSteamAdvisory={updates.onRefreshSteamAdvisory}
          onUpdateComplete={updates.onComplete}
          dllStatus={dll.status}
          onDllStatusChange={dll.onChange}
          onUiLockChange={updates.onUiLockChange}
          onActiveUpdateChange={updates.onActiveUpdateChange}
        />
      </main>

      {renderActiveTransientView()}
    </>
  );
});
